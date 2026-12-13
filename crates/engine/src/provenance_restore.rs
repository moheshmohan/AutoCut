//! Bringing back media whose files are gone, without the cloud where it can (plan
//! `provenance-and-backup-2026-12`, §4).
//!
//! | command | does |
//! |---|---|
//! | `provenance.restore` | for each missing item of `items` (or `all: true`), tries the steps below in order and stops at the first that works; relinks what it found (one undo step) and records how in the item's record (`restored: {method, exact}`). A job with progress and cancel (`jobs.list`, `jobs.cancel`; `wait: true` answers with the report) |
//!
//! The steps, each a `method` in the report:
//!
//! 1. **Find the file on this computer** (bit-exact when the identity matches):
//!    `googlePhotosCache` (the picker's download cache, by the record's media item id),
//!    `frameAtlas` (the catalogue's `local_path`, through [`AssetCatalog`]), then `search` (by
//!    identity, or by name for an item imported before identities, in the project's folder, the
//!    folders of its other media and `roots`, else the user's media folders; bounded by
//!    `maxDepth`, `maxFiles` and `searchSeconds`).
//! 2. **`replay`** a deterministic recipe ([`Replayer`], into a new folder under `dir`). The
//!    identity must match; a replay that differs is reported as "regenerated, differs" and not
//!    relinked.
//! 3. **`backup`**: the project's backup album. Not built yet (AV290): [`BackupSource`] is the
//!    seam, and the report says the step was skipped.
//! 4. **`lossyReplay`**: a recipe that is not bit-exact (neural music, cloned voices, local tools),
//!    seeded the same: close, not identical. Only with `allowLossy`, which also lets a cached
//!    download of the same Google Photos item that is not the same bytes stand in.
//! 5. **`picker`**: the Google Photos source picked again by the picker agent ([`Repicker`]:
//!    Chrome and the user at the desk), one session for all of them. Only with `allowChrome`; the
//!    download is Google's re-encode, never the original bytes.
//!
//! A relinked file passes Link Media's checks (identity for the exact steps, length always). A
//! Script with marked takes on the item is never relinked here (`needsReview`). `dryRun` runs the
//! read-only finding of step 1 and reports what each step would do: no file written, no relink, no
//! record. A cancelled job changes nothing in the project. Files a replay wrote stay in their
//! folder, named in the report.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use filmcraft_project::provenance::{self as pv, Provenance, Recipe};
use filmcraft_project::{ItemId, MediaIdentity};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad};
use crate::provenance_scan::{self as scan, AssetCatalog, AssetMatch, AssetQuery};
use crate::{Result, Services, Session};

pub const RESTORE: &str = "provenance.restore";

/// Most items one restore takes.
pub const MAX_ITEMS: usize = 2_000;
/// Most search roots.
pub const MAX_ROOTS: usize = 128;
/// The search's defaults and bounds.
pub const DEFAULT_SEARCH_SECONDS: u64 = 120;
pub const MAX_SEARCH_SECONDS: u64 = 3_600;
pub const DEFAULT_MAX_FILES: u64 = 200_000;
pub const MAX_MAX_FILES: u64 = 2_000_000;
pub const DEFAULT_MAX_DEPTH: u64 = 12;
pub const MAX_MAX_DEPTH: u64 = 32;
/// The longest path taken from parameters.
const MAX_PATH_CHARS: usize = 4096;
/// Entries of a cache folder looked at.
const MAX_CACHE_ENTRIES: usize = 64;
/// Finished restores whose reports are kept for `jobs.list`.
const MAX_FINISHED: usize = 32;
/// A replayed file is hashed only up to this size (generated audio is far smaller).
const MAX_HASH_BYTES: u64 = 1 << 30;
/// The folder replays are written into, beside the project.
const FOLDER: &str = "Restored Media";

/// A way back, in the order they are tried.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Method {
    GooglePhotosCache,
    FrameAtlas,
    Search,
    Replay,
    Backup,
    LossyReplay,
    Picker,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::GooglePhotosCache => "googlePhotosCache",
            Method::FrameAtlas => "frameAtlas",
            Method::Search => "search",
            Method::Replay => "replay",
            Method::Backup => "backup",
            Method::LossyReplay => "lossyReplay",
            Method::Picker => "picker",
        }
    }

    /// The file it gives is meant to be the original's bytes.
    fn meant_exact(self) -> bool {
        matches!(self, Method::GooglePhotosCache | Method::FrameAtlas | Method::Search | Method::Replay)
    }
}

/// Making a recipe's media again. The default, [`SessionReplayer`], runs the recipe's command in
/// a fresh session; tests install a fake in [`scan::ProvenanceState::replayer`].
pub trait Replayer: Send + Sync {
    /// Run `recipe` again into the empty folder `dir` and give the file that stands for the item
    /// (`recipe.output`, when the command made several). `extra`: parameters the project keeps
    /// beside the record (a narration's script). Blocking; stops with an error once `cancelled()`.
    fn replay(&self, recipe: &Recipe, extra: &Value, dir: &Path, cancelled: &dyn Fn() -> bool) -> std::result::Result<PathBuf, String>;
}

/// Step 3, the project's backup album in Google Photos (AV290). Nothing installs one yet.
pub trait BackupSource: Send + Sync {
    /// Download the backup the record names (`record.backup`) into the empty folder `dir`,
    /// unpacked (a title card's audio as WAV): the file, and whether it is lossy. `Ok(None)`: no
    /// backup of it was found. Blocking.
    fn fetch(&self, record: &Provenance, dir: &Path, cancelled: &dyn Fn() -> bool) -> std::result::Result<Option<(PathBuf, bool)>, String>;
}

/// One item to pick again: when it was taken and what it is.
#[derive(Clone, Debug, PartialEq)]
pub struct RepickWanted {
    pub item: u64,
    /// RFC 3339.
    pub captured: String,
    /// `video` or `photo`.
    pub kind: &'static str,
    pub media_item_id: Option<String>,
}

/// One item a re-pick brought to disk.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Repicked {
    pub path: PathBuf,
    pub media_item_id: Option<String>,
    /// RFC 3339.
    pub captured: Option<String>,
}

