//! Insta360 footage: the user's 360° recordings, from where Insta360 Studio downloads its cloud
//! files (or the camera's card) into the project.
//!
//! | command | does |
//! |---|---|
//! | `insta360.list` | the recordings in `folders` (default: Studio's download folder and every mounted camera card), newest first: stem, when it was shot, file, size, proxy, whether it has finished downloading, the camera |
//! | `insta360.import` | imports recordings (`names` — full stems like `VID_20260913_114003_00_093` or Studio's short `VID_093` — or `since`/`until` dates, or `all`) as 360° media: VR Properties from the file, the camera's `.lrv` attached as the proxy (`proxies`), the lenses aligned (`align`); a file already in the project is reused; optionally `reframe` puts them in the active sequence reframed; `wait: false` imports them as a job, one at a time, the lenses lined up on a thread of its own |
//! | `insta360.download` | asks Insta360 Studio (signed in to the user's Insta360 cloud) to download `names`, driving its Cloud Media list with the local vision agent (the `chrome` lock, as every agent that moves the mouse), as a job (`jobs.list`, whose entry then says in `insta360` what was fetched); with `wait`, waits for the files and imports them (`import`, default on); without, the job goes on to import them, one at a time, only if `import` is given as true |
//!
//! The engine only runs them: finding files and driving Studio is `filmcraft-insta360`'s, a layer
//! above, which the host installs as [`Session::insta360`]. Without one (the web build, tests)
//! the commands are disabled and say so.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use filmcraft_media::Spherical;
use filmcraft_project::ItemId;

use crate::commands::{CommandSpec, bad, bool_p, str_p};
use crate::{EngineError, Result, Session};

/// What the commands say without a host.
const NOT_HERE: &str = "Insta360 footage is not available in this app (no file access)";
/// Most names one command takes.
pub const MAX_NAMES: usize = 1000;

/// One recording, as the host found it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recording {
    pub stem: String,
    /// `video` or `photo`.
    pub kind: String,
    /// When it started, camera time: `2026-09-13T11:40:03`.
    pub shot: String,
    pub path: String,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_lens: Option<String>,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<String>,
}

/// What Studio did with one wanted recording.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Downloaded {
    pub name: String,
    pub requested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// Finding Insta360 files and driving Insta360 Studio, installed by the host.
pub trait Insta360Host: Send + Sync {
    /// Where recordings are looked for by default.
    fn default_folders(&self) -> Vec<String>;
    /// The recordings under `folders`, newest first.
    fn scan(&self, folders: &[String]) -> Vec<Recording>;
    /// Whether Studio can be driven now (installed and running, the vision model there, the
    /// mouse free). `Err` says why not and what fixes it. Cheap.
    fn studio_ready(&self) -> std::result::Result<(), String>;
    /// Asks Studio to download `names` and, with `wait`, waits for them (blocking; `progress`
    /// for status, cancel when it is set).
    fn download(&self, names: &[String], wait: bool, progress: &filmcraft_export::Progress) -> std::result::Result<Vec<Downloaded>, String>;
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "insta360.list",
            label: "Insta360 Recordings",
            menu: &[],
            shortcut: None,
            params: r#"{"folders":[str]?,"since":"YYYY-MM-DD"?,"until":"YYYY-MM-DD"?}"#,
            enabled: host_ready,
            run: list,
            journal: false,
        },
        CommandSpec {
            id: "insta360.import",
            label: "Import Insta360 Recordings…",
            menu: &["File"],
            shortcut: None,
            params: r#"{"names":[str]?,"folders":[str]?,"since":"YYYY-MM-DD"?,"until":"YYYY-MM-DD"?,"all":bool=false,"proxies":bool=true,"align":bool=true,"bin":binId?,"reframe":bool=false,"wait":bool=true}"#,
            enabled: host_ready,
            run: import,
            journal: true,
        },
        CommandSpec {
            id: "insta360.download",
            label: "Download from Insta360 Cloud…",
            menu: &["File"],
            shortcut: None,
            params: r#"{"names":[str],"wait":bool=false,"import":bool=true,"proxies":bool=true,"align":bool=true}"#,
            enabled: host_ready,
            run: download,
            journal: true,
        },
    ]
}

fn host_ready(s: &Session) -> std::result::Result<(), String> {
    s.insta360.as_ref().map(|_| ()).ok_or_else(|| NOT_HERE.into())
}

fn host(s: &Session, cmd: &str) -> Result<std::sync::Arc<dyn Insta360Host>> {
    s.insta360.clone().ok_or_else(|| bad(cmd, NOT_HERE))
}

/// A list of strings (`key`), capped; absent is empty.
fn strings(p: &Value, key: &str, cmd: &str) -> Result<Vec<String>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) if a.len() <= MAX_NAMES => a
            .iter()
            .map(|v| v.as_str().map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).ok_or_else(|| bad(cmd, format!("`{key}` must be a list of names"))))
            .collect(),
        Some(Value::Array(_)) => Err(bad(cmd, format!("at most {MAX_NAMES} `{key}`"))),
        Some(_) => Err(bad(cmd, format!("`{key}` must be a list"))),
    }
}

