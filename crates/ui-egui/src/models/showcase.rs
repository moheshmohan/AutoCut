//! The Showcase panel's model: the AutoCut showcase under review ("every robot I've filmed, in
//! order") as a draft, the `autocut.*` commands its buttons run, and the showcase job it follows.
//!
//! "Analyze…" finds every clip that shows a subject (filmed since a date, or as a request in
//! words; of the whole project, or only the clips of a Google Photos album) and writes a plan.
//! The plan loads into the draft: its entries (label, description, the line the narrator says,
//! left out or merged with the previous one, their shots), title, voice, mood, intro and outro,
//! the look and the branded outro. "Write script" has the script model write the words again for
//! the entries as reviewed; "Build" and "Build and export" make the sequence (and the export,
//! optionally uploaded to Google Photos); "Make shorts" cuts the active sequence into shorts.
//!
//! Every action is an `autocut.*` engine command running as a background job, so the panel, the
//! CLI, the control channel and MCP agents share one path; a job started elsewhere brings the
//! panel forward ([`Polled::show_panel`]) and its plan loads here.
//!
//! The draft is UI state (`UiState::showcase`): `ui.set {showcase: {...}}` patches it
//! ([`patch_draft`]), with `entries` a list (replaced) or `{"<index>": {...}}` (those entries
//! patched).

use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use filmcraft_engine::Session;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Entries a draft holds at most (as an engine plan).
pub const MAX_ENTRIES: usize = filmcraft_engine::autocut::MAX_ENTRIES;
/// Longest label, description and spoken line the fields take.
pub const MAX_LABEL: usize = 120;
pub const MAX_TEXT: usize = 600;
/// Longest outro text a field takes (the outro checks its own limits when it is built).
pub const MAX_OUTRO_TEXT: usize = 90;
/// Shots of an entry the panel lists at most.
const MAX_SHOTS: usize = 64;
/// The shapes "Make shorts" offers.
pub const SHORT_ASPECTS: [&str; 4] = ["9:16", "1:1", "4:5", "16:9"];
/// Music moods (`audio.generate`): (id, English name; translated where drawn).
pub const MOODS: [(&str, &str); 9] = [
    ("epic", "Epic"),
    ("tense", "Tense"),
    ("uplifting", "Uplifting"),
    ("calm", "Calm"),
    ("happy", "Happy"),
    ("dark", "Dark"),
    ("dreamy", "Dreamy"),
    ("energetic", "Energetic"),
    ("sad", "Sad"),
];
/// The themes and loudness targets the panel offers (names translated where drawn).
pub const STYLES: [(&str, &str); 3] = [("", "As planned"), ("tech", "Tech"), ("classic", "Classic")];
pub const LOUDNESS: [(&str, &str); 4] = [("", "Off"), ("social", "Social (−14 LUFS)"), ("voice", "Voice (−16)"), ("broadcast", "Broadcast (−23)")];

/// One entry under review.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DraftEntry {
    /// Shown in the video.
    pub include: bool,
    /// The same robot as the included entry before it: its shots join that one.
    pub merge_previous: bool,
    pub label: String,
    pub description: String,
    /// What the narrator says over it.
    pub line: String,
    /// Its shots are listed.
    pub open: bool,
    /// The plan's entry as the engine gave it (`number`, `kind`, `unix`, `shots`…); `label` and
    /// `description` above replace its own when it is sent back.
    pub entry: Value,
}

/// How an entry is headed in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heading {
    /// Left out of the video.
    LeftOut,
    /// Merged with the numbered entry before it.
    With(usize),
    /// A numbered entry of its own.
    Number(usize),
}

/// A shot of an entry: its media item, name and best moment (seconds); a photo is held with a
/// slow pan and zoom, `Some(its move)` when the plan gives one.
#[derive(Clone, Debug, PartialEq)]
pub struct Shot {
    pub item: u64,
    pub name: String,
    pub best: f64,
    pub photo: Option<Option<String>>,
}

impl DraftEntry {
    /// Whether this entry is a numbered entry of its own, `before` numbered entries before it
    /// (its narration line shows).
    pub fn numbered(&self, before: usize) -> bool {
        self.include && !(self.merge_previous && before > 0)
    }

    /// Its heading, `number` being the numbered entries up to and including it.
    pub fn heading(&self, number: usize) -> Heading {
        match (self.include, self.merge_previous && number > 0 && self.include) {
            (false, _) => Heading::LeftOut,
            (true, true) => Heading::With(number),
            (true, false) => Heading::Number(number),
        }
    }

    /// When it was filmed, `YYYY-MM-DD` (empty when the plan does not say).
    pub fn date(&self) -> String {
        self.entry["unix"].as_i64().map(date).unwrap_or_default()
    }

    /// Its shots (one without a media item or a finite best moment is no shot).
    pub fn shots(&self) -> Vec<Shot> {
        shots(&self.entry)
    }

    /// Its first shot: the thumbnail and what a click on it plays.
    pub fn first_shot(&self) -> Option<Shot> {
        shots(&self.entry).into_iter().next()
    }
}

/// The look of the show and its branded outro, as the panel edits them (the plan's `style`,
/// `timeline`, `loudness`, `embedCaptions` and `outro`; `filmcraft_autocut::look`). Empty text
/// leaves a field out; a plan's own `style` object or LUFS number is kept as it came.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LookDraft {
    /// The section is open.
    pub open: bool,
    /// `tech`, `classic`, or empty: as the plan says.
    pub style: String,
    pub timeline: bool,
    /// `social`, `voice`, `broadcast`, or empty: not normalised.
    pub loudness: String,
    pub embed_captions: bool,
    pub outro: OutroDraft,
}