/// Picking Google Photos sources again through the picker agent (Chrome, the local vision model,
/// the user at the desk). Hosts install one in [`scan::ProvenanceState::repicker`]; tests a fake.
pub trait Repicker: Send + Sync {
    /// Whether a pick can start (signed in, the agent's grants), from what is on disk.
    fn ready(&self) -> std::result::Result<(), String>;
    /// Pick `wanted` in one session and download them. Blocking (minutes); stops once
    /// `cancelled()`.
    fn repick(&self, wanted: &[RepickWanted], progress: &mut dyn FnMut(&str), cancelled: &dyn Fn() -> bool) -> std::result::Result<Vec<Repicked>, String>;
}

/// A restore whose job has not been applied yet.
pub struct PendingRestore {
    pub job: u64,
    epoch: u64,
    outcome: Arc<Mutex<Option<JobOutcome>>>,
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: RESTORE,
        label: "Restore Missing Media",
        menu: &[],
        shortcut: None,
        params: r#"{"items":[id]?|"all":bool,"dryRun":bool=false,"allowLossy":bool=false,"allowChrome":bool=false,"roots":[path]?,"dir":path?,"searchSeconds":1..3600=120,"maxFiles":1..2000000=200000,"maxDepth":1..32=12,"wait":bool=false}"#,
        enabled: always,
        run: restore,
        journal: true,
    }]
}

// ---- the replayer of this build ------------------------------------------------------------

/// Replays a recipe by running its command in a fresh session of its own (on the job's thread),
/// into the folder it is given, nothing placed: `audio.generate` (sounds, music and their stems),
/// `tts.create` (a narration, its script from the project) and `music.generateNeural` (when the
/// model is installed).
pub struct SessionReplayer {
    pub services: Arc<dyn Services>,
}

impl Replayer for SessionReplayer {
    fn replay(&self, recipe: &Recipe, extra: &Value, dir: &Path, cancelled: &dyn Fn() -> bool) -> std::result::Result<PathBuf, String> {
        if cancelled() {
            return Err("cancelled".into());
        }
        let Value::Object(mut p) = recipe.params.clone() else { return Err("the recipe has no parameters to run".into()) };
        if let Value::Object(e) = extra {
            p.extend(e.clone());
        }
        p.insert("dir".into(), json!(dir.to_string_lossy()));
        let mut s = Session::new(self.services.clone());
        match recipe.command.as_str() {
            "audio.generate" => {
                p.insert("place".into(), json!(false));
            }
            "music.generateNeural" => {
                p.insert("place".into(), json!(false));
                p.insert("wait".into(), json!(true));
            }
            "tts.create" => {
                // a narration is spoken into a sequence: a scratch one here
                s.execute("file.newSequence", json!({"name": "Restore"})).map_err(|e| e.to_string())?;
                p.insert("check".into(), json!("off"));
                p.insert("time".into(), json!(0));
            }
            other => return Err(format!("replaying `{}` is not built yet", other.chars().take(80).collect::<String>())),
        }
        let r = s.execute(&recipe.command, Value::Object(p)).map_err(|e| e.to_string())?;
        let path = match recipe.output.as_deref() {
            Some(out) => r["stems"].as_array().and_then(|a| a.iter().find(|x| x["stem"].as_str() == Some(out))).and_then(|x| x["path"].as_str()),
            None => r["path"].as_str(),
        };
        path.map(PathBuf::from).ok_or_else(|| "the replay made no file".to_string())
    }
}

// ---- what a restore is asked ---------------------------------------------------------------

/// One missing item, as the job sees it.
#[derive(Clone)]
struct Task {
    item: ItemId,
    name: String,
    old_path: String,
    file_name: String,
    identity: Option<MediaIdentity>,
    sha256: Option<String>,
    google_id: Option<String>,
    asset_id: Option<String>,
    query: AssetQuery,
    recipe: Option<Recipe>,
    extra: Value,
    has_backup: bool,
    record: Provenance,
    /// (captured, kind) for a re-pick.
    repick: Option<(String, &'static str)>,
}

/// The search's bounds.
#[derive(Clone, Copy)]
struct Limits {
    depth: usize,
    files: usize,
    time: Duration,
}

/// Everything the job needs, taken from the session before it starts.
struct Ctx {
    services: Arc<dyn Services>,
    cache_root: Option<PathBuf>,
    catalog: Option<Arc<dyn AssetCatalog>>,
    replayer: Arc<dyn Replayer>,
    backup: Option<Arc<dyn BackupSource>>,
    repicker: Option<Arc<dyn Repicker>>,
    roots: Vec<PathBuf>,
    out_dir: PathBuf,
    limits: Limits,
    dry_run: bool,
    allow_lossy: bool,
    allow_chrome: bool,
}

/// A file one step found for an item.
#[derive(Clone, Debug)]
struct Found {
    path: String,
    method: Method,
    /// Its identity matched the one recorded (or its SHA-256 did).
    exact: bool,
    /// There was nothing recorded to compare it with.
    unverified: bool,
}

/// What the job made of one item.
#[derive(Clone, Debug, Default)]
struct ItemOutcome {
    found: Option<Found>,
    /// Steps a dry run would take next (none found on disk).
    would: Option<Method>,
    tried: Vec<Value>,
    /// Files that came back but are not the item's (a replay that differs): reported, not relinked.
    differs: Vec<Value>,
}

/// What a restore job brought back.
#[derive(Default)]
struct JobOutcome {
    items: Vec<(Task, ItemOutcome)>,
    cancelled: bool,
    dry_run: bool,
    notes: BTreeMap<&'static str, String>,
    searched: Value,
}

// ---- parameters ------------------------------------------------------------------------------

fn path_list(p: &Value, key: &str) -> Result<Option<Vec<PathBuf>>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => {
            if a.len() > MAX_ROOTS {
                return Err(bad(RESTORE, format!("at most {MAX_ROOTS} `{key}`")));
            }
            a.iter()
                .map(|v| match v.as_str() {
                    Some(s) if !s.trim().is_empty() && s.chars().count() <= MAX_PATH_CHARS && !s.contains('\0') && Path::new(s.trim()).is_absolute() => {
                        Ok(PathBuf::from(s.trim()))
                    }
                    _ => Err(bad(RESTORE, format!("every `{key}` entry must be an absolute folder path"))),
                })
                .collect::<Result<Vec<_>>>()
                .map(Some)
        }
        Some(_) => Err(bad(RESTORE, format!("`{key}` must be a list of folder paths"))),
    }
}