/// A `YYYY-MM-DD` date parameter.
fn date_p(p: &Value, key: &str, cmd: &str) -> Result<Option<chrono::NaiveDate>> {
    match str_p(p, key) {
        None => Ok(None),
        Some(d) => chrono::NaiveDate::parse_from_str(d.trim(), "%Y-%m-%d").map(Some).map_err(|_| bad(cmd, format!("`{key}` is a date, YYYY-MM-DD"))),
    }
}

/// The recordings the parameters choose (from the host's scan).
fn chosen(s: &Session, p: &Value, cmd: &str) -> Result<(Vec<Recording>, Vec<String>)> {
    let h = host(s, cmd)?;
    let folders = strings(p, "folders", cmd)?;
    let folders = if folders.is_empty() { h.default_folders() } else { folders };
    let names = strings(p, "names", cmd)?;
    let (since, until) = (date_p(p, "since", cmd)?, date_p(p, "until", cmd)?);
    let all = bool_p(p, "all").unwrap_or(false);
    let recs = h.scan(&folders);
    let in_range = |r: &Recording| {
        let d = chrono::NaiveDate::parse_from_str(r.shot.get(..10).unwrap_or(""), "%Y-%m-%d").ok();
        since.is_none_or(|s| d.is_some_and(|d| d >= s)) && until.is_none_or(|u| d.is_some_and(|d| d <= u))
    };
    if names.is_empty() {
        if !(all || since.is_some() || until.is_some()) {
            return Err(bad(cmd, "say which recordings: `names`, `since`/`until`, or `all`"));
        }
        return Ok((recs.into_iter().filter(in_range).collect(), Vec::new()));
    }
    let mut found: Vec<Recording> = Vec::new();
    let mut missing = Vec::new();
    for n in &names {
        let base = n.rsplit_once('.').map_or(n.as_str(), |(b, _)| b);
        let hits: Vec<&Recording> = recs.iter().filter(|r| r.stem.eq_ignore_ascii_case(base) || short_name(&r.stem).eq_ignore_ascii_case(base)).collect();
        if hits.is_empty() {
            missing.push(n.clone());
        }
        for r in hits {
            if in_range(r) && !found.iter().any(|f| f.stem == r.stem) {
                found.push(r.clone());
            }
        }
    }
    Ok((found, missing))
}

/// Studio's short name of a recording (`VID_093`).
pub fn short_name(stem: &str) -> String {
    let mut p = stem.split('_');
    match (p.next(), p.next_back()) {
        (Some(a), Some(n)) => format!("{a}_{n}"),
        _ => stem.to_string(),
    }
}

fn list(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "insta360.list";
    let h = host(s, cmd)?;
    let folders = strings(p, "folders", cmd)?;
    let folders = if folders.is_empty() { h.default_folders() } else { folders };
    let mut q = p.as_object().cloned().unwrap_or_default();
    if !["names", "since", "until"].iter().any(|k| q.get(*k).is_some_and(|v| !v.is_null())) {
        q.insert("all".into(), json!(true));
    }
    q.insert("folders".into(), json!(folders));
    let (recs, missing) = chosen(s, &Value::Object(q), cmd)?;
    Ok(json!({"folders": folders, "recordings": recs, "missing": missing}))
}

/// Imports `recs` (finished videos and `.insp` photos; one `file.import` each, reusing what the
/// project holds), the proxies attached and the lenses aligned when asked. Every edit folds into one undo step.
fn import_recordings(s: &mut Session, recs: &[Recording], p: &Value, cmd: &str) -> Result<Vec<Value>> {
    let align = bool_p(p, "align").unwrap_or(true);
    let n0 = s.history.undo.len();
    let mut out = Vec::new();
    for r in recs {
        let mut row = import_one(s, r, p, cmd);
        if align
            && let Some(item) = to_align(s, &row)
            && let Ok(a) = s.execute("media.align360", json!({"items": [item.0]}))
        {
            row["aligned"] = a["items"][0]["aligned"].clone();
        }
        out.push(row);
    }
    crate::clip_ops::collapse_history(s, n0, IMPORT_STEP);
    imported(out).map_err(|e| bad(cmd, e))
}

/// The item an import's row made, when it is 360° media (whose lenses may want aligning).
fn to_align(s: &Session, row: &Value) -> Option<ItemId> {
    row["item"].as_u64().map(ItemId).filter(|i| crate::vr360::is_360(s, *i))
}

/// The undo step importing recordings makes.
const IMPORT_STEP: &str = "Import Insta360 Recordings";

/// `rows`, unless there are some and none was imported.
fn imported(rows: Vec<Value>) -> std::result::Result<Vec<Value>, String> {
    if rows.iter().all(|r| r["imported"] != json!(true)) && !rows.is_empty() {
        return Err(format!("nothing was imported: {}", rows.iter().filter_map(|r| r["why"].as_str()).collect::<Vec<_>>().join("; ")));
    }
    Ok(rows)
}