/// The branded outro's fields (`filmcraft_autocut::outro`): every word on it comes from here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OutroDraft {
    /// A branded outro instead of the count card.
    pub on: bool,
    /// The logo image (a PNG with transparency).
    pub logo: String,
    pub channel: String,
    pub handle: String,
    pub tagline: String,
    /// The subscribe button's words, and once clicked.
    pub cta: String,
    pub cta_done: String,
    /// A line typed out terminal-style.
    pub terminal: String,
    pub seconds: f64,
    /// Footage under it: `item[:from[:to]]`, comma-separated.
    pub background: String,
}

impl Default for OutroDraft {
    fn default() -> Self {
        Self {
            on: false,
            logo: String::new(),
            channel: String::new(),
            handle: String::new(),
            tagline: String::new(),
            cta: String::new(),
            cta_done: String::new(),
            terminal: String::new(),
            seconds: 12.0,
            background: String::new(),
        }
    }
}

impl OutroDraft {
    /// From a plan's `outro` object.
    fn load(v: &Value) -> Self {
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        let background = v["background"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .take(16)
            .filter_map(|f| {
                let item = f["item"].as_u64()?;
                Some(match (f["from"].as_f64(), f["to"].as_f64()) {
                    (Some(a), Some(b)) => format!("{item}:{a}:{b}"),
                    (Some(a), None) => format!("{item}:{a}"),
                    (None, Some(b)) => format!("{item}::{b}"),
                    (None, None) => item.to_string(),
                })
            })
            .collect::<Vec<_>>()
            .join(", ");
        Self {
            on: true,
            logo: text("logo"),
            channel: text("channel"),
            handle: text("handle"),
            tagline: text("tagline"),
            cta: text("cta"),
            cta_done: text("ctaDone"),
            terminal: text("terminal"),
            seconds: v["seconds"].as_f64().filter(|s| s.is_finite()).unwrap_or(12.0),
            background,
        }
    }

    /// As a plan's `outro`: the fields given; `background` from `item[:from[:to]]` pieces (a piece
    /// that is not one is left out).
    fn plan(&self) -> Value {
        let mut o = serde_json::Map::new();
        for (k, v) in [
            ("logo", &self.logo),
            ("channel", &self.channel),
            ("handle", &self.handle),
            ("tagline", &self.tagline),
            ("cta", &self.cta),
            ("ctaDone", &self.cta_done),
            ("terminal", &self.terminal),
        ] {
            if !v.trim().is_empty() {
                o.insert(k.into(), json!(v.trim()));
            }
        }
        if self.seconds.is_finite() {
            o.insert("seconds".into(), json!(self.seconds));
        }
        let mut list = Vec::new();
        for piece in self.background.split(',').map(str::trim).filter(|p| !p.is_empty()).take(16) {
            let mut parts = piece.split(':').map(str::trim);
            let Some(item) = parts.next().and_then(|i| i.parse::<u64>().ok()) else { continue };
            let mut f = json!({"item": item});
            for k in ["from", "to"] {
                if let Some(x) = parts.next().filter(|x| !x.is_empty()).and_then(|x| x.parse::<f64>().ok()).filter(|x| x.is_finite()) {
                    f[k] = json!(x);
                }
            }
            list.push(f);
        }
        if !list.is_empty() {
            o.insert("background".into(), Value::Array(list));
        }
        Value::Object(o)
    }
}

/// The showcase under review (UI state, serde so agents can read and set it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ShowcaseDraft {
    /// The "Analyze…" form is open.
    pub analyze_open: bool,
    /// What to look for ("robot").
    pub subject: String,
    /// Only clips filmed since: "2020", "2020-06" or "2020-06-15"; empty: every clip.
    pub since: String,
    /// Or the request in words ("make a video of every robot since 2020"), used without `subject`.
    pub prompt: String,
    /// Take the clips from this Google Photos album (its exact title): picked whole, imported,
    /// and only those analysed; empty: the project's clips.
    pub album: String,
    pub title: String,
    /// Narration voice id (`clone:<name>` for a cloned voice); empty: no narration.
    pub voice: String,
    /// Music mood: epic, tense, uplifting, calm, happy, dark, dreamy, energetic or sad.
    pub mood: String,
    pub intro: String,
    pub outro: String,
    pub entries: Vec<DraftEntry>,
    /// The look and the branded outro.
    pub look: LookDraft,
    /// Where "Build and export" writes the video; empty: the AutoCut folder, named after the title.
    pub export_path: String,
    /// Upload the export to Google Photos.
    pub upload: bool,
    /// The rest of the plan (subtitle, size…), sent back as it came.
    pub extra: serde_json::Map<String, Value>,
    /// The kept plan's and report's revisions the draft follows (`autocut.showcaseInspect`).
    pub plan_revision: u64,
    pub report_revision: u64,
    /// The latest showcase job the panel has shown, and the one whose end it has reported.
    pub seen_job: Option<u64>,
    pub reported_job: Option<u64>,
    /// The "Shorts" form is open.
    pub shorts_open: bool,
    /// How many shorts "Make shorts" cuts from the active sequence (1..20).
    pub shorts_count: u32,
    /// Their shape: "9:16", "1:1", "4:5" or "16:9".
    pub shorts_aspect: String,
    /// A folder to export them into (captions burned in); empty: not exported.
    pub shorts_export: String,
}

impl Default for ShowcaseDraft {
    fn default() -> Self {
        Self {
            analyze_open: true,
            subject: "robot".into(),
            since: String::new(),
            prompt: String::new(),
            album: String::new(),
            title: String::new(),
            voice: String::new(),
            mood: "epic".into(),
            intro: String::new(),
            outro: String::new(),
            entries: Vec::new(),
            look: LookDraft::default(),
            export_path: String::new(),
            upload: false,
            extra: serde_json::Map::new(),
            plan_revision: 0,
            report_revision: 0,
            seen_job: None,
            reported_job: None,
            shorts_open: false,
            shorts_count: 3,
            shorts_aspect: "9:16".into(),
            shorts_export: String::new(),
        }
    }
}

/// Keys of a plan the draft edits itself; the others go to `extra`.
const PLAN_KEYS: [&str; 6] = ["title", "voice", "mood", "entries", "script", "subject"];