fn bounded(p: &Value, key: &str, max: u64, default: u64) -> Result<u64> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_u64().filter(|n| (1..=max).contains(n)).ok_or_else(|| bad(RESTORE, format!("`{key}` must be a whole number from 1 to {max}"))),
    }
}

/// The user's media folders that exist (Movies, Pictures, Music, Downloads, Desktop).
fn default_roots(s: &Session) -> Vec<PathBuf> {
    let Some(home) = s.services.home_dir() else { return Vec::new() };
    ["Movies", "Videos", "Pictures", "Music", "Downloads", "Desktop"].iter().map(|d| Path::new(&home).join(d)).filter(|d| d.is_dir()).collect()
}

/// Folders worth searching first: the project's, and those its media live in.
fn project_roots(s: &Session) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut add = |d: &Path| {
        if out.len() < MAX_ROOTS && d.is_absolute() && d.is_dir() && !out.iter().any(|o| o == d) {
            out.push(d.to_path_buf());
        }
    };
    if let Some(dir) = s.path.as_deref().and_then(|p| Path::new(p).parent()) {
        add(dir);
    }
    for it in s.project.items.values() {
        if let Some(path) = it.as_media().and_then(scan::file_path)
            && let Some(dir) = Path::new(path).parent()
        {
            add(dir);
        }
    }
    out
}

/// The job's task for missing item `id`, or why there is none.
fn task_of(s: &Session, id: ItemId) -> std::result::Result<Task, &'static str> {
    let it = s.project.item(id).ok_or("not in the project")?;
    let m = it.as_media().ok_or("not a media item")?;
    let path = scan::file_path(m).ok_or("made by a built-in generator: nothing to restore")?;
    if m.offline {
        return Err("made offline: Link Media relinks it");
    }
    if !scan::is_missing(s, m) {
        return Err("not missing");
    }
    let (record, _) = scan::record_of(it).unwrap_or_default();
    let file_name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let identity = m.identity.or_else(|| record.file.as_ref().and_then(pv::FileInfo::identity));
    let sha256 = record.file.as_ref().and_then(|f| f.sha256.clone()).filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));
    let google_id = record.google_photos.as_ref().and_then(|g| g.media_item_id.as_deref()).and_then(scan::clean_id).or_else(|| scan::cache_path_id(path));
    let asset_id = record.frame_atlas.as_ref().and_then(|f| f.asset_id.clone()).filter(|a| !a.trim().is_empty());
    let captured = scan::captured_of(&record, None).filter(|c| scan::unix_of(c).is_some());
    let still = matches!(m.info.kind, filmcraft_media::MediaKind::Still);
    let kind = if still {
        Some("photo")
    } else if m.info.video.is_some() {
        Some("video")
    } else {
        None
    };
    let duration = m.info.duration.seconds();
    let query = AssetQuery {
        asset_id: asset_id.clone(),
        file_name: (!file_name.is_empty()).then(|| file_name.clone()),
        captured: captured.clone(),
        duration_seconds: (!still && duration.is_finite() && duration > 0.0).then_some(duration),
        bytes: identity.map(|i| i.size),
    };
    let recipe = record.recipe.clone().filter(|r| !r.command.trim().is_empty());
    // what the project keeps beside the record: a narration's script
    let extra = match (recipe.as_ref().map(|r| r.command.as_str()), s.project.narrations.get(&id)) {
        (Some("tts.create" | "tts.edit"), Some(n)) => json!({"text": n.text}),
        _ => json!({}),
    };
    let repick = match (captured, kind) {
        (Some(c), Some(k)) if google_id.is_some() || record.google_photos.is_some() => Some((c, k)),
        _ => None,
    };
    Ok(Task {
        item: id,
        name: it.name.clone(),
        old_path: path.to_string(),
        file_name,
        identity,
        sha256,
        google_id,
        asset_id,
        query,
        recipe,
        extra,
        has_backup: !record.backup.is_empty(),
        record,
        repick,
    })
}

// ---- the job ---------------------------------------------------------------------------------

fn cancelled(prog: &filmcraft_export::Progress) -> bool {
    prog.cancel.load(Ordering::Relaxed)
}

fn status(prog: &filmcraft_export::Progress, line: String) {
    *prog.status.lock().unwrap_or_else(PoisonError::into_inner) = line;
}

/// How `path` compares with what the task recorded: (exact, unverified).
fn compare(ctx: &Ctx, t: &Task, path: &str) -> (bool, bool) {
    if let Some(want) = t.identity {
        return (crate::relink::identity_of(&*ctx.services, path).ok() == Some(want), false);
    }
    if let Some(want) = &t.sha256 {
        let same = ctx.services.file_size(path).is_ok_and(|n| n <= MAX_HASH_BYTES)
            && ctx.services.read_file_bounded(path, MAX_HASH_BYTES).is_ok_and(|b| crate::provenance::sha256_hex(&b).eq_ignore_ascii_case(want));
        return (same, false);
    }
    (false, true)
}

/// The first complete file of the cache folder of media item `id`.
fn in_cache(root: &Path, id: &str) -> Option<PathBuf> {
    let id = scan::clean_id(id)?;
    let dir = root.join(id);
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir).ok()?.flatten().take(MAX_CACHE_ENTRIES).map(|e| e.path()).collect();
    entries.sort();
    entries.into_iter().find(|p| {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        !name.starts_with('.') && !name.ends_with(".part") && !name.ends_with(".json") && std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file())
    })
}