/// Imports one recording as `p` says, all but aligning its lenses: its row of the answer.
fn import_one(s: &mut Session, r: &Recording, p: &Value, cmd: &str) -> Value {
    let not = |why: String| json!({"stem": r.stem, "imported": false, "why": why});
    if !r.complete {
        return not("still downloading (or not a finished recording)".into());
    }
    // (360° photos: the camera's `.insp`; its `.jpg` and `.dng` exports are not read as 360°)
    if r.kind != "video" && !r.path.to_ascii_lowercase().ends_with(".insp") {
        return not("only the camera's .insp photos are imported as 360°".into());
    }
    let mut params = json!({"paths": [r.path], "reuse": true});
    if let Some(b) = p.get("bin").filter(|v| !v.is_null()) {
        params["bin"] = b.clone();
    }
    let res = match s.execute("file.import", params) {
        Ok(r) => r,
        Err(e) => return not(e.to_string()),
    };
    let Some(item) = res["items"].as_array().and_then(|a| a.first()).and_then(Value::as_u64) else {
        return not(res["errors"].as_array().and_then(|e| e.first()).and_then(Value::as_str).unwrap_or("not imported").to_string());
    };
    // the recording it is, in the same undo step (a reused item gains it too)
    crate::provenance::record_step(s, IMPORT_STEP, ItemId(item), crate::provenance::from_insta360(r, cmd == DOWNLOAD));
    let mut row = json!({"stem": r.stem, "imported": true, "item": item, "shot": r.shot, "camera": r.camera});
    if bool_p(p, "proxies").unwrap_or(true)
        && let Some(px) = &r.proxy
    {
        let attached = s.execute("media.attachProxies", json!({"item": item, "path": px}));
        row["proxy"] = match attached {
            Ok(_) => json!(px),
            Err(e) => json!({"error": e.to_string()}),
        };
    }
    row
}

fn import(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = IMPORT;
    let (recs, missing) = chosen(s, p, cmd)?;
    if recs.is_empty() {
        return Err(bad(
            cmd,
            if missing.is_empty() { "no Insta360 recordings there".to_string() } else { format!("no recording named {}", missing.join(", ")) },
        ));
    }
    if crate::waited::asks_to_wait(cmd, p) {
        let rows = import_recordings(s, &recs, p, cmd)?;
        return Ok(json!({"recordings": rows, "missing": missing}));
    }
    let label = format!("Importing {} from Insta360", if recs.len() == 1 { recs[0].stem.clone() } else { format!("{} recordings", recs.len()) });
    let job = crate::narration::new_job(s, label);
    job.progress.total.store(recs.len() as u64, Ordering::Relaxed);
    let id = job.id;
    s.jobs.push(job);
    let work = Work { left: Some(recs.into()), ..Work::new(s, id, cmd, p) };
    s.insta360_jobs.pending.push(work);
    Ok(json!({"job": id, "missing": missing}))
}

/// What a download fetched, once it has.
type Fetched = Arc<Mutex<Option<std::result::Result<Vec<Downloaded>, String>>>>;

const DOWNLOAD: &str = "insta360.download";
const IMPORT: &str = "insta360.import";
/// Finished jobs whose outcome is kept for `jobs.list`.
const MAX_OUTCOMES: usize = 64;

/// A download or an import nobody waits for here. Its job lasts until the recordings are in the
/// project: they are read on the session's thread, a moment each, and their lenses lined up on
/// another, which takes a second or two.
struct Work {
    job: u64,
    cmd: &'static str,
    /// The command's parameters (`import`, `proxies`, `align`, `bin`).
    params: Value,
    /// What the download fetched (an import has nothing to fetch).
    fetched: Option<Fetched>,
    /// The recordings still to import (`None`: not known yet).
    left: Option<VecDeque<Recording>>,
    rows: Vec<Value>,
    /// The last row's lenses being lined up.
    aligning: Option<Aligning>,
    /// The undo step made so far: how many came before it, and the project's revision after it.
    step: Option<(usize, u64)>,
    /// `Session::document_epoch` when it started; another one means the project was replaced.
    epoch: u64,
    t0: web_time::Instant,
}

/// An item's lenses being lined up on a thread of its own.
struct Aligning {
    item: ItemId,
    /// How the item mapped onto the sphere when it began: changed since, it is left as it is.
    was: Spherical,
    /// How it maps with the lenses lined up, once compared (`None` in it: they could not be).
    found: Arc<Mutex<Option<Option<Spherical>>>>,
}

impl Aligning {
    fn start(s: &Session, item: ItemId) -> std::result::Result<Self, &'static str> {
        let (src, was) = crate::vr360::lenses_of(s, item)?;
        let found: Arc<Mutex<Option<Option<Spherical>>>> = Arc::default();
        let (out, vr) = (found.clone(), was.clone());
        let measure = move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::vr360::measure_lenses(item, &src, &vr, crate::vr360::ALIGN_FRAMES).1));
            *lock(&out) = Some(r.unwrap_or_default());
        };
        std::thread::Builder::new().name("filmcraft-align360".into()).spawn(measure).map_err(|_| "no thread to compare the pictures on")?;
        Ok(Self { item, was, found })
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The session's downloads and imports, and what the finished ones did.
#[derive(Default)]
pub struct Jobs {
    pending: Vec<Work>,
    outcomes: BTreeMap<u64, Value>,
}