impl ShowcaseDraft {
    /// Load a plan (as `autocut.showcasePlan` writes it).
    pub fn load(&mut self, plan: &Value) {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        self.title = text(&plan["title"]);
        self.voice = text(&plan["voice"]);
        self.mood = plan["mood"].as_str().unwrap_or("epic").to_string();
        if let Some(s) = plan["subject"].as_str().filter(|s| !s.trim().is_empty()) {
            self.subject = s.to_string();
        }
        self.intro = text(&plan["script"]["intro"]);
        self.outro = text(&plan["script"]["outro"]);
        let lines = plan["script"]["lines"].as_array().cloned().unwrap_or_default();
        self.entries = plan["entries"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .take(MAX_ENTRIES)
            .enumerate()
            .map(|(i, e)| DraftEntry {
                include: e["include"].as_bool().unwrap_or(true),
                merge_previous: e["mergePrevious"].as_bool().unwrap_or(false),
                label: text(&e["label"]),
                description: text(&e["description"]),
                line: lines.get(i).map(text).unwrap_or_default(),
                open: false,
                entry: e.clone(),
            })
            .collect();
        self.extra = plan
            .as_object()
            .map(|o| o.iter().filter(|(k, _)| !PLAN_KEYS.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        // the look the panel edits comes out of `extra` (what it cannot show stays there)
        let open = self.look.open;
        self.look = LookDraft { open, ..LookDraft::default() };
        let mut take = |k: &str, ok: fn(&Value) -> bool| match self.extra.get(k) {
            Some(v) if ok(v) => self.extra.remove(k),
            _ => None,
        };
        if let Some(s) = take("style", |v| v.as_str().is_some_and(|s| STYLES.iter().any(|(id, _)| *id == s))) {
            self.look.style = s.as_str().unwrap_or_default().to_string();
        }
        if let Some(b) = take("timeline", Value::is_boolean) {
            self.look.timeline = b.as_bool().unwrap_or(false);
        }
        if let Some(l) = take("loudness", |v| v.as_str().is_some_and(|s| LOUDNESS.iter().any(|(id, _)| *id == s))) {
            self.look.loudness = l.as_str().unwrap_or_default().to_string();
        }
        if let Some(b) = take("embedCaptions", Value::is_boolean) {
            self.look.embed_captions = b.as_bool().unwrap_or(false);
        }
        if let Some(o) = take("outro", Value::is_object) {
            self.look.outro = OutroDraft::load(&o);
        }
    }

    /// The plan as reviewed, for `autocut.showcaseBuild {plan}`.
    pub fn plan(&self) -> Value {
        let mut p = Value::Object(self.extra.clone());
        if !self.subject.trim().is_empty() {
            p["subject"] = json!(self.subject.trim());
        }
        p["title"] = json!(self.title.trim());
        if !self.voice.trim().is_empty() {
            p["voice"] = json!(self.voice.trim());
        }
        p["mood"] = json!(self.mood);
        p["entries"] = Value::Array(self.reviewed_entries());
        p["script"] = json!({"intro": self.intro, "outro": self.outro, "lines": self.entries.iter().map(|e| e.line.clone()).collect::<Vec<_>>()});
        let l = &self.look;
        if !l.style.is_empty() {
            p["style"] = json!(l.style);
        }
        if l.timeline {
            p["timeline"] = json!(true);
        }
        if !l.loudness.is_empty() {
            p["loudness"] = json!(l.loudness);
        }
        if l.embed_captions {
            p["embedCaptions"] = json!(true);
        }
        if l.outro.on {
            p["outro"] = l.outro.plan();
        }
        p
    }

    /// The entries with the review's edits and choices (an entry that is not an object, from a
    /// hand-made state, is sent as it is and refused by the engine).
    fn reviewed_entries(&self) -> Vec<Value> {
        self.entries
            .iter()
            .map(|e| {
                let mut v = e.entry.clone();
                if let Some(o) = v.as_object_mut() {
                    o.insert("label".into(), json!(e.label));
                    o.insert("description".into(), json!(e.description));
                    o.insert("include".into(), json!(e.include));
                    o.insert("mergePrevious".into(), json!(e.merge_previous));
                }
                v
            })
            .collect()
    }

    /// Where "Build and export" writes: the path given, else the AutoCut folder under the title.
    pub fn export_to(&self) -> String {
        let p = self.export_path.trim();
        if p.is_empty() { default_export_path(&self.title) } else { p.to_string() }
    }

    /// How many entries there are, and how many of them the video shows (included, not merged).
    pub fn counts(&self) -> (usize, usize) {
        (self.entries.len(), self.entries.iter().filter(|e| e.include && !e.merge_previous).count())
    }

    /// Analyze can start: AutoCut can run, and there is a subject or a request.
    pub fn can_analyze(&self, available: bool) -> bool {
        available && (!self.subject.trim().is_empty() || !self.prompt.trim().is_empty())
    }

    /// Write script can start: AutoCut can run, no showcase job is running, and there are
    /// entries or an analysis to group.
    pub fn can_write_script(&self, available: bool, busy: bool, has_report: bool) -> bool {
        available && !busy && (!self.entries.is_empty() || has_report)
    }

    /// Build (and Build and export) can start: AutoCut can run, no showcase job is running, and
    /// an entry is in the video.
    pub fn can_build(&self, available: bool, busy: bool) -> bool {
        available && !busy && self.entries.iter().any(|e| e.include)
    }

    /// The channel's logo was chosen: it goes on the outro, which is turned on.
    pub fn set_logo(&mut self, path: String) {
        self.look.outro.logo = path;
        self.look.outro.on = true;
    }

    /// `autocut.shorts` parameters from the Shorts form (the active sequence's shorts).
    pub fn shorts_params(&self) -> Value {
        let aspect = if SHORT_ASPECTS.contains(&self.shorts_aspect.as_str()) { self.shorts_aspect.as_str() } else { "9:16" };
        let mut p = json!({"count": self.shorts_count.clamp(1, 20), "aspect": aspect, "captions": true});
        if !self.shorts_export.trim().is_empty() {
            p["export"] = json!(self.shorts_export.trim());
        }
        p
    }

    /// `autocut.makeShowcase` parameters from the Analyze form.
    pub fn make_params(&self) -> Value {
        let mut p = json!({"voice": self.voice.trim(), "mood": self.mood});
        if !self.subject.trim().is_empty() {
            p["subject"] = json!(self.subject.trim());
        } else if !self.prompt.trim().is_empty() {
            p["prompt"] = json!(self.prompt.trim());
        }
        if !self.since.trim().is_empty() {
            p["since"] = json!(self.since.trim());
        }
        if !self.album.trim().is_empty() {
            p["album"] = json!(self.album.trim());
        }
        if !self.title.trim().is_empty() {
            p["title"] = json!(self.title.trim());
        }
        p
    }

    /// `autocut.showcasePlan` parameters: the words written again for the entries as reviewed
    /// (or the analysis grouped afresh when there are none).
    pub fn write_script_params(&self) -> Value {
        let mut p = json!({"title": self.title.trim(), "voice": self.voice.trim(), "mood": self.mood});
        if !self.subject.trim().is_empty() {
            p["subject"] = json!(self.subject.trim());
        }
        if !self.entries.is_empty() {
            p["entries"] = Value::Array(self.reviewed_entries());
        }
        p
    }

    /// `autocut.showcaseBuild` parameters: the plan as reviewed, and with `export` where it goes
    /// and whether it is uploaded.
    pub fn build_params(&self, export: bool) -> Value {
        let mut p = json!({"plan": self.plan()});
        if export {
            p["export"] = json!(self.export_to());
            p["upload"] = json!(self.upload);
        }
        p
    }

    /// The engine commands an action runs, in order (none: the view's own, such as choosing the
    /// logo).
    pub fn commands(&self, a: &Action) -> Vec<(&'static str, Value)> {
        match a {
            Action::Analyze => vec![("autocut.makeShowcase", self.make_params())],
            Action::Shorts => vec![("autocut.shorts", self.shorts_params())],
            Action::WriteScript => vec![("autocut.showcasePlan", self.write_script_params())],
            Action::Build { export } => vec![("autocut.showcaseBuild", self.build_params(*export))],
            Action::Cancel(job) => vec![("jobs.cancel", json!({"job": job}))],
            // the clip in the Source monitor, a second before the shot's best moment
            Action::Play { item, seconds } => {
                vec![("source.open", json!({"item": item})), ("source.setPlayhead", json!({"seconds": (seconds - 1.0).max(0.0)}))]
            }
            Action::PickLogo => Vec::new(),
        }
    }
}

/// What the user asked of the panel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Analyze,
    Shorts,
    WriteScript,
    Build {
        export: bool,
    },
    Cancel(u64),
    /// Play a shot of `item` from `seconds` (its best moment) in the Source monitor.
    Play {
        item: u64,
        seconds: f64,
    },
    PickLogo,
}

/// What the view does once an action's commands ran.
#[derive(Clone, Debug, PartialEq)]
pub enum Then {
    /// Say this on the status line.
    Status(String),
    /// Ask for the channel's logo (a file dialog), then [`ShowcaseDraft::set_logo`].
    PickLogo,
    /// The shot is in the Source monitor at its moment: play it.
    PlaySource,
}

/// Run an action's commands ([`ShowcaseDraft::commands`]); the first that fails stops it and its
/// error is the result.
pub fn run(session: &mut Session, d: &ShowcaseDraft, a: Action) -> Result<Then, String> {
    for (command, params) in d.commands(&a) {
        session.execute(command, params).map_err(|e| e.to_string())?;
    }
    Ok(match a {
        Action::Analyze => Then::Status(tl!("Finding the clips…").into()),
        Action::Shorts => Then::Status(tl!("Finding the best passages for shorts…").into()),
        Action::WriteScript => Then::Status(tl!("Writing the script…").into()),
        Action::Build { .. } => Then::Status(tl!("Building the showcase…").into()),
        Action::Cancel(_) => Then::Status(tl!("Cancelling…").into()),
        Action::Play { .. } => Then::PlaySource,
        Action::PickLogo => Then::PickLogo,
    })
}

/// Apply `ui.set {showcase: patch}` to `current`: fields merged into the draft; `entries` either
/// a list (replacing them) or `{"<index>": {fields}}` (patching those entries).
pub fn patch_draft(current: &ShowcaseDraft, patch: &Value) -> Result<ShowcaseDraft, String> {
    let mut patch = patch.clone();
    let entry_patches = match patch.get("entries") {
        Some(Value::Object(m)) => {
            let m = m.clone();
            if let Some(o) = patch.as_object_mut() {
                o.remove("entries");
            }
            Some(m)
        }
        _ => None,
    };
    let mut cur = serde_json::to_value(current).map_err(|e| e.to_string())?;
    super::merge(&mut cur, &patch);
    if let Some(m) = entry_patches {
        let entries = cur["entries"].as_array_mut().ok_or("the draft has no entries")?;
        let n = entries.len();
        for (k, v) in m {
            let i: usize = k.parse().map_err(|_| format!("`entries` keys are entry indices, not `{k}`"))?;
            let e = entries.get_mut(i).ok_or_else(|| format!("no entry {i} (there are {n})"))?;
            super::merge(e, &v);
        }
    }
    let mut d: ShowcaseDraft = serde_json::from_value(cur).map_err(|e| format!("bad `showcase`: {e}"))?;
    d.entries.truncate(MAX_ENTRIES);
    Ok(d)
}

/// The latest showcase job: its id, whether it runs, how far it is, what it says and how it
/// failed.
#[derive(Clone, Debug, PartialEq)]
pub struct JobView {
    pub id: u64,
    pub running: bool,
    pub fraction: f32,
    pub status: String,
    pub error: Option<String>,
}

/// The latest showcase job, if the session still has it.
pub fn job_view(session: &Session) -> Option<JobView> {
    let (id, _) = session.autocut.state.lock().unwrap_or_else(PoisonError::into_inner).job?;
    let j = session.jobs.iter().find(|j| j.id == id)?;
    let finished = j.progress.finished.load(Ordering::Relaxed);
    let status = j.progress.status.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let error = j.progress.error.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let total = j.progress.total.load(Ordering::Relaxed);
    let fraction = if total > 0 { (j.progress.done.load(Ordering::Relaxed) as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };
    Some(JobView { id, running: !finished, fraction, status, error })
}

/// Whether AutoCut can run here (its host and models), else why not.
pub fn available(session: &Session) -> Result<(), String> {
    filmcraft_engine::autocut::can_run(session)
}

/// Whether the session keeps an analysis report (Write script can group it).
pub fn has_report(session: &Session) -> bool {
    session.autocut.state.lock().unwrap_or_else(PoisonError::into_inner).report.is_some()
}

/// What a [`poll`] asks of the view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Polled {
    /// A new showcase job: bring the panel forward.
    pub show_panel: bool,
    /// The job is running: draw again soon.
    pub running: bool,
    /// The job ended: the status line, once.
    pub status: Option<String>,
}

/// Every frame, also when the panel is hidden: load a new plan into the draft (or clear it for a
/// new analysis), notice a new showcase job and report how it ended.
pub fn poll(session: &Session, d: &mut ShowcaseDraft) -> Polled {
    let mut out = Polled::default();
    let (plan_rev, report_rev, job, plan) = {
        let st = session.autocut.state.lock().unwrap_or_else(PoisonError::into_inner);
        let plan = (st.plan_revision != d.plan_revision).then(|| st.plan.clone());
        (st.plan_revision, st.report_revision, st.job, plan)
    };
    if report_rev != d.report_revision {
        d.report_revision = report_rev;
        // a new analysis without a new plan: its clips are grouped afresh by Write script
        if plan.is_none() {
            d.entries.clear();
        }
    }
    if let Some(plan) = plan {
        d.plan_revision = plan_rev;
        match plan {
            Some(p) => d.load(&p),
            None => d.entries.clear(),
        }
    }
    let Some((id, _)) = job else { return out };
    if d.seen_job != Some(id) {
        d.seen_job = Some(id);
        d.analyze_open = false;
        out.show_panel = true;
    }
    let Some(v) = job_view(session) else { return out };
    if v.running {
        out.running = true;
    } else if d.reported_job != Some(id) {
        d.reported_job = Some(id);
        out.status = Some(match v.error {
            Some(e) => tlf!("Showcase: {what}", what = e),
            None => tlf!("Showcase: {what}", what = v.status),
        });
    }
    out
}

/// "Make a Showcase…" from the menu: refused when the command is not available here; otherwise
/// the Analyze form opens (the view shows the panel).
pub fn open(session: &Session, d: &mut ShowcaseDraft) -> Result<(), String> {
    filmcraft_engine::find_command("autocut.makeShowcase").map_or(Ok(()), |c| (c.enabled)(session))?;
    d.analyze_open = true;
    Ok(())
}

/// Voices for the narration menu: `(id, name)` — no narration, the cloned voices, then the
/// natural and built-in ones.
pub fn voices() -> Vec<(String, String)> {
    let mut out = vec![(String::new(), tl!("No narration").to_string())];
    let cloned = filmcraft_engine::voice_clone::cloned_json();
    for v in cloned.as_array().map(Vec::as_slice).unwrap_or_default() {
        if let (Some(id), Some(name)) = (v["id"].as_str(), v["name"].as_str()) {
            out.push((id.to_string(), tlf!("{name} (cloned)", name)));
        }
    }
    let models = filmcraft_engine::transcript::models_dir();
    for v in filmcraft_tts::voices_in(models.as_deref()).into_iter().filter(|v| v.installed) {
        out.push((v.id.to_string(), format!("{} ({})", v.name, v.language)));
    }
    out
}

/// The export path "Build and export" offers: the AutoCut folder, named after the title.
pub fn default_export_path(title: &str) -> String {
    let folder = if cfg!(target_os = "macos") { "~/Movies/AutoCut" } else { "~/Videos/AutoCut" };
    let safe: String =
        title.chars().map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).take(80).collect();
    let name = safe.trim().trim_matches('.').trim();
    format!("{folder}/{}.mp4", if name.is_empty() { "Showcase" } else { name })
}

/// `YYYY-MM-DD` of Unix seconds (UTC), through chrono (the engine's RFC 3339 `when`); empty
/// outside the years chrono knows.
pub fn date(unix: i64) -> String {
    let when = filmcraft_engine::taste_history::when(unix);
    when.split_once('T').map(|(day, _)| day.to_string()).unwrap_or_default()
}

/// The shots of a plan's entry (at most [`MAX_SHOTS`]): one without a media item or a finite
/// best moment is no shot.
fn shots(e: &Value) -> Vec<Shot> {
    e["shots"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .take(MAX_SHOTS)
        .filter_map(|s| {
            Some(Shot {
                item: s["item"].as_u64()?,
                name: s["name"].as_str().unwrap_or("clip").to_string(),
                best: s["best"].as_f64().filter(|b| b.is_finite())?.max(0.0),
                photo: (s["photo"] == Value::Bool(true)).then(|| s["move"].as_str().map(str::to_string)),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn plan() -> Value {
        json!({
            "subject": "robot", "title": "Robots", "voice": "clone:me", "mood": "calm", "subtitle": "2020 – 2026", "width": 320,
            "entries": [
                {"number": 1, "label": "red robot", "kind": "toy", "description": "a red robot", "unix": 1_665_741_668, "shots": [{"item": 5, "name": "a.mp4", "clip_seconds": 10.0, "best": 4.0}]},
                {"number": 2, "label": "Spot", "kind": "quadruped", "description": "a robot dog", "unix": null, "shots": [], "include": false, "mergePrevious": true},
            ],
            "script": {"intro": "Hi.", "lines": ["One.", ""], "outro": "Bye."},
        })
    }

    #[test]
    fn a_plan_loads_and_goes_back_with_the_review() {
        let mut d = ShowcaseDraft::default();
        d.load(&plan());
        assert_eq!((d.title.as_str(), d.voice.as_str(), d.mood.as_str(), d.intro.as_str()), ("Robots", "clone:me", "calm", "Hi."));
        assert_eq!(d.entries.len(), 2);
        assert!(d.entries[0].include && !d.entries[1].include && d.entries[1].merge_previous);
        assert_eq!((d.entries[0].line.as_str(), d.entries[1].line.as_str()), ("One.", ""));
        assert_eq!(d.extra.keys().collect::<Vec<_>>(), ["subtitle", "width"]);
        d.entries[0].label = "Ruby".into();
        d.entries[1].include = true;
        d.voice = String::new();
        let p = d.plan();
        assert_eq!(p["entries"][0]["label"], "Ruby");
        assert_eq!(p["entries"][0]["shots"][0]["item"], 5, "the engine's entry goes back whole");
        assert_eq!((p["entries"][1]["include"].clone(), p["entries"][1]["mergePrevious"].clone()), (json!(true), json!(true)));
        assert_eq!((p["subtitle"].as_str(), p["width"].as_u64()), (Some("2020 – 2026"), Some(320)));
        assert!(p.get("voice").is_none(), "no narration");
        assert_eq!(p["script"]["lines"], json!(["One.", ""]));
        // what loads back is what went out
        let mut again = ShowcaseDraft::default();
        again.load(&p);
        let review = |d: &ShowcaseDraft| {
            d.entries.iter().map(|e| (e.include, e.merge_previous, e.label.clone(), e.description.clone(), e.line.clone())).collect::<Vec<_>>()
        };
        assert_eq!(review(&again), review(&d));
    }

    #[test]
    fn the_look_and_the_channel_outro_load_and_go_back() {
        let mut p = plan();
        p["style"] = json!("tech");
        p["timeline"] = json!(true);
        p["loudness"] = json!("social");
        p["transitions"] = json!(true);
        p["outro"] = json!({
            "logo": "/x/logo.png", "channel": "H4hacks", "handle": "@H4hacks", "cta": "Subscribe", "ctaDone": "Subscribed",
            "background": [{"item": 4830, "from": 5.0, "to": 25.0}, {"item": 4831}], "seconds": 11.0
        });
        let mut d = ShowcaseDraft::default();
        d.load(&p);
        assert_eq!((d.look.style.as_str(), d.look.timeline, d.look.loudness.as_str(), d.look.embed_captions), ("tech", true, "social", false));
        let o = &d.look.outro;
        assert!(o.on && o.channel == "H4hacks" && o.cta_done == "Subscribed" && o.seconds == 11.0);
        assert_eq!(o.background, "4830:5:25, 4831");
        // the rest of the look stays as it came
        assert_eq!(d.extra.keys().collect::<Vec<_>>(), ["subtitle", "transitions", "width"]);
        d.look.outro.tagline = "Hacking, gadgets and robots".into();
        d.look.outro.background = "4830:5:25, nonsense, 4832::9".into();
        d.look.embed_captions = true;
        let back = d.plan();
        assert_eq!(
            (back["style"].as_str(), back["timeline"].as_bool(), back["loudness"].as_str(), back["embedCaptions"].as_bool()),
            (Some("tech"), Some(true), Some("social"), Some(true))
        );
        assert_eq!(back["transitions"], true);
        assert_eq!(back["outro"]["tagline"], "Hacking, gadgets and robots");
        assert_eq!(back["outro"]["background"], json!([{"item": 4830, "from": 5.0, "to": 25.0}, {"item": 4832, "to": 9.0}]));
        assert!(back["outro"].get("terminal").is_none(), "no words made up");
        // the engine takes it
        assert!(filmcraft_autocut::look::Look::from_plan(&back).is_ok_and(|l| l.outro.is_some_and(|o| o.channel.as_deref() == Some("H4hacks"))));
        // a custom style object stays in the plan; the outro off leaves it out
        let mut p = plan();
        p["style"] = json!({"accent": "#ff0080"});
        d.load(&p);
        assert!(d.look.style.is_empty() && !d.look.outro.on);
        assert_eq!(d.plan()["style"], json!({"accent": "#ff0080"}));
        assert!(d.plan().get("outro").is_none());
    }

    #[test]
    fn hostile_plans_load_without_trusting_them() {
        let mut d = ShowcaseDraft::default();
        for p in [json!(null), json!([1, 2]), json!({"entries": "all", "script": 7}), json!({"entries": [5, {"shots": "x"}], "title": 3})] {
            d.load(&p);
            for e in &d.entries {
                assert!(e.shots().is_empty(), "{p}");
            }
        }
        let many = json!({"entries": vec![json!({}); MAX_ENTRIES + 10]});
        d.load(&many);
        assert_eq!(d.entries.len(), MAX_ENTRIES);
        // a shot without a best moment, or a non-finite one, is no shot
        assert!(shots(&json!({"shots": [{"item": 1}, {"item": 2, "best": "x"}]})).is_empty());
        // at most 64 shots are listed
        let lots = json!({"shots": vec![json!({"item": 1, "best": 1.0}); 200]});
        assert_eq!(shots(&lots).len(), MAX_SHOTS);
    }

    #[test]
    fn make_params_prefer_the_subject_over_the_prompt() {
        let d = ShowcaseDraft { subject: " robot ".into(), since: "2020".into(), prompt: "ignored".into(), ..Default::default() };
        assert_eq!(d.make_params(), json!({"subject": "robot", "since": "2020", "voice": "", "mood": "epic"}));
        let d = ShowcaseDraft { subject: String::new(), prompt: "make a video of every robot".into(), title: "Robots".into(), ..Default::default() };
        assert_eq!(d.make_params(), json!({"prompt": "make a video of every robot", "title": "Robots", "voice": "", "mood": "epic"}));
        // a Google Photos album as the seed
        let d = ShowcaseDraft { album: " Robot showcase ".into(), ..Default::default() };
        assert_eq!(d.make_params(), json!({"subject": "robot", "album": "Robot showcase", "voice": "", "mood": "epic"}));
    }

    #[test]
    fn shorts_params_from_the_form() {
        let mut d = ShowcaseDraft::default();
        assert_eq!(d.shorts_params(), json!({"count": 3, "aspect": "9:16", "captions": true}));
        // what an agent or a hand-edited state could put there
        d.shorts_count = 99;
        d.shorts_aspect = "weird".into();
        d.shorts_export = " /tmp/out ".into();
        assert_eq!(d.shorts_params(), json!({"count": 20, "aspect": "9:16", "captions": true, "export": "/tmp/out"}));
        d.shorts_count = 0;
        d.shorts_aspect = "4:5".into();
        assert_eq!(d.shorts_params()["count"], 1);
        assert_eq!(d.shorts_params()["aspect"], "4:5");
    }

    #[test]
    fn dates_and_export_paths() {
        assert_eq!(date(1_665_741_668), "2022-10-14");
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(-86_400), "1969-12-31");
        // past chrono's years: no date rather than a made-up one
        assert_eq!(date(i64::MAX), "");
        assert!(default_export_path("Every Robot: 2020/2026").ends_with("/Every Robot_ 2020_2026.mp4"));
        assert!(default_export_path("  ").ends_with("/Showcase.mp4"));
        let d = ShowcaseDraft { title: "Robots".into(), ..Default::default() };
        assert!(d.export_to().ends_with("/Robots.mp4"), "the default follows the title");
        let d = ShowcaseDraft { export_path: " /tmp/x.mp4 ".into(), ..d };
        assert_eq!(d.export_to(), "/tmp/x.mp4");
    }

    /// Each button runs its command with what the panel shows; the view's own actions run none.
    #[test]
    fn each_action_runs_its_command() {
        let mut d = ShowcaseDraft::default();
        d.load(&plan());
        d.subject = "robot".into();
        d.upload = true;
        let names = |a: Action| d.commands(&a).into_iter().map(|(c, _)| c).collect::<Vec<_>>();
        assert_eq!(names(Action::Analyze), ["autocut.makeShowcase"]);
        assert_eq!(names(Action::Shorts), ["autocut.shorts"]);
        assert_eq!(names(Action::WriteScript), ["autocut.showcasePlan"]);
        assert_eq!(names(Action::Build { export: false }), ["autocut.showcaseBuild"]);
        assert_eq!(names(Action::Play { item: 5, seconds: 4.0 }), ["source.open", "source.setPlayhead"]);
        assert!(names(Action::PickLogo).is_empty());
        assert_eq!(d.commands(&Action::Cancel(42)), vec![("jobs.cancel", json!({"job": 42}))]);
        assert_eq!(d.commands(&Action::Analyze)[0].1, d.make_params());
        // Write script sends the reviewed entries; with none, the analysis is grouped afresh
        let p = d.write_script_params();
        assert_eq!((p["title"].as_str(), p["mood"].as_str(), p["subject"].as_str()), (Some("Robots"), Some("calm"), Some("robot")));
        assert_eq!(p["entries"].as_array().map(Vec::len), Some(2));
        assert!(ShowcaseDraft { subject: " ".into(), ..Default::default() }.write_script_params().get("entries").is_none());
        assert!(ShowcaseDraft { subject: " ".into(), ..Default::default() }.write_script_params().get("subject").is_none());
        // Build sends the plan; Build and export says where and whether it is uploaded
        let build = d.commands(&Action::Build { export: false }).remove(0).1;
        assert_eq!(build, json!({"plan": d.plan()}));
        let export = d.build_params(true);
        assert_eq!((export["upload"].as_bool(), export["export"].as_str().is_some_and(|p| p.ends_with("/Robots.mp4"))), (Some(true), true));
        // a shot plays from a second before its best moment, never before the start
        assert_eq!(d.commands(&Action::Play { item: 5, seconds: 4.0 })[1].1, json!({"seconds": 3.0}));
        assert_eq!(d.commands(&Action::Play { item: 5, seconds: 0.4 })[1].1, json!({"seconds": 0.0}));
    }

    /// What the view is asked to do after an action, and the engine's refusal as the error.
    #[test]
    fn run_reports_what_happened() {
        let mut s = Session::default();
        let d = ShowcaseDraft::default();
        assert_eq!(run(&mut s, &d, Action::PickLogo), Ok(Then::PickLogo));
        // without AutoCut's host the engine refuses, and says why
        let e = run(&mut s, &d, Action::Analyze).unwrap_err();
        assert!(e.contains("not available"), "{e}");
        // no such media item: nothing plays
        assert!(run(&mut s, &d, Action::Play { item: 987_654, seconds: 2.0 }).is_err());
    }

    #[test]
    fn the_review_numbers_its_entries() {
        let e = |include: bool, merge_previous: bool| DraftEntry { include, merge_previous, ..Default::default() };
        let list = [e(true, false), e(true, true), e(false, false), e(true, false), e(true, true)];
        // as the panel walks them: an entry of its own counts, then it is headed
        let mut number = 0;
        let mut headings = Vec::new();
        for x in &list {
            if x.numbered(number) {
                number += 1;
            }
            headings.push(x.heading(number));
        }
        assert_eq!(headings, [Heading::Number(1), Heading::With(1), Heading::LeftOut, Heading::Number(2), Heading::With(2)]);
        // the first entry is never merged into one before it
        assert!(e(true, true).numbered(0));
        assert_eq!(ShowcaseDraft { entries: list.to_vec(), ..Default::default() }.counts(), (5, 2));
        // a photo shot says so, and its move
        let x = DraftEntry {
            entry: json!({"unix": 0, "shots": [{"item": 1}, {"item": 2, "name": "b.jpg", "best": 1.5, "photo": true, "move": "pushIn"}, {"item": 3, "best": -2.0, "photo": true}]}),
            ..Default::default()
        };
        let shots = x.shots();
        assert_eq!(shots.len(), 2);
        assert_eq!((shots[0].item, shots[0].name.as_str(), shots[0].photo.clone()), (2, "b.jpg", Some(Some("pushIn".to_string()))));
        assert_eq!((shots[1].item, shots[1].name.as_str(), shots[1].best, shots[1].photo.clone()), (3, "clip", 0.0, Some(None)));
        assert_eq!(x.first_shot().map(|s| s.item), Some(2));
        assert_eq!(x.date(), "1970-01-01");
        assert_eq!(DraftEntry::default().date(), "");
    }

    #[test]
    fn buttons_are_enabled_when_their_command_can_run() {
        let mut d = ShowcaseDraft { subject: " ".into(), prompt: String::new(), ..Default::default() };
        assert!(!d.can_analyze(true), "nothing to look for");
        d.prompt = "every robot".into();
        assert!(d.can_analyze(true) && !d.can_analyze(false));
        assert!(!d.can_write_script(true, false, false), "no entries and no analysis");
        assert!(d.can_write_script(true, false, true) && !d.can_write_script(true, true, true));
        assert!(!d.can_build(true, false), "no entry in the video");
        d.load(&plan());
        assert!(d.can_build(true, false) && !d.can_build(true, true) && !d.can_build(false, false));
        d.set_logo("/x/logo.png".into());
        assert!(d.look.outro.on && d.look.outro.logo == "/x/logo.png");
    }

    #[test]
    fn patches_merge_fields_and_entries_and_refuse_nonsense() {
        let mut d = ShowcaseDraft::default();
        d.load(&plan());
        let p = patch_draft(&d, &json!({"title": "Bots", "entries": {"1": {"label": "Dog", "include": true}}})).unwrap();
        assert_eq!((p.title.as_str(), p.entries[1].label.as_str(), p.entries[1].include), ("Bots", "Dog", true));
        assert_eq!(p.entries[0], d.entries[0], "other entries stay");
        // a list replaces the entries
        let p = patch_draft(&d, &json!({"entries": [{"label": "only"}]})).unwrap();
        assert_eq!(p.entries.len(), 1);
        for bad in [
            json!({"entries": {"first": {}}}),
            json!({"entries": {"9": {"label": "x"}}}),
            json!({"entries": [{"label": 3}]}),
            json!({"title": ["Robots"]}),
            json!("robots"),
        ] {
            assert!(patch_draft(&d, &bad).is_err(), "{bad}");
        }
        assert!(patch_draft(&ShowcaseDraft::default(), &json!({"entries": {"0": {"include": false}}})).is_err(), "no entries to patch");
        // at most MAX_ENTRIES survive
        let many = json!({"entries": vec![json!({}); MAX_ENTRIES + 3]});
        assert_eq!(patch_draft(&d, &many).unwrap().entries.len(), MAX_ENTRIES);
    }

    /// A job started elsewhere brings the panel forward once; its end is reported once.
    #[test]
    fn poll_follows_the_plan_and_the_job() {
        let mut s = Session::default();
        let mut d = ShowcaseDraft::default();
        assert_eq!(poll(&s, &mut d), Polled::default(), "nothing yet");
        // a new plan loads
        {
            let mut st = s.autocut.state.lock().unwrap();
            st.plan = Some(plan());
            st.plan_revision = 1;
        }
        assert_eq!(poll(&s, &mut d), Polled::default());
        assert_eq!((d.entries.len(), d.plan_revision, d.title.as_str()), (2, 1, "Robots"));
        // a new analysis without a new plan clears the entries
        s.autocut.state.lock().unwrap().report_revision = 1;
        poll(&s, &mut d);
        assert!(d.entries.is_empty());
        // a running job: the panel comes forward once and the view draws again soon
        let progress = Arc::new(filmcraft_export::Progress::default());
        let result = Arc::new(std::sync::Mutex::new(None));
        s.jobs.push(filmcraft_engine::Job { id: 7, label: "showcase".into(), progress: progress.clone(), result });
        s.autocut.state.lock().unwrap().job = Some((7, filmcraft_engine::autocut::TaskKind::Make));
        d.analyze_open = true;
        assert_eq!(poll(&s, &mut d), Polled { show_panel: true, running: true, status: None });
        assert!(!d.analyze_open);
        assert_eq!(poll(&s, &mut d), Polled { show_panel: false, running: true, status: None });
        let v = job_view(&s).unwrap();
        assert_eq!((v.id, v.running, v.fraction), (7, true, 0.0));
        progress.total.store(4, Ordering::Relaxed);
        progress.done.store(1, Ordering::Relaxed);
        assert_eq!(job_view(&s).map(|v| v.fraction), Some(0.25));
        // it fails: the status says how, once
        *progress.error.lock().unwrap() = Some("cancelled".into());
        progress.finished.store(true, Ordering::Relaxed);
        assert_eq!(poll(&s, &mut d).status.as_deref(), Some("Showcase: cancelled"));
        assert_eq!(poll(&s, &mut d), Polled::default());
        // a job the session no longer has is no job to show
        s.jobs.clear();
        assert!(job_view(&s).is_none());
    }

    #[test]
    fn open_needs_the_command() {
        let s = Session::default();
        let mut d = ShowcaseDraft { analyze_open: false, ..Default::default() };
        // without AutoCut's host the menu item is disabled, and says why
        assert!(open(&s, &mut d).is_err());
        assert!(!d.analyze_open);
        assert!(available(&s).is_err() && !has_report(&s));
        assert_eq!(voices().first().map(|v| v.0.as_str()), Some(""), "no narration comes first");
    }
}