/// Accept a file found by a step of `method`: exact, or (with `allowLossy`) another copy of the
/// same source; otherwise it is one that differs.
fn judge(ctx: &Ctx, t: &Task, out: &mut ItemOutcome, method: Method, path: String) -> bool {
    let (exact, unverified) = compare(ctx, t, &path);
    if exact || unverified || (ctx.allow_lossy && matches!(method, Method::GooglePhotosCache | Method::FrameAtlas)) {
        out.tried.push(json!({"step": method.as_str(), "result": if exact { "found" } else if unverified { "found (nothing recorded to compare it with)" } else { "found another copy (allowLossy)" }, "path": path}));
        out.found = Some(Found { path, method, exact, unverified });
        return true;
    }
    let why = match method {
        Method::Replay => "regenerated, differs: its identity is not the one recorded",
        _ => "found, but it is not the same file (pass allowLossy to use it anyway)",
    };
    out.tried.push(json!({"step": method.as_str(), "result": why, "path": path}));
    out.differs.push(json!({"method": method.as_str(), "path": path, "why": why}));
    false
}

/// Step 1a and 1b for one task: the cache, then FrameAtlas.
fn find_known(ctx: &Ctx, t: &Task, out: &mut ItemOutcome, notes: &mut BTreeMap<&'static str, String>) -> bool {
    if let Some(id) = &t.google_id {
        match ctx.cache_root.as_deref().and_then(|root| in_cache(root, id)) {
            Some(p) => {
                if judge(ctx, t, out, Method::GooglePhotosCache, p.to_string_lossy().into_owned()) {
                    return true;
                }
            }
            None => out.tried.push(json!({"step": Method::GooglePhotosCache.as_str(), "result": "not in the cache"})),
        }
    }
    let Some(catalog) = &ctx.catalog else {
        notes.entry("frameAtlas").or_insert_with(|| scan::NOT_CONNECTED.to_string());
        return false;
    };
    let q = if t.asset_id.is_some() { AssetQuery { asset_id: t.asset_id.clone(), ..Default::default() } } else { t.query.clone() };
    if q.asset_id.is_none() && q.file_name.is_none() {
        return false;
    }
    let found: Vec<AssetMatch> = match catalog.lookup(&q) {
        Ok(v) => v.into_iter().take(scan::MAX_MATCHES).filter_map(AssetMatch::checked).collect(),
        Err(e) => {
            out.tried.push(json!({"step": Method::FrameAtlas.as_str(), "result": format!("FrameAtlas: {}", e.chars().take(300).collect::<String>())}));
            return false;
        }
    };
    let fits = |m: &AssetMatch| match &t.asset_id {
        Some(a) => m.asset_id == *a,
        None => m.file_name.as_deref().zip(t.query.file_name.as_deref()).is_some_and(|(x, y)| x.eq_ignore_ascii_case(y)),
    };
    let local = found.iter().filter(|m| fits(m)).filter_map(|m| m.local_path.clone()).find(|p| ctx.services.file_size(p).is_ok());
    match local {
        Some(p) => judge(ctx, t, out, Method::FrameAtlas, p),
        None => {
            out.tried.push(json!({"step": Method::FrameAtlas.as_str(), "result": "no local copy in the catalogue"}));
            false
        }
    }
}

/// Step 1c for every task still missing: one bounded walk over the roots. Files whose size is a
/// wanted identity's are fingerprinted; items with no identity are matched by name.
fn search(ctx: &Ctx, tasks: &[Task], outs: &mut [ItemOutcome], prog: &filmcraft_export::Progress) -> Value {
    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (k, t) in tasks.iter().enumerate() {
        if outs.get(k).is_some_and(|o| o.found.is_some()) {
            continue;
        }
        match t.identity {
            Some(id) => by_size.entry(id.size).or_default().push(k),
            None if !t.file_name.is_empty() => by_name.entry(t.file_name.to_lowercase()).or_default().push(k),
            None => {}
        }
    }
    let wanted = by_size.values().map(Vec::len).sum::<usize>() + by_name.values().map(Vec::len).sum::<usize>();
    if wanted == 0 {
        return json!({"files": 0, "roots": 0});
    }
    let t0 = web_time::Instant::now();
    let (mut files, mut stopped) = (0usize, None::<&str>);
    let mut seen_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut left = wanted;
    'roots: for root in &ctx.roots {
        let mut queue = VecDeque::from([(root.clone(), 0usize)]);
        while let Some((dir, depth)) = queue.pop_front() {
            if !seen_dirs.insert(dir.clone()) {
                continue;
            }
            if cancelled(prog) {
                stopped = Some("cancelled");
                break 'roots;
            }
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            let mut entries: Vec<_> = rd.flatten().take(ctx.limits.files.saturating_add(1)).collect();
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                let Ok(ft) = e.file_type() else { continue };
                let p = e.path();
                // folders are followed only as themselves: a symlinked folder could loop
                if ft.is_dir() {
                    if depth < ctx.limits.depth {
                        queue.push_back((p, depth + 1));
                    }
                    continue;
                }
                let meta = if ft.is_symlink() { std::fs::metadata(&p) } else { e.metadata() };
                let Ok(meta) = meta else { continue };
                if !meta.is_file() {
                    continue;
                }
                files += 1;
                if files > ctx.limits.files {
                    stopped = Some("file limit");
                    break 'roots;
                }
                if files % 256 == 0 {
                    if t0.elapsed() > ctx.limits.time {
                        stopped = Some("time limit");
                        break 'roots;
                    }
                    if cancelled(prog) {
                        stopped = Some("cancelled");
                        break 'roots;
                    }
                }
                let path = p.to_string_lossy().into_owned();
                if let Some(ks) = by_size.get(&meta.len()) {
                    let open: Vec<usize> = ks.iter().copied().filter(|k| outs.get(*k).is_some_and(|o| o.found.is_none())).collect();
                    if !open.is_empty()
                        && let Ok(id) = crate::relink::identity_of(&*ctx.services, &path)
                    {
                        for k in open {
                            if tasks.get(k).and_then(|t| t.identity) == Some(id)
                                && let Some(o) = outs.get_mut(k)
                            {
                                o.tried.push(json!({"step": Method::Search.as_str(), "result": "found", "path": path}));
                                o.found = Some(Found { path: path.clone(), method: Method::Search, exact: true, unverified: false });
                                left = left.saturating_sub(1);
                            }
                        }
                    }
                }
                if let Some(ks) = by_name.get(&name.to_lowercase()) {
                    for k in ks.clone() {
                        if let Some(o) = outs.get_mut(k)
                            && o.found.is_none()
                        {
                            o.tried.push(json!({"step": Method::Search.as_str(), "result": "found by name (no identity was recorded)", "path": path}));
                            o.found = Some(Found { path: path.clone(), method: Method::Search, exact: false, unverified: true });
                            left = left.saturating_sub(1);
                        }
                    }
                }
                if left == 0 {
                    break 'roots;
                }
            }
        }
    }
    for (k, o) in outs.iter_mut().enumerate() {
        let asked = tasks.get(k).is_some_and(|t| t.identity.is_some() || !t.file_name.is_empty());
        if asked && o.found.is_none() {
            o.tried.push(json!({"step": Method::Search.as_str(), "result": match stopped {
                Some(why) => format!("not found before the search stopped ({why})"),
                None => "not found".to_string(),
            }}));
        }
    }
    json!({"roots": ctx.roots.len(), "files": files.min(ctx.limits.files), "seconds": t0.elapsed().as_secs_f64(), "stopped": stopped})
}