/// Takes the running downloads and imports a step on. Called each UI frame and by `jobs.list`.
pub fn poll(s: &mut Session) {
    if s.insta360_jobs.pending.is_empty() {
        return;
    }
    // (taken out meanwhile: importing runs commands of its own)
    let mut still = Vec::new();
    for mut w in std::mem::take(&mut s.insta360_jobs.pending) {
        let Some(outcome) = w.advance(s) else {
            still.push(w);
            continue;
        };
        w.finish(s, &outcome);
        s.insta360_jobs.outcomes.insert(w.job, outcome);
        if s.insta360_jobs.outcomes.len() > MAX_OUTCOMES {
            s.insta360_jobs.outcomes.pop_first();
        }
    }
    still.append(&mut s.insta360_jobs.pending);
    s.insta360_jobs.pending = still;
}

impl Work {
    fn new(s: &Session, job: u64, cmd: &'static str, params: &Value) -> Self {
        Self {
            job,
            cmd,
            params: params.clone(),
            fetched: None,
            left: None,
            rows: Vec::new(),
            aligning: None,
            step: None,
            epoch: s.document_epoch(),
            t0: web_time::Instant::now(),
        }
    }

    /// One step: its outcome when it is done. At most one recording is imported a call, so that
    /// the window is drawn in between.
    fn advance(&mut self, s: &mut Session) -> Option<Value> {
        let progress = s.jobs.iter().find(|j| j.id == self.job).map(|j| j.progress.clone());
        // (before looking at what was fetched, which is there first)
        let ended = progress.as_ref().is_none_or(|p| p.finished.load(Ordering::Acquire));
        let mut out = json!({});
        if let Some(fetched) = &self.fetched {
            match lock(fetched).clone() {
                Some(Ok(d)) => out["downloads"] = json!(d),
                Some(Err(e)) => return Some(json!({"error": e})),
                None if ended => return Some(json!({"error": "stopped: nothing was downloaded"})),
                None => return None,
            }
            if bool_p(&self.params, "import") != Some(true) {
                return Some(out);
            }
        }
        let failed = |mut out: Value, why: String| {
            out["error"] = json!(why);
            Some(out)
        };
        if s.document_epoch() != self.epoch {
            return failed(out, "the project was replaced; the recordings are on disk but were not imported".into());
        }
        if progress.as_ref().is_none_or(|p| p.cancel.load(Ordering::Relaxed)) {
            out["recordings"] = json!(self.rows);
            return failed(out, "stopped".into());
        }
        if self.left.is_none() {
            let got: Vec<&Value> = out["downloads"].as_array().into_iter().flatten().filter(|d| d["path"].is_string()).map(|d| &d["name"]).collect();
            if got.is_empty() {
                return Some(out);
            }
            match chosen(s, &json!({"names": got}), self.cmd) {
                Ok((recs, _)) => self.left = Some(recs.into()),
                Err(e) => return failed(out, e.to_string()),
            }
            if let (Some(p), Some(l)) = (&progress, &self.left) {
                p.total.store(l.len() as u64, Ordering::Relaxed);
            }
        }
        if let Some(a) = &self.aligning {
            let lined_up = lock(&a.found).take()?;
            let item = a.item;
            let kept = lined_up
                .filter(|_| s.project.vr_of(item) == Some(&a.was))
                .is_some_and(|v| in_step(s, &mut self.step, |s| crate::vr360::keep_lenses(s, &[(item, v)])).is_ok());
            if let Some(last) = self.rows.last_mut() {
                last["aligned"] = json!(kept);
            }
            self.aligning = None;
        } else if let Some(r) = self.left.as_mut().and_then(VecDeque::pop_front) {
            if let Some(p) = &progress {
                *lock(&p.status) = format!("Importing {}", r.stem);
            }
            let (params, cmd) = (&self.params, self.cmd);
            let mut row = in_step(s, &mut self.step, |s| import_one(s, &r, params, cmd));
            if bool_p(params, "align").unwrap_or(true)
                && let Some(item) = to_align(s, &row)
            {
                match Aligning::start(s, item) {
                    Ok(a) => self.aligning = Some(a),
                    Err(_) => row["aligned"] = json!(false),
                }
            }
            self.rows.push(row);
        }
        if let Some(p) = &progress {
            p.done.store((self.rows.len() - usize::from(self.aligning.is_some())) as u64, Ordering::Relaxed);
        }
        if self.aligning.is_some() || self.left.as_ref().is_some_and(|l| !l.is_empty()) {
            return None;
        }
        match imported(std::mem::take(&mut self.rows)) {
            Ok(rows) => out["recordings"] = json!(rows),
            Err(e) => return failed(out, e),
        }
        Some(out)
    }

    /// Ends its job, unless the job ended by itself (a download that failed, or was all there was
    /// to do).
    fn finish(&self, s: &Session, outcome: &Value) {
        let Some(job) = s.jobs.iter().find(|j| j.id == self.job) else { return };
        if lock(&job.result).is_some() {
            return;
        }
        let said = match (outcome["error"].as_str(), outcome["recordings"].as_array()) {
            (Some(e), _) => Err(e.to_string()),
            (None, Some(rows)) => Ok(format!("{} of {} imported", rows.iter().filter(|r| r["imported"] == true).count(), rows.len())),
            (None, None) => Ok(lock(&job.progress.status).clone()),
        };
        crate::narration::finish(&job.progress, &job.result, said, self.t0);
    }
}

/// Runs `f` and folds what it edits into the undo step made so far (`step`), unless something else
/// was edited in between: then it is a step of its own.
fn in_step<T>(s: &mut Session, step: &mut Option<(usize, u64)>, f: impl FnOnce(&mut Session) -> T) -> T {
    let n = s.history.undo.len();
    let n0 = step.filter(|(n0, revision)| n == n0.saturating_add(1) && s.revision == *revision).map_or(n, |(n0, _)| n0);
    let out = f(s);
    crate::clip_ops::collapse_history(s, n0, IMPORT_STEP);
    *step = (s.history.undo.len() == n0.saturating_add(1)).then_some((n0, s.revision));
    out
}

/// What a finished download or import did (`insta360` in `jobs.list`).
pub fn outcome_json(s: &Session, job: u64) -> Option<Value> {
    s.insta360_jobs.outcomes.get(&job).cloned()
}

fn download(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = DOWNLOAD;
    let h = host(s, cmd)?;
    let names = strings(p, "names", cmd)?;
    if names.is_empty() {
        return Err(bad(cmd, "need `names`: the recordings to download (VID_20260913_114003_00_093, or Studio's short VID_093)"));
    }
    h.studio_ready().map_err(|e| bad(cmd, e))?;
    let wait = bool_p(p, "wait").unwrap_or(false);
    let label = format!("Downloading {} from the Insta360 cloud", if names.len() == 1 { names[0].clone() } else { format!("{} recordings", names.len()) });
    let job = crate::narration::new_job(s, label);
    job.progress.total.store(names.len() as u64, std::sync::atomic::Ordering::Relaxed);
    let (prog, res) = (job.progress.clone(), job.result.clone());
    let import = bool_p(p, "import").unwrap_or(wait);
    // the job goes on until what it fetched is imported, which the session does ([`poll`])
    let goes_on = import && !wait;
    let fetched = Fetched::default();
    let mine = fetched.clone();
    let wanted = names.clone();
    let id = crate::narration::spawn(s, job, wait, "filmcraft-insta360-download", move || {
        let t0 = web_time::Instant::now();
        let r = h.download(&wanted, true, &prog);
        let said = r.as_ref().map_err(String::clone).map(|d| {
            let done = d.iter().filter(|o| o.path.is_some()).count();
            prog.done.store(done as u64, Ordering::Relaxed);
            format!("{done} of {} downloaded", d.len())
        });
        *lock(&mine) = Some(r);
        match said {
            Ok(status) if goes_on => *lock(&prog.status) = status,
            said => crate::narration::finish(&prog, &res, said, t0),
        }
    })?;
    let mut out = json!({"job": id, "names": names});
    if !wait {
        let mut params = p.clone();
        if let Some(o) = params.as_object_mut() {
            o.insert("import".into(), json!(import));
        }
        let work = Work { fetched: Some(fetched), ..Work::new(s, id, cmd, &params) };
        s.insta360_jobs.pending.push(work);
        return Ok(out);
    }
    let done = lock(&fetched).clone();
    match done {
        Some(Ok(d)) => {
            out["downloads"] = json!(d);
            let got: Vec<&str> = d.iter().filter(|o| o.path.is_some()).map(|o| o.name.as_str()).collect();
            if import && !got.is_empty() {
                let (recs, _) = chosen(s, &json!({"names": got}), cmd)?;
                out["recordings"] = json!(import_recordings(s, &recs, p, cmd)?);
            }
            Ok(out)
        }
        Some(Err(e)) => Err(EngineError::Other(format!("{cmd}: {e}"))),
        None => Ok(out),
    }
}

/// The camera's own low-resolution copy of the recording at `path` — `LRV_<date>_<time>_01_<n>.lrv`
/// beside `VID_<date>_<time>_00_<n>.insv` (or `.mp4`) — when the host can list its folder.
pub(crate) fn camera_proxy(s: &Session, path: &str) -> Option<String> {
    let p = std::path::Path::new(path);
    let ext = p.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "insv" | "mp4") {
        return None;
    }
    let stem = p.file_stem()?.to_str()?;
    let ["VID", date, time, _, number] = stem.split('_').collect::<Vec<_>>()[..] else { return None };
    let dir = p.parent()?;
    let names = s.services.list_dir(&dir.to_string_lossy())?.ok()?;
    let fits = |name: &str| {
        let q = std::path::Path::new(name);
        let ext_ok = q.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "lrv" | "insv" | "mp4"));
        let parts: Vec<&str> = q.file_stem().and_then(|x| x.to_str()).unwrap_or_default().split('_').collect();
        ext_ok && matches!(parts[..], ["LRV", d, t, _, n] if d == date && t == time && n == number)
    };
    let name = names.into_iter().filter(|n| fits(n)).min()?;
    Some(dir.join(name).to_string_lossy().into_owned())
}