/// A new, empty folder for one item's replay under the restore folder.
fn fresh_dir(ctx: &Ctx, item: ItemId) -> std::result::Result<PathBuf, String> {
    for n in 0..1000u32 {
        let d = ctx.out_dir.join(if n == 0 { format!("item {}", item.0) } else { format!("item {} ({n})", item.0) });
        match std::fs::symlink_metadata(&d) {
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
                return Ok(d);
            }
            Err(e) => return Err(format!("{}: {e}", d.display())),
        }
    }
    Err(format!("{}: no free folder name", ctx.out_dir.display()))
}

/// Steps 2 to 4 for one task.
fn make_again(ctx: &Ctx, t: &Task, out: &mut ItemOutcome, prog: &filmcraft_export::Progress, notes: &mut BTreeMap<&'static str, String>) {
    let is_cancelled = || cancelled(prog);
    let recipe = t.recipe.as_ref();
    // 2: a deterministic recipe
    match recipe {
        Some(r) if r.deterministic => {
            if ctx.dry_run {
                out.would = Some(Method::Replay);
                return;
            }
            let made = fresh_dir(ctx, t.item).and_then(|d| ctx.replayer.replay(r, &t.extra, &d, &is_cancelled));
            match made {
                Ok(p) => {
                    if judge(ctx, t, out, Method::Replay, p.to_string_lossy().into_owned()) {
                        return;
                    }
                }
                Err(e) => out.tried.push(json!({"step": Method::Replay.as_str(), "result": format!("failed: {}", e.chars().take(300).collect::<String>())})),
            }
        }
        Some(_) => {}
        None => out.tried.push(json!({"step": Method::Replay.as_str(), "result": "no recipe"})),
    }
    if is_cancelled() {
        return;
    }
    // 3: the backup album (AV290)
    if t.has_backup {
        match &ctx.backup {
            None => {
                out.tried.push(json!({"step": Method::Backup.as_str(), "result": "skipped: restoring from the backup album is not built yet (AV290)"}));
                notes.entry("backup").or_insert_with(|| "restoring from the project's backup album comes with AV290".to_string());
            }
            Some(_) if ctx.dry_run => {
                out.would = Some(Method::Backup);
                return;
            }
            Some(b) => match fresh_dir(ctx, t.item).and_then(|d| b.fetch(&t.record, &d, &is_cancelled)) {
                Ok(Some((p, lossy))) => {
                    let path = p.to_string_lossy().into_owned();
                    let (exact, _) = compare(ctx, t, &path);
                    out.tried.push(json!({"step": Method::Backup.as_str(), "result": "downloaded", "path": path, "lossy": lossy}));
                    out.found = Some(Found { path, method: Method::Backup, exact: exact && !lossy, unverified: false });
                    return;
                }
                Ok(None) => out.tried.push(json!({"step": Method::Backup.as_str(), "result": "no backup found"})),
                Err(e) => out.tried.push(json!({"step": Method::Backup.as_str(), "result": format!("failed: {}", e.chars().take(300).collect::<String>())})),
            },
        }
    }
    // 4: a recipe that is not bit-exact
    if let Some(r) = recipe.filter(|r| !r.deterministic) {
        if !ctx.allow_lossy {
            out.tried.push(json!({"step": Method::LossyReplay.as_str(), "result": "skipped: makes a close copy, not the same file (pass allowLossy)"}));
        } else if ctx.dry_run {
            out.would = Some(Method::LossyReplay);
        } else {
            match fresh_dir(ctx, t.item).and_then(|d| ctx.replayer.replay(r, &t.extra, &d, &is_cancelled)) {
                Ok(p) => {
                    let path = p.to_string_lossy().into_owned();
                    let (exact, _) = compare(ctx, t, &path);
                    out.tried.push(json!({"step": Method::LossyReplay.as_str(), "result": "made a close copy", "path": path}));
                    out.found = Some(Found { path, method: Method::LossyReplay, exact, unverified: false });
                }
                Err(e) => {
                    out.tried.push(json!({"step": Method::LossyReplay.as_str(), "result": format!("failed: {}", e.chars().take(300).collect::<String>())}))
                }
            }
        }
    }
}

/// Step 5 for every task still missing that has a Google Photos source: one picking session.
fn repick(ctx: &Ctx, tasks: &[Task], outs: &mut [ItemOutcome], prog: &filmcraft_export::Progress, notes: &mut BTreeMap<&'static str, String>) {
    let open: Vec<usize> = (0..tasks.len()).filter(|k| outs.get(*k).is_some_and(|o| o.found.is_none() && o.would.is_none())).collect();
    let mut wanted = Vec::new();
    for k in open {
        let (Some(t), Some(o)) = (tasks.get(k), outs.get_mut(k)) else { continue };
        let Some((captured, kind)) = &t.repick else {
            if t.google_id.is_some() {
                o.tried.push(json!({"step": Method::Picker.as_str(), "result": "no capture time or kind to find it by in the picker"}));
            }
            continue;
        };
        if !ctx.allow_chrome {
            o.tried.push(json!({"step": Method::Picker.as_str(), "result": "skipped: picks it again in Chrome, a re-encode (pass allowChrome, with the user at the desk)"}));
            continue;
        }
        if ctx.dry_run {
            o.would = Some(Method::Picker);
            continue;
        }
        wanted.push((k, RepickWanted { item: t.item.0, captured: captured.clone(), kind, media_item_id: t.google_id.clone() }));
    }
    if wanted.is_empty() {
        return;
    }
    let refuse = |outs: &mut [ItemOutcome], why: String| {
        for (k, _) in &wanted {
            if let Some(o) = outs.get_mut(*k) {
                o.tried.push(json!({"step": Method::Picker.as_str(), "result": why.clone()}));
            }
        }
    };
    let Some(picker) = &ctx.repicker else {
        notes.insert("picker", "the Google Photos picker agent is not available in this app".into());
        refuse(outs, "skipped: the picker agent is not available here".into());
        return;
    };
    if let Err(e) = picker.ready() {
        let e: String = e.chars().take(300).collect();
        notes.insert("picker", e.clone());
        refuse(outs, format!("skipped: {e}"));
        return;
    }
    status(prog, format!("Picking {} item(s) again in Google Photos", wanted.len()));
    let asks: Vec<RepickWanted> = wanted.iter().map(|(_, w)| w.clone()).collect();
    let mut say = |line: &str| status(prog, line.chars().take(300).collect());
    let got = match picker.repick(&asks, &mut say, &|| cancelled(prog)) {
        Ok(v) => v,
        Err(e) => {
            refuse(outs, format!("failed: {}", e.chars().take(300).collect::<String>()));
            return;
        }
    };
    let mut used = vec![false; got.len()];
    for (k, w) in &wanted {
        let hit = got.iter().enumerate().find(|(i, g)| {
            !used.get(*i).copied().unwrap_or(true)
                && ((w.media_item_id.is_some() && g.media_item_id.as_deref().and_then(scan::clean_id) == w.media_item_id)
                    || g.captured.as_deref().is_some_and(|c| scan::same_moment(c, &w.captured)))
        });
        let Some(o) = outs.get_mut(*k) else { continue };
        match hit.map(|(i, g)| (i, g.path.to_string_lossy().into_owned())) {
            Some((i, path)) if ctx.services.file_size(&path).is_ok() => {
                if let Some(u) = used.get_mut(i) {
                    *u = true;
                }
                let t = tasks.get(*k);
                let exact = t.is_some_and(|t| compare(ctx, t, &path).0);
                o.tried.push(json!({"step": Method::Picker.as_str(), "result": "picked again (Google's re-encode)", "path": path}));
                o.found = Some(Found { path, method: Method::Picker, exact, unverified: false });
            }
            _ => o.tried.push(json!({"step": Method::Picker.as_str(), "result": "not picked"})),
        }
    }
}

/// The job's outcome from what it did so far.
fn outcome(tasks: Vec<Task>, outs: Vec<ItemOutcome>, was_cancelled: bool, ctx: &Ctx, notes: BTreeMap<&'static str, String>, searched: Value) -> JobOutcome {
    JobOutcome { items: tasks.into_iter().zip(outs).collect(), cancelled: was_cancelled, dry_run: ctx.dry_run, notes, searched }
}

/// One more item settled: the job's progress.
fn tick(prog: &filmcraft_export::Progress) {
    let total = prog.total.load(Ordering::Relaxed);
    let done = prog.done.load(Ordering::Relaxed).saturating_add(1).min(total);
    prog.done.store(done, Ordering::Relaxed);
}

/// The whole job: every step for every task, in order.
fn run(tasks: Vec<Task>, ctx: &Ctx, prog: &filmcraft_export::Progress) -> JobOutcome {
    let mut outs: Vec<ItemOutcome> = vec![ItemOutcome::default(); tasks.len()];
    let mut notes = BTreeMap::new();
    // 1: on this computer
    status(prog, format!("Looking for {} missing item(s) on this computer", tasks.len()));
    for k in 0..tasks.len() {
        if cancelled(prog) {
            return outcome(tasks, outs, true, ctx, notes, Value::Null);
        }
        if let (Some(t), Some(o)) = (tasks.get(k), outs.get_mut(k))
            && find_known(ctx, t, o, &mut notes)
        {
            tick(prog);
        }
    }
    let searched = search(ctx, &tasks, &mut outs, prog);
    for o in &outs {
        if o.found.as_ref().is_some_and(|f| f.method == Method::Search) {
            tick(prog);
        }
    }
    if cancelled(prog) {
        return outcome(tasks, outs, true, ctx, notes, searched);
    }
    // 2–4: made again
    for k in 0..tasks.len() {
        if cancelled(prog) {
            return outcome(tasks, outs, true, ctx, notes, searched);
        }
        let (Some(t), Some(o)) = (tasks.get(k), outs.get_mut(k)) else { continue };
        if o.found.is_some() {
            continue;
        }
        status(prog, format!("Making \u{201c}{}\u{201d} again", t.name.chars().take(80).collect::<String>()));
        make_again(ctx, t, o, prog, &mut notes);
        if o.found.is_some() || o.would.is_some() {
            tick(prog);
        }
    }
    if cancelled(prog) {
        return outcome(tasks, outs, true, ctx, notes, searched);
    }
    // 5: picked again
    repick(ctx, &tasks, &mut outs, prog, &mut notes);
    let was_cancelled = cancelled(prog);
    prog.done.store(prog.total.load(Ordering::Relaxed), Ordering::Relaxed);
    outcome(tasks, outs, was_cancelled, ctx, notes, searched)
}

// ---- the command -----------------------------------------------------------------------------