/// Attaches the camera's `.lrv` ([`camera_proxy`]) to each freshly imported recording among
/// `items` without a proxy — what the 360° analyses read ([`crate::vr360::analysis_view`]) — when
/// it fits (its length and rate checked); the ones attached. Part of the import's undo step.
pub(crate) fn attach_camera_proxies(s: &mut Session, items: &[filmcraft_project::ItemId]) -> Vec<Value> {
    let mut pairs = Vec::new();
    for &id in items {
        let Some(m) = s.project.item(id).and_then(|it| it.as_media()) else { continue };
        let filmcraft_project::MediaRef::File { path } = &m.media else { continue };
        if m.proxy.is_some() {
            continue;
        }
        if let Some(px) = camera_proxy(s, path)
            && crate::proxies::check_proxy(s, id, &px).is_ok()
        {
            pairs.push((id, px));
        }
    }
    let n0 = s.history.undo.len();
    if pairs.is_empty() || crate::proxies::attach(s, &pairs, true).is_err() {
        return Vec::new();
    }
    // (undoing the import, the step before, takes the proxies away with the items)
    if n0 > 0 {
        s.history.undo.truncate(n0);
    }
    pairs.into_iter().map(|(i, p)| json!({"item": i.0, "path": p})).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host over fixed recordings that downloads by "finding" them.
    struct Fake {
        recs: Vec<Recording>,
    }
    impl Insta360Host for Fake {
        fn default_folders(&self) -> Vec<String> {
            vec!["/fake".into()]
        }
        fn scan(&self, _folders: &[String]) -> Vec<Recording> {
            self.recs.clone()
        }
        fn studio_ready(&self) -> std::result::Result<(), String> {
            Ok(())
        }
        fn download(&self, names: &[String], _wait: bool, _progress: &filmcraft_export::Progress) -> std::result::Result<Vec<Downloaded>, String> {
            Ok(names.iter().map(|n| Downloaded { name: n.clone(), requested: true, path: Some(format!("/fake/{n}.insv")), why: None }).collect())
        }
    }

    fn rec(stem: &str, shot: &str, complete: bool) -> Recording {
        Recording {
            stem: stem.into(),
            kind: "video".into(),
            shot: shot.into(),
            path: format!("/nowhere/{stem}.insv"),
            bytes: 1,
            proxy: None,
            second_lens: None,
            complete,
            camera: Some("Insta360 X5".into()),
        }
    }

    fn session() -> Session {
        let host = std::sync::Arc::new(Fake {
            recs: vec![rec("VID_20260913_114003_00_093", "2026-09-13T11:40:03", true), rec("VID_20260912_214043_00_087", "2026-09-12T21:40:43", false)],
        });
        Session { insta360: Some(host), ..Default::default() }
    }

    #[test]
    fn listing_and_choosing() {
        let mut s = session();
        let all = s.execute("insta360.list", json!({})).unwrap();
        assert_eq!(all["recordings"].as_array().unwrap().len(), 2);
        let one = s.execute("insta360.list", json!({"since": "2026-09-13"})).unwrap();
        assert_eq!(one["recordings"][0]["stem"], "VID_20260913_114003_00_093");
        let named = s.execute("insta360.list", json!({"names": ["VID_087", "VID_999"]})).unwrap();
        assert_eq!(named["recordings"][0]["stem"], "VID_20260912_214043_00_087");
        assert_eq!(named["missing"], json!(["VID_999"]));
        // the files are not there: nothing imports, and it says why
        let e = s.execute("insta360.import", json!({"names": ["VID_093"]})).unwrap_err().to_string();
        assert!(e.contains("nothing was imported"), "{e}");
        let e = s.execute("insta360.import", json!({"names": ["VID_087"]})).unwrap_err().to_string();
        assert!(e.contains("still downloading"), "{e}");
    }

    #[test]
    fn without_a_host_the_commands_are_disabled() {
        let mut s = Session::default();
        assert!(s.execute("insta360.list", json!({})).is_err());
        assert!(!s.is_enabled("insta360.import"));
    }

    #[test]
    fn hostile_parameters_are_refused() {
        let mut s = session();
        for bad in [
            json!({"names": "VID_093"}),
            json!({"names": [1, 2]}),
            json!({"since": "yesterday"}),
            json!({"until": "2026-13-40"}),
            json!({"folders": [null]}),
            json!({"names": vec!["x"; MAX_NAMES + 1]}),
            json!({}),
        ] {
            assert!(s.execute("insta360.import", bad.clone()).is_err(), "{bad}");
        }
        assert!(s.execute("insta360.download", json!({})).is_err());
        assert!(s.execute("insta360.download", json!({"names": []})).is_err());
        assert!(s.execute("insta360.list", json!([1, 2, 3])).is_ok_and(|v| v["recordings"].as_array().is_some_and(|a| a.len() == 2)));
    }

    #[test]
    fn an_imported_recording_records_what_it_is() {
        let dir = crate::media_test_util::tmp_dir("insta360-provenance");
        let path = dir.join("VID_20260913_114003_00_093.mp4");
        crate::media_test_util::make_movie(&path, filmcraft_media::DemoScene::Plasma, 64, 32, 6);
        let mut r = rec("VID_20260913_114003_00_093", "2026-09-13T11:40:03", true);
        r.path = path.to_string_lossy().into_owned();
        let mut s = Session { insta360: Some(std::sync::Arc::new(Fake { recs: vec![r] })), ..Default::default() };
        let undo0 = s.history.undo.len();
        let out = s.execute("insta360.import", json!({"names": ["VID_093"]})).unwrap();
        let item = filmcraft_project::ItemId(out["recordings"][0]["item"].as_u64().unwrap());
        assert_eq!(s.history.undo.len(), undo0 + 1, "one undo step");
        let rec = filmcraft_project::provenance::of_item(s.project.item(item).unwrap()).unwrap().unwrap().record;
        assert_eq!(rec.origin, Some(filmcraft_project::provenance::Origin::Insta360));
        let i = rec.insta360.unwrap();
        assert_eq!(i.recording.as_deref(), Some("VID_20260913_114003_00_093"));
        assert_eq!(i.captured.as_deref(), Some("2026-09-13T11:40:03"));
        assert_eq!(i.camera.as_deref(), Some("Insta360 X5"));
        assert_eq!(i.from_cloud, None);
        assert!(rec.local.and_then(|l| l.imported_from).is_some_and(|p| p.ends_with("VID_20260913_114003_00_093.mp4")));
        // imported again, the item is reused: the same record, and no step for nothing
        let again = s.execute("insta360.import", json!({"names": ["VID_093"]})).unwrap();
        assert_eq!(again["recordings"][0]["item"], item.0);
        assert_eq!(s.history.undo.len(), undo0 + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_waited_download_reports_each_recording() {
        let mut s = session();
        let r = s.execute("insta360.download", json!({"names": ["VID_093"], "wait": true, "import": false})).unwrap();
        assert_eq!(r["downloads"][0]["requested"], true);
        assert!(r["job"].as_u64().is_some());
    }

    /// A session whose cloud holds two recordings: it, and their folder.
    fn cloud(name: &str) -> (Session, std::path::PathBuf) {
        let dir = crate::media_test_util::tmp_dir(name);
        // (of different lengths: the same content would be the same item)
        let recs =
            [("VID_20260913_114003_00_093", "2026-09-13T11:40:03", 6), ("VID_20260913_120000_00_094", "2026-09-13T12:00:00", 9)].map(|(stem, shot, frames)| {
                let path = dir.join(format!("{stem}.mp4"));
                crate::media_test_util::make_movie(&path, filmcraft_media::DemoScene::Plasma, 64, 32, frames);
                Recording { path: path.to_string_lossy().into_owned(), ..rec(stem, shot, true) }
            });
        (Session { insta360: Some(std::sync::Arc::new(Fake { recs: recs.into() })), ..Default::default() }, dir)
    }

    fn entry(s: &mut Session, job: u64) -> Value {
        let jobs = s.execute("jobs.list", json!({})).unwrap();
        jobs.as_array().unwrap().iter().find(|j| j["id"].as_u64() == Some(job)).unwrap().clone()
    }

    /// Waits until download `job` has its files, without bringing them in.
    fn fetched(s: &Session, job: u64) {
        let t0 = web_time::Instant::now();
        let work = s.insta360_jobs.pending.iter().find(|w| w.job == job).unwrap();
        while work.fetched.as_ref().unwrap().lock().unwrap().is_none() {
            assert!(t0.elapsed().as_secs() < 60);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn a_download_as_a_job_answers_and_imports_like_a_waited_one() {
        let ((mut a, dir), names) = (cloud("insta360-job"), json!(["VID_093", "VID_094"]));
        let waited = a.execute(DOWNLOAD, json!({"names": names, "wait": true})).unwrap();
        let mut b = Session { insta360: a.insta360.clone(), ..Default::default() };
        let undo0 = b.history.undo.len();
        let mut p = json!({"names": names, "wait": true});
        crate::waited::as_job(DOWNLOAD, &mut p);
        let mut w = crate::waited::Waiter::new(DOWNLOAD, b.execute(DOWNLOAD, p).unwrap()).unwrap();
        fetched(&b, w.job());
        // one recording at a time: the first look brings in one, and the job goes on
        let first = entry(&mut b, w.job());
        assert_eq!((&first["finished"], &first["done"], &first["total"]), (&json!(false), &json!(1), &json!(2)), "{first}");
        assert!(w.see(&first).is_none());
        let answer = w.see(&entry(&mut b, w.job())).unwrap().unwrap();
        assert_eq!(answer, waited);
        assert_eq!(b.history.undo.len(), undo0 + 1, "one undo step for both");
        let rows = answer["recordings"].as_array().unwrap();
        assert!(rows.len() == 2 && rows[0]["item"] != rows[1]["item"], "{answer}");
        for r in rows {
            let item = filmcraft_project::ItemId(r["item"].as_u64().unwrap());
            let rec = filmcraft_project::provenance::of_item(b.project.item(item).unwrap()).unwrap().unwrap().record;
            assert_eq!(rec.insta360.unwrap().from_cloud, Some(true), "where it came from is kept");
        }
        b.execute("edit.undo", json!({})).unwrap();
        assert!(b.project.items.values().all(|i| i.as_media().is_none()), "undone together");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_download_imports_only_when_asked_and_into_its_own_project() {
        let media = |s: &Session| s.project.items.values().filter(|i| i.as_media().is_some()).count();
        // not asked: the files are there, the project is as it was
        let (mut s, dir) = cloud("insta360-only-asked");
        let job = s.execute(DOWNLOAD, json!({"names": ["VID_093"]})).unwrap()["job"].as_u64().unwrap();
        fetched(&s, job);
        let e = entry(&mut s, job);
        assert_eq!((e["insta360"]["downloads"][0]["name"].as_str(), e["insta360"].get("recordings")), (Some("VID_093"), None));
        assert_eq!(media(&s), 0);
        // another project was opened meanwhile: not into that one
        let job = s.execute(DOWNLOAD, json!({"names": ["VID_093"], "import": true})).unwrap()["job"].as_u64().unwrap();
        fetched(&s, job);
        s.execute("file.newProject", json!({})).unwrap();
        poll(&mut s);
        assert!(outcome_json(&s, job).unwrap()["error"].as_str().unwrap().contains("not imported"));
        assert_eq!(media(&s), 0);
        // an edit in between is a step of its own, and is not swallowed by the import's
        let job = s.execute(DOWNLOAD, json!({"names": ["VID_093", "VID_094"], "import": true})).unwrap()["job"].as_u64().unwrap();
        fetched(&s, job);
        let undo0 = s.history.undo.len();
        poll(&mut s);
        s.execute("file.newBin", json!({"name": "Mine"})).unwrap();
        poll(&mut s);
        assert_eq!((media(&s), s.history.undo.len()), (2, undo0 + 3));
        // stopped after the first: what is in stays in, and the job says it was stopped
        s.execute("file.newProject", json!({})).unwrap();
        let job = s.execute(IMPORT, json!({"names": ["VID_093", "VID_094"], "wait": false})).unwrap()["job"].as_u64().unwrap();
        poll(&mut s);
        s.jobs.iter().find(|j| j.id == job).unwrap().progress.cancel.store(true, Ordering::Relaxed);
        let e = entry(&mut s, job);
        assert_eq!((&e["finished"], &e["result"]["error"], media(&s)), (&json!(true), &json!("stopped"), 1), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Lines up lenses as the recordings come in: on a thread of its own, with the same result as
    /// when the session does it, and not over what the user set meanwhile.
    #[test]
    fn a_jobs_lenses_are_lined_up_beside_the_session() {
        let (first, dir) = cloud("insta360-lenses");
        // the recordings already in the project, taken as the camera's two lenses side by side
        let make = || {
            let mut s = Session { insta360: first.insta360.clone(), ..Default::default() };
            let r = s.execute(IMPORT, json!({"all": true})).unwrap();
            let items: Vec<u64> = r["recordings"].as_array().unwrap().iter().map(|r| r["item"].as_u64().unwrap()).collect();
            s.execute("media.vrProperties", json!({"items": items, "projection": "dualFisheye"})).unwrap();
            (s, items)
        };
        let vr = |s: &Session, item: u64| s.project.vr_of(ItemId(item)).cloned().unwrap();
        let ((mut a, items), (mut b, _)) = (make(), make());
        let waited = a.execute(IMPORT, json!({"all": true})).unwrap();
        let mut w = crate::waited::Waiter::new(IMPORT, b.execute(IMPORT, json!({"all": true, "wait": false})).unwrap()).unwrap();
        poll(&mut b);
        assert!(b.insta360_jobs.pending[0].aligning.is_some(), "the lenses were compared before the session was free again");
        let t0 = web_time::Instant::now();
        let answer = loop {
            let e = entry(&mut b, w.job());
            if let Some(r) = w.see(&e) {
                break r.unwrap();
            }
            assert!(t0.elapsed().as_secs() < 60, "{e}");
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        assert_eq!(answer["recordings"], waited["recordings"]);
        assert!(answer["recordings"][0]["aligned"].is_boolean(), "{answer}");
        assert!(items.iter().all(|i| vr(&a, *i) == vr(&b, *i)));
        // the first one's projection changes while its lenses are compared
        let (mut c, items) = make();
        let job = c.execute(IMPORT, json!({"names": ["VID_093"], "wait": false})).unwrap()["job"].as_u64().unwrap();
        poll(&mut c);
        let item = c.insta360_jobs.pending[0].aligning.as_ref().unwrap().item.0;
        assert!(items.contains(&item));
        c.execute("media.vrProperties", json!({"items": [item], "projection": "equirectangular"})).unwrap();
        let mine = vr(&c, item);
        while outcome_json(&c, job).is_none() {
            assert!(t0.elapsed().as_secs() < 60);
            poll(&mut c);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!((&outcome_json(&c, job).unwrap()["recordings"][0]["aligned"], vr(&c, item)), (&json!(false), mine));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