fn restore(s: &mut Session, p: &Value) -> Result<Value> {
    let dry_run = scan::flag(RESTORE, p, "dryRun", false)?;
    let allow_lossy = scan::flag(RESTORE, p, "allowLossy", false)?;
    let allow_chrome = scan::flag(RESTORE, p, "allowChrome", false)?;
    let wait = scan::flag(RESTORE, p, "wait", false)?;
    let all = scan::flag(RESTORE, p, "all", false)?;
    let roots = path_list(p, "roots")?;
    let limits = Limits {
        depth: usize::try_from(bounded(p, "maxDepth", MAX_MAX_DEPTH, DEFAULT_MAX_DEPTH)?).unwrap_or(usize::MAX),
        files: usize::try_from(bounded(p, "maxFiles", MAX_MAX_FILES, DEFAULT_MAX_FILES)?).unwrap_or(usize::MAX),
        time: Duration::from_secs(bounded(p, "searchSeconds", MAX_SEARCH_SECONDS, DEFAULT_SEARCH_SECONDS)?),
    };
    let ids: Vec<ItemId> = match (p.get("items").filter(|v| !v.is_null()), all) {
        (Some(_), true) => return Err(bad(RESTORE, "pass `items` or `all: true`, not both")),
        (Some(_), false) => {
            let ids = scan::items_p(s, RESTORE, p)?;
            if ids.len() > MAX_ITEMS {
                return Err(bad(RESTORE, format!("at most {MAX_ITEMS} items at once")));
            }
            ids
        }
        (None, true) => crate::relink::scan(&s.project, &s.media, &*s.services)
            .into_iter()
            .filter(|m| m.status == "missing")
            .map(|m| ItemId(m.item))
            .take(MAX_ITEMS)
            .collect(),
        (None, false) => return Err(bad(RESTORE, "pass `items` (the missing items to restore) or `all: true` (every missing item)")),
    };
    let mut tasks = Vec::new();
    let mut skipped = Vec::new();
    for id in ids {
        match task_of(s, id) {
            Ok(t) => tasks.push(t),
            Err(why) => skipped.push(json!({"item": id.0, "name": s.project.item(id).map(|i| i.name.clone()), "status": if why == "not missing" { "notMissing" } else { "skipped" }, "why": why})),
        }
    }
    let out_dir = match p.get("dir") {
        None | Some(Value::Null) => PathBuf::from(crate::voiceover::generated_dir(s, &json!({}), FOLDER)?),
        Some(Value::String(d)) if !d.trim().is_empty() && d.chars().count() <= MAX_PATH_CHARS && !d.contains('\0') => PathBuf::from(d.trim()),
        Some(_) => return Err(bad(RESTORE, "`dir` must be a folder path")),
    };
    let mut search_roots = project_roots(s);
    // the folder the file was in, when it is still there
    for t in &tasks {
        if let Some(d) = Path::new(&t.old_path).parent()
            && d.is_absolute()
            && d.is_dir()
            && !search_roots.iter().any(|r| r == d)
        {
            search_roots.push(d.to_path_buf());
        }
    }
    let extra_roots = match roots {
        Some(r) => r,
        None => s.provenance.media_roots.clone().unwrap_or_else(|| default_roots(s)),
    };
    for r in extra_roots {
        if !search_roots.contains(&r) {
            search_roots.push(r);
        }
    }
    search_roots.truncate(MAX_ROOTS);
    let ctx = Ctx {
        services: s.services.clone(),
        cache_root: s.provenance.cache_root(),
        catalog: s.provenance.catalog.clone(),
        replayer: s.provenance.replayer.clone().unwrap_or_else(|| Arc::new(SessionReplayer { services: s.services.clone() })),
        backup: s.provenance.backup.clone(),
        repicker: s.provenance.repicker.clone(),
        roots: search_roots,
        out_dir,
        limits,
        dry_run,
        allow_lossy,
        allow_chrome,
    };
    let label = if dry_run { format!("Checking how to restore {} missing item(s)", tasks.len()) } else { format!("Restoring {} missing item(s)", tasks.len()) };
    let job = crate::narration::new_job(s, label);
    job.progress.total.store(u64::try_from(tasks.len()).unwrap_or(u64::MAX), Ordering::Relaxed);
    status(&job.progress, "Waiting to start".into());
    let (prog, res) = (job.progress.clone(), job.result.clone());
    let outcome: Arc<Mutex<Option<JobOutcome>>> = Arc::default();
    let kept = outcome.clone();
    let epoch = s.document_epoch;
    let id = crate::narration::spawn(s, job, wait, "filmcraft-provenance-restore", move || {
        let t0 = web_time::Instant::now();
        let o = run(tasks, &ctx, &prog);
        let line = if o.cancelled {
            "Cancelled: nothing was relinked".to_string()
        } else {
            let found = o.items.iter().filter(|(_, i)| i.found.is_some()).count();
            format!("Found {found} of {} missing item(s)", o.items.len())
        };
        *kept.lock().unwrap_or_else(PoisonError::into_inner) = Some(o);
        let r = if prog.cancel.load(Ordering::Relaxed) { Err("cancelled: nothing was relinked".to_string()) } else { Ok(line) };
        crate::narration::finish(&prog, &res, r, t0);
    })?;
    s.provenance.restores.push(PendingRestore { job: id, epoch, outcome });
    s.provenance.skipped.insert(id, skipped);
    let mut answer = json!({"job": id});
    if wait {
        poll(s);
        answer["restore"] = outcome_json(s, id).unwrap_or(Value::Null);
    }
    Ok(answer)
}

// ---- applying a finished restore -------------------------------------------------------------

/// Link Media's checks for a file found by `method`: the identity for the exact steps (when one
/// was recorded), the length always; a re-encode or a close copy may differ in extension and
/// streams.
fn match_options(method: Method, exact: bool) -> crate::relink::MatchOptions {
    let strict = method.meant_exact() && exact;
    crate::relink::MatchOptions {
        file_name: false,
        extension: strict,
        clip_id: strict,
        duration: true,
        media_start: false,
        metadata: strict,
        align_timecode: false,
        relink_others: false,
    }
}

/// The report row of one item.
fn row_of(t: &Task, o: &ItemOutcome, status: &str, extra: Value) -> Value {
    let mut r = json!({
        "item": t.item.0, "name": t.name, "path": t.old_path, "status": status,
        "method": o.found.as_ref().map(|f| f.method.as_str()).or(o.would.map(Method::as_str)),
        "exact": o.found.as_ref().map(|f| f.exact),
        "verified": o.found.as_ref().map(|f| !f.unverified),
        "newPath": o.found.as_ref().map(|f| f.path.clone()),
        "tried": o.tried, "differs": o.differs,
    });
    if let (Value::Object(m), Value::Object(e)) = (&mut r, extra) {
        m.extend(e);
    }
    r
}

/// What is still missing for an item nothing brought back.
fn still(t: &Task, o: &ItemOutcome) -> String {
    let mut hints = Vec::new();
    if !o.differs.is_empty() {
        hints.push("a copy was found or made, but it is not the same file");
    }
    if t.recipe.as_ref().is_some_and(|r| !r.deterministic) {
        hints.push("its recipe makes a close copy: pass allowLossy");
    }
    if t.repick.is_some() {
        hints.push("its Google Photos source can be picked again: pass allowChrome with the user at the desk");
    }
    if t.recipe.is_none() && t.google_id.is_none() && t.asset_id.is_none() && !t.has_backup {
        hints.push("nothing records where it came from");
    }
    if hints.is_empty() {
        hints.push("no local copy, recipe or source was found");
    }
    hints.join("; ")
}

/// Apply restore `pending`: relink what was found (one undo step "Restore Media") and record how;
/// the report.
fn apply(s: &mut Session, pending: PendingRestore, o: JobOutcome) -> Value {
    let mut rows: Vec<Value> = s.provenance.skipped.remove(&pending.job).unwrap_or_default();
    let mut notes: BTreeMap<&str, String> = o.notes.clone();
    let replaced = pending.epoch != s.document_epoch;
    if replaced {
        notes.insert("project", "the project was replaced while the job ran: nothing was relinked".into());
    }
    let apply_now = !o.cancelled && !o.dry_run && !replaced;
    let mut plans = Vec::new();
    let mut records: Vec<(ItemId, pv::Restored)> = Vec::new();
    let mut pending_rows: Vec<(usize, ItemId)> = Vec::new();
    for (t, io) in &o.items {
        let Some(f) = io.found.as_ref() else {
            let status = if io.would.is_some() { "wouldRestore" } else { "missing" };
            rows.push(row_of(t, io, status, json!({"still": if io.would.is_some() { Value::Null } else { json!(still(t, io)) }})));
            continue;
        };
        if !apply_now {
            let status = if o.dry_run { "wouldRestore" } else { "notApplied" };
            rows.push(row_of(t, io, status, json!({})));
            continue;
        }
        // the item may have changed while the job ran: checked again, as Link Media checks
        let still_missing = s.project.item(t.item).and_then(|i| i.as_media()).is_some_and(|m| scan::is_missing(s, m) && !m.offline);
        if !still_missing {
            rows.push(row_of(t, io, "notApplied", json!({"why": "the item changed or was relinked while the job ran"})));
            continue;
        }
        let opts = match_options(f.method, f.exact);
        match crate::relink::check_candidate(s, t.item, &f.path, &opts) {
            Ok(c) if c.ok => {
                if crate::relink::needs_script_review(s, t.item, c.identity) {
                    rows.push(row_of(t, io, "needsReview", json!({"why": crate::relink::SCRIPT_MARKS_RELINK_REVIEW})));
                    continue;
                }
                pending_rows.push((rows.len(), t.item));
                rows.push(row_of(t, io, "restored", json!({})));
                records.push((
                    t.item,
                    pv::Restored { method: f.method.as_str().to_string(), exact: f.exact, at: crate::provenance::now(), path: Some(f.path.clone()) },
                ));
                plans.push(crate::relink::Plan { item: t.item, cand: c });
            }
            Ok(c) => rows.push(row_of(t, io, "differs", json!({"why": c.problems, "still": "the file found does not pass Link Media's checks"}))),
            Err(e) => rows.push(row_of(t, io, "failed", json!({"why": e.to_string()}))),
        }
    }
    if !plans.is_empty() {
        let r = s.edit_group("Restore Media", |s| {
            crate::relink::apply(s, plans, false, None, "Restore Media")?;
            for (item, restored) in records {
                crate::provenance::record(s, item, Provenance { restored: Some(restored), ..Default::default() });
            }
            Ok(())
        });
        if let Err(e) = r {
            for (k, _) in &pending_rows {
                if let Some(row) = rows.get_mut(*k) {
                    row["status"] = json!("failed");
                    row["why"] = json!(e.to_string());
                }
            }
        }
        crate::relink::refresh(s);
    }
    let count = |st: &str| rows.iter().filter(|r| r["status"] == st).count();
    let restored: Vec<&Value> = rows.iter().filter(|r| r["status"] == "restored").collect();
    let exact = restored.iter().filter(|r| r["exact"] == true).count();
    let summary = json!({
        "restored": restored.len(), "exact": exact, "inexact": restored.len().saturating_sub(exact),
        "wouldRestore": count("wouldRestore"), "differs": count("differs") + rows.iter().filter(|r| r["status"] == "missing" && r["differs"].as_array().is_some_and(|d| !d.is_empty())).count(),
        "missing": count("missing"), "needsReview": count("needsReview"), "notMissing": count("notMissing"),
    });
    json!({"dryRun": o.dry_run, "cancelled": o.cancelled, "items": rows, "summary": summary, "notes": notes, "search": o.searched})
}

/// Apply every finished restore job (call regularly; `jobs.list` does).
pub fn poll(s: &mut Session) {
    let mut k = 0;
    while k < s.provenance.restores.len() {
        let ready = s.provenance.restores.get(k).is_some_and(|r| r.outcome.lock().unwrap_or_else(PoisonError::into_inner).is_some());
        if !ready {
            k += 1;
            continue;
        }
        let pending = s.provenance.restores.remove(k);
        let Some(o) = pending.outcome.lock().unwrap_or_else(PoisonError::into_inner).take() else { continue };
        let job = pending.job;
        let report = apply(s, pending, o);
        if let Some(r) = report["summary"]["restored"].as_u64().filter(|n| *n > 0) {
            s.toast(format!("Restored {r} missing item(s)"));
        }
        s.provenance.finished.insert(job, report);
        while s.provenance.finished.len() > MAX_FINISHED {
            let Some(oldest) = s.provenance.finished.keys().next().copied() else { break };
            s.provenance.finished.remove(&oldest);
        }
    }
}

/// The report of restore job `job` once applied (`restore` in `jobs.list`).
pub fn outcome_json(s: &Session, job: u64) -> Option<Value> {
    s.provenance.finished.get(&job).cloned()
}

#[cfg(test)]
#[path = "provenance_restore_tests.rs"]
mod tests;
