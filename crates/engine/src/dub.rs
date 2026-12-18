//! Dub packs: a finished sequence's voice-over in the languages its subtitles are published in,
//! read by the user's own cloned voice, timed to the picture and mixed over the video's music
//! and effects, with subtitles, ready for YouTube's multi-language audio (Studio ▸ Languages ▸
//! Dub; the YouTube Data API has no upload for audio tracks, so Studio is the way in).
//!
//! | command | does |
//! |---|---|
//! | `dub.languages` | every language a pack can be made in: its engines (VoxCPM2, IndicF5) and whether they are installed, the recogniser of its back-check, YouTube's code, and which are the defaults (the settings' list, else [`DEFAULT_LANGUAGES`]) |
//! | `dub.settings` | the user's dub settings (`<data dir>/dub.json`: `languages`, `voice`, `engines`, `voxPrompt`); with any of them, sets them (`reset: true` back to the defaults) |
//! | `dub.plan` | job (dry run): the lines (narration clips, else a caption track, else transcripts or a transcription of the speech), their slots and budgets, the translations into each language and what will not fit; written to `out/plan.json` when `out` is given. A reviewed plan goes back to `dub.make` as `plan` |
//! | `dub.make` | job: the pack in `out`: per language `<code>.m4a` (or `.wav`; exactly the range's length, the original mix's loudness), `<code>.srt`, then `manifest.json` (languages, engines, checks, warnings) and `README.txt` (the Studio steps) |
//! | `dub.check` | a pack in `out` checked again: every file there, its length against the manifest, the subtitles in order and inside the video, the lines the back-check never heard clearly |
//!
//! **Lines and translation.** See [`crate::dub_lines`] for where lines come from and their
//! budgets. Translations come from the host's [`Translator`] (the desktop app, the CLI and the
//! MCP server install AutoCut's: local models through Ollama, Malayalam through its
//! spoken-Malayalam writer) with the glossary (`glossary`, `glossaryPath`, and the names found
//! in the lines) kept as written and each line's character budget. A line that comes out
//! longer than its slot is asked for again, shorter (twice at most), then sped up at its pitch
//! (at most [`dub_audio::MAX_STRETCH`]); a line that still does not fit starts after the one
//! before it ends (never over it) and the manifest says how late.
//!
//! **Voices.** Each language is read by the engine that speaks it (`filmcraft_tts::dub`); where
//! both do (Hindi) `engines: {"hi": "auto"}` (the default) reads the first lines with both and
//! keeps the one heard more clearly and more like the voice. VoxCPM reads after `voxPrompt`
//! (the voice's profile by default). Every reading is checked (`check: "strict"`, the default):
//! a recogniser for the language hears it back (`whisper-large-v3-turbo`, Malayalam
//! `whisper-medium-ml`; the language's `maxCer`, or reported only where the recogniser is weak)
//! and the speaker model compares it with the voice (ECAPA, [`crate::narration::MIN_VOICE_SIMILARITY`]);
//! a reading that fails is read again with the next seed (`takes`, 3 by default), the best kept.
//!
//! **Sound.** See [`crate::dub_audio`]: the bed is the mix without the voice (narration
//! silenced; `dialogue`: speech baked into clips taken out with voice isolation, `auto` /
//! `remove`, or `mute`, `keep`), the voice is as loud as the original speech and the dub as
//! loud as the original mix. Nothing in the project changes; the job renders copies.
//!
//! One pack job runs at a time; progress and cancellation are a job's (`jobs.list`,
//! `jobs.cancel`), the outcome (the plan or the manifest) is the answer's with `wait: true` and
//! `dub.inspect`'s afterwards.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

use filmcraft_project::{ItemId, Project};
use filmcraft_time::Tick;
use filmcraft_tts::dub::{self as tdub, Engine, VoxPrompt};

use crate::commands::{CommandSpec, always, bad, bool_p, has_seq, str_p, u64_p};
use crate::dub_audio::{self, SpeechPlan};
use crate::dub_lines::{self as lines};
pub use crate::dub_lines::{DEFAULT_LANGUAGES, Language, Line, MAX_LANGUAGES, MAX_LINES, MAX_SECONDS, Origin, Settings, language, languages};
use crate::{EngineError, Result, Session};

/// Most readings of one line the check may ask for.
pub const MAX_TAKES: u32 = 6;
/// Readings of a line by default (the first and two retakes).
pub const DEFAULT_TAKES: u32 = 3;
/// Times a line that does not fit is asked for again, shorter.
pub const MAX_SHORTER: u32 = 2;
/// The dubs' loudness when the voice's own files are missing and no `loudness` is given, LUFS
/// (YouTube's playback reference).
pub const MISSING_VOICE_LUFS: f64 = -14.0;
/// Lines read with both engines to choose between them.
const ENGINE_TRIAL_LINES: usize = 3;
/// Readings shorter than this are not compared with the voice (the speaker model is unreliable).
const MIN_GATE_SECONDS: f64 = 1.5;
/// Longest wait for the GPU while another process speaks on it.
const GPU_WAIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// Largest plan or glossary file read.
const MAX_FILE_BYTES: u64 = 16 << 20;
/// Longest title handed to the translator.
const MAX_TITLE_CHARS: usize = 200;
/// Longest description handed to the translator (YouTube's limit).
const MAX_DESCRIPTION_CHARS: usize = 5000;

// ------------------------------------------------------------------------------------- hooks

/// A line to translate and its budget.
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    pub text: String,
    /// Spoken characters (letters and their marks) the line's slot holds.
    pub max_chars: usize,
    /// The translation that did not fit, when asking for a shorter one.
    pub previous: Option<String>,
}

/// What a translator is asked.
pub struct Request<'a> {
    /// The lines' language (a pack code; `""` when not known) and its name.
    pub source: &'a str,
    pub source_name: &'a str,
    pub target: &'a Language,
    pub lines: &'a [Ask],
    /// Terms kept as written (`(term, spelling)`): names and brand names.
    pub glossary: &'a [(String, String)],
    /// What the video is (its sequence's name), for context.
    pub title: &'a str,
}

/// Translates lines (installed by the host: AutoCut's local models).
pub trait Translator: Send + Sync {
    /// The model, for reports ("ollama:gemma3:12b").
    fn id(&self) -> String;
    /// One translation per asked line (`None`: none came), in order.
    fn translate(&self, req: &Request<'_>, progress: &mut dyn FnMut(&str)) -> std::result::Result<Vec<Option<String>>, String>;
    /// The job is done with it for now (free the model's memory before the voices load).
    fn release(&self) {}
}

/// A voice reading lines with one engine.
pub trait Speak: Send {
    fn rate(&self) -> u32;
    /// `text` in `language` (ISO 639-1) with `seed`: mono at [`Speak::rate`].
    fn speak(&self, text: &str, language: &str, seed: u64) -> std::result::Result<Vec<f32>, String>;
    fn describe(&self) -> String;
}

/// Loads voices (tests install their own; none: the cloned voices, `filmcraft_tts::dub`).
pub trait Voices: Send + Sync {
    fn load(&self, voice: &str, engine: Engine, prompt: &VoxPrompt) -> std::result::Result<Box<dyn Speak>, String>;
}

/// Hears readings back and transcribes speech (tests install their own; none: Whisper).
pub trait Ear: Send + Sync {
    /// The model that hears `language` (a recogniser code), if one is installed.
    fn model(&self, language: &str) -> Option<String>;
    /// What is heard in mono `samples` at `rate`, in `language`.
    fn hear(&self, samples: &[f32], rate: u32, language: &str) -> std::result::Result<String, String>;
    /// The words of mono 16 kHz `audio` with their times (`language`: `None` detects it).
    fn transcribe(&self, audio: &[f32], language: Option<&str>) -> std::result::Result<filmcraft_project::Transcript, String>;
}

/// The session's dub packs: the host's translator and test hooks, and finished jobs' outcomes.
#[derive(Default)]
pub struct Dubs {
    pub translator: Option<Arc<dyn Translator>>,
    pub voices: Option<Arc<dyn Voices>>,
    pub ear: Option<Arc<dyn Ear>>,
    pub gate: Option<Arc<dyn filmcraft_tts::heard::VoiceMatch>>,
    /// Use the settings file at this path instead of `<data dir>/dub.json` (tests).
    pub settings_path: Option<PathBuf>,
    outcomes: Arc<Mutex<HashMap<u64, Value>>>,
    running: Option<u64>,
    last: Option<u64>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ------------------------------------------------------------------------------------- commands

pub const PLAN_PARAMS: &str = r#"{"sequence":id?,"languages":["hi","ta",…]? (default: the settings' list, else the 26 defaults; dub.languages),"from":seconds?,"to":seconds? (the range; default the whole sequence),"source":"auto"|"narration"|"captions"|"transcript"="auto","captionTrack":id?,"sourceLanguage":"en"|"ml"|…? (when the lines do not say),"glossary":{"term":"spelling"}|["term"]?,"glossaryPath":file?,"title":str?,"out":folder? (plan.json there),"wait":bool=false}"#;
pub const MAKE_PARAMS: &str = r#"{"out":folder,"sequence":id?,"languages":[code]?,"from":seconds?,"to":seconds?,"source":"auto"|"narration"|"captions"|"transcript"="auto","captionTrack":id?,"sourceLanguage":code?,"glossary":{"term":"spelling"}|["term"]?,"glossaryPath":file?,"title":str? (default: the sequence's name; translated into localizations.json),"description":str? (the video's description, translated too),"plan":file|{plan}? (a reviewed dub.plan: its translations),"voice":"clone:<name>"? (default: the settings', else the first natural clone),"engines":{"hi":"auto"|"indicf5"|"voxcpm"}?,"voxPrompt":"profile"|"reference"|"continuation"|"malayalamReference"|"malayalamContinuation"="profile","format":"m4a"|"wav"="m4a","takes":1..6=3,"check":"strict"|"off"="strict","dialogue":"auto"|"remove"|"mute"|"keep"="auto","maxStretch":1..1.3=1.15,"loudness":-30..-8? (LUFS: the dubs' loudness; default the original mix's, or -14 when the voice's own files are missing: give the published video's),"original":bool=false (also voice the video's own language),"wait":bool=false}"#;

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "dub.languages",
            label: "Dub Pack Languages",
            menu: &[],
            shortcut: None,
            params: "{}",
            enabled: always,
            run: list_languages,
            journal: false,
        },
        CommandSpec {
            id: "dub.settings",
            label: "Dub Pack Settings",
            menu: &[],
            shortcut: None,
            params: r#"{"languages":[code]?,"voice":"clone:<name>"?,"engines":{"hi":"auto"|"indicf5"|"voxcpm"}?,"voxPrompt":str?,"reset":bool=false}"#,
            enabled: always,
            run: settings_cmd,
            journal: false,
        },
        CommandSpec {
            id: "dub.plan",
            label: "Plan a Dub Pack",
            menu: &[],
            shortcut: None,
            params: PLAN_PARAMS,
            enabled: has_seq,
            run: |s, p| start(s, p, Kind::Plan),
            journal: false,
        },
        CommandSpec {
            id: "dub.make",
            label: "Dub Pack…",
            menu: &["File", "Export"],
            shortcut: None,
            params: MAKE_PARAMS,
            enabled: has_seq,
            run: |s, p| start(s, p, Kind::Make),
            journal: false,
        },
        CommandSpec {
            id: "dub.check",
            label: "Check a Dub Pack",
            menu: &[],
            shortcut: None,
            params: r#"{"out":folder}"#,
            enabled: always,
            run: check_cmd,
            journal: false,
        },
        CommandSpec {
            id: "dub.inspect",
            label: "Inspect Dub Pack Job",
            menu: &[],
            shortcut: None,
            params: r#"{"job":u64?}"#,
            enabled: always,
            run: inspect,
            journal: false,
        },
    ]
}

/// The user's settings (the session's path, else `<data dir>/dub.json`) and why they were not
/// read, if they were not.
fn load_settings(s: &Session) -> (Settings, Option<String>, Option<PathBuf>) {
    let path = s.dub.settings_path.clone().or_else(Settings::path);
    match &path {
        Some(p) => {
            let (st, why) = Settings::load_from(p);
            (st, why, path)
        }
        None => (Settings::default(), None, None),
    }
}

fn models_dir() -> Option<PathBuf> {
    crate::transcript::models_dir()
}

/// Whether `engine`'s model is in `dir`.
fn engine_installed(dir: Option<&Path>, engine: Engine) -> bool {
    let Some(dir) = dir else { return false };
    if !cfg!(feature = "neural-voices") {
        return false;
    }
    match engine {
        Engine::VoxCpm => {
            filmcraft_tts::catalog::voxcpm(filmcraft_tts::catalog::DEFAULT_VOXCPM).is_some_and(|p| filmcraft_tts::catalog::voxcpm_installed(dir, p))
        }
        Engine::IndicF5 => filmcraft_tts::catalog::voxcpm_installed(dir, &filmcraft_tts::catalog::INDICF5),
    }
}

/// Speech model `id` is in `dir` with its pinned size and SHA-256. Checking hashes gigabytes, so
/// a model found installed is remembered for the process (one not found is looked at again: it
/// may be downloaded meanwhile).
fn speech_installed(dir: &Path, id: &str) -> bool {
    static FOUND: std::sync::OnceLock<Mutex<Vec<(PathBuf, String)>>> = std::sync::OnceLock::new();
    let found = FOUND.get_or_init(Default::default);
    if lock(found).iter().any(|(d, m)| d == dir && m == id) {
        return true;
    }
    let ok = filmcraft_speech::models::find(id).is_some_and(|m| filmcraft_speech::models::installed(dir, m));
    if ok {
        let mut g = lock(found);
        if g.len() < 64 {
            g.push((dir.to_path_buf(), id.to_string()));
        }
    }
    ok
}

/// The recogniser model that hears `l` on this machine (installed or not) and whether it is.
fn recogniser_for(dir: Option<&Path>, l: &Language) -> Option<(&'static str, bool)> {
    let w = l.whisper.as_deref()?;
    let installed = |id: &str| dir.is_some_and(|d| speech_installed(d, id)) && filmcraft_speech::available();
    if w == "ml" && installed(filmcraft_speech::models::MALAYALAM_MODEL) {
        return Some((filmcraft_speech::models::MALAYALAM_MODEL, true));
    }
    Some((filmcraft_speech::models::TURBO_MODEL, installed(filmcraft_speech::models::TURBO_MODEL)))
}

fn list_languages(s: &mut Session, _: &Value) -> Result<Value> {
    let (settings, why, _) = load_settings(s);
    let defaults = settings.language_codes();
    let dir = models_dir();
    let installed = |e: Engine| engine_installed(dir.as_deref(), e);
    let list: Vec<Value> = languages()
        .iter()
        .map(|l| lines::language_json(l, defaults.iter().any(|d| language(d).is_some_and(|x| x.code == l.code)), &installed, recogniser_for(dir.as_deref(), l)))
        .collect();
    Ok(json!({
        "languages": list,
        "defaults": defaults,
        "builtInDefaults": DEFAULT_LANGUAGES,
        "settingsNote": why,
        "speakerCheck": {"model": filmcraft_speech::models::ECAPA_MODEL, "minSimilarity": crate::narration::MIN_VOICE_SIMILARITY},
        "translator": s.dub.translator.as_ref().map(|t| t.id()),
    }))
}

fn strings_p(cmd: &str, p: &Value, key: &str, max: usize) -> Result<Option<Vec<String>>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) if a.len() <= max => {
            let v: Option<Vec<String>> = a.iter().map(|x| x.as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty() && s.len() <= 32)).collect();
            v.map(Some).ok_or_else(|| bad(cmd, format!("`{key}` is a list of language codes")))
        }
        Some(Value::String(t)) => {
            let v: Vec<String> = t.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
            if v.len() > max || v.iter().any(|x| x.len() > 32) {
                return Err(bad(cmd, format!("at most {max} language codes in `{key}`")));
            }
            Ok(Some(v))
        }
        Some(_) => Err(bad(cmd, format!("`{key}` is a list of at most {max} language codes"))),
    }
}

fn engines_p(cmd: &str, p: &Value) -> Result<Option<BTreeMap<String, String>>> {
    match p.get("engines") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(o)) if o.len() <= MAX_LANGUAGES => {
            let mut out = BTreeMap::new();
            for (k, v) in o {
                let l = language(k).ok_or_else(|| bad(cmd, format!("engines: unknown language `{}`", k.chars().take(16).collect::<String>())))?;
                let e = v.as_str().map(str::trim).unwrap_or_default();
                if e != "auto" && Engine::from_id(e).is_none() {
                    return Err(bad(cmd, "engines: each is \"auto\", \"indicf5\" or \"voxcpm\""));
                }
                if let Some(en) = Engine::from_id(e)
                    && !en.speaks(&l.code)
                {
                    return Err(bad(cmd, format!("engines: {} does not speak {}", en.name(), l.name)));
                }
                out.insert(l.code.clone(), e.to_ascii_lowercase());
            }
            Ok(Some(out))
        }
        Some(_) => Err(bad(cmd, "`engines` is {\"<code>\": \"auto\"|\"indicf5\"|\"voxcpm\"}")),
    }
}

fn settings_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "dub.settings";
    if !p.is_object() && !p.is_null() {
        return Err(bad(cmd, "parameters must be an object"));
    }
    let (mut st, why, path) = load_settings(s);
    let mut changed = false;
    if bool_p(p, "reset").unwrap_or(false) {
        st = Settings::default();
        changed = true;
    }
    if let Some(l) = strings_p(cmd, p, "languages", MAX_LANGUAGES)? {
        let picked = lines::pick(&l).map_err(|e| bad(cmd, e))?;
        st.languages = picked.iter().map(|l| l.code.clone()).collect();
        changed = true;
    }
    match p.get("voice") {
        None | Some(Value::Null) => {}
        Some(Value::String(v)) => {
            lines::check_voice(v.trim()).map_err(|e| bad(cmd, e))?;
            st.voice = Some(v.trim().to_string());
            changed = true;
        }
        Some(_) => return Err(bad(cmd, "`voice` is `clone:<name>`")),
    }
    if let Some(e) = engines_p(cmd, p)? {
        st.engines = e;
        changed = true;
    }
    if let Some(v) = p.get("voxPrompt").filter(|v| !v.is_null()) {
        let id = v.as_str().ok_or_else(|| bad(cmd, "`voxPrompt` is a string"))?;
        st.vox_prompt = Some(lines::vox_prompt_id(id).map_err(|e| bad(cmd, e))?.to_string());
        changed = true;
    }
    if changed {
        let path = path.ok_or_else(|| bad(cmd, "no data directory to keep the settings in"))?;
        st.save_to(&path).map_err(|e| bad(cmd, e))?;
    }
    Ok(json!({"settings": st, "languages": st.language_codes(), "saved": changed, "note": if changed { None } else { why }}))
}

// ------------------------------------------------------------------------------------- jobs

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Plan,
    Make,
}

impl Kind {
    fn cmd(self) -> &'static str {
        match self {
            Kind::Plan => "dub.plan",
            Kind::Make => "dub.make",
        }
    }
}

/// Everything a job needs, checked and taken from the session before it starts.
struct Job {
    kind: Kind,
    project: Arc<Project>,
    seq: ItemId,
    seq_name: String,
    range: (Tick, Tick),
    source: Option<Origin>,
    caption_track: Option<u64>,
    source_language: Option<String>,
    languages: Vec<&'static Language>,
    glossary: Vec<(String, String)>,
    title: String,
    /// The video's description, translated into `localizations.json` with the title.
    description: Option<String>,
    voice: String,
    engines: BTreeMap<String, String>,
    vox_prompt: String,
    format: String,
    takes: u32,
    check: bool,
    dialogue: String,
    max_stretch: f64,
    /// The dubs' integrated loudness (LUFS) when given; else the original mix's.
    loudness: Option<f64>,
    original: bool,
    out: Option<PathBuf>,
    plan: Option<Value>,
    translator: Option<Arc<dyn Translator>>,
    voices: Option<Arc<dyn Voices>>,
    ear: Option<Arc<dyn Ear>>,
    gate: Option<Arc<dyn filmcraft_tts::heard::VoiceMatch>>,
    models_dir: Option<PathBuf>,
    provider: crate::media_pool::PoolProvider,
}

fn read_json_file(cmd: &str, path: &str) -> Result<Value> {
    let p = Path::new(path);
    let meta = std::fs::metadata(p).map_err(|e| bad(cmd, format!("{path}: {e}")))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(bad(cmd, format!("{path}: larger than {} MB", MAX_FILE_BYTES >> 20)));
    }
    let text = std::fs::read_to_string(p).map_err(|e| bad(cmd, format!("{path}: {e}")))?;
    serde_json::from_str(&text).map_err(|e| bad(cmd, format!("{path}: not JSON: {e}")))
}

fn seconds_p(cmd: &str, p: &Value, key: &str) -> Result<Option<f64>> {
    match p.get(key).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => match v.as_f64() {
            Some(x) if x.is_finite() && x >= 0.0 => Ok(Some(x)),
            _ => Err(bad(cmd, format!("`{key}`: seconds from the sequence's start (0 or more)"))),
        },
    }
}

/// The cloned voice the sequence's own narration speaks in: the `clone:` voice of most of its
/// enabled narration clips on unmuted tracks (ties go to the earliest), so a pack is read by the
/// voice the video already uses.
pub(crate) fn narration_voice(project: &Project, seq: &filmcraft_project::Sequence) -> Option<String> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for t in seq.audio_tracks.iter().filter(|t| !t.muted) {
        for it in t.items.iter().filter(|i| i.enabled) {
            let Some(n) = project.narrations.get(&it.item) else { continue };
            let v = n.voice.trim();
            if !v.starts_with("clone:") {
                continue;
            }
            if let Some(i) = counts.iter().position(|(name, _)| name == v) {
                if let Some((_, c)) = counts.get_mut(i) {
                    *c = c.saturating_add(1);
                }
            } else if counts.len() < 64 {
                counts.push((v.to_string(), 1));
            }
        }
    }
    let best = counts.iter().map(|(_, c)| *c).max()?;
    counts.into_iter().find(|(_, c)| *c == best).map(|(v, _)| v)
}

/// The first natural clone among the user's voices (feature `neural-voices`).
fn default_voice(dir: Option<&Path>) -> Option<String> {
    #[cfg(feature = "neural-voices")]
    {
        let voices = filmcraft_tts::clone::voices_dir(dir?);
        let mut list = filmcraft_tts::clone::list(&voices);
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list.into_iter().find(|p| p.natural.is_some() && p.consent).map(|p| p.id)
    }
    #[cfg(not(feature = "neural-voices"))]
    {
        let _ = dir;
        None
    }
}

fn job_from(s: &Session, p: &Value, kind: Kind) -> Result<Job> {
    let cmd = kind.cmd();
    if !p.is_object() && !p.is_null() {
        return Err(bad(cmd, "parameters must be an object"));
    }
    let seq = match u64_p(p, "sequence") {
        Some(id) => {
            let id = ItemId(id);
            s.project.sequence(id).ok_or_else(|| bad(cmd, "no such sequence"))?;
            id
        }
        None => s.state.active_sequence.ok_or(EngineError::NoSequence)?,
    };
    let q = s.project.sequence(seq).ok_or_else(|| bad(cmd, "no such sequence"))?;
    let len = q.duration().seconds();
    if !(len.is_finite() && len > 0.0) {
        return Err(bad(cmd, "the sequence is empty"));
    }
    let from = seconds_p(cmd, p, "from")?.unwrap_or(0.0).min(len);
    let to = seconds_p(cmd, p, "to")?.unwrap_or(len).min(len);
    if to <= from {
        return Err(bad(cmd, "`to` must be after `from`, inside the sequence"));
    }
    if to - from > MAX_SECONDS {
        return Err(bad(cmd, format!("a pack covers at most {} minutes; give `from` and `to`", MAX_SECONDS / 60.0)));
    }
    let (settings, _, _) = load_settings(s);
    let codes = strings_p(cmd, p, "languages", MAX_LANGUAGES)?.unwrap_or_else(|| settings.language_codes());
    let langs = lines::pick(&codes).map_err(|e| bad(cmd, e))?;
    let source = match str_p(p, "source").unwrap_or("auto") {
        "auto" => None,
        "narration" => Some(Origin::Narration),
        "captions" => Some(Origin::Captions),
        "transcript" => Some(Origin::Transcript),
        other => return Err(bad(cmd, format!("`source` is auto, narration, captions or transcript, not {:?}", other.chars().take(20).collect::<String>()))),
    };
    let caption_track = u64_p(p, "captionTrack");
    if let Some(t) = caption_track
        && !q.caption_tracks.iter().any(|c| c.id.0 == t)
    {
        return Err(bad(cmd, "`captionTrack`: no such caption track in the sequence"));
    }
    let source_language = match str_p(p, "sourceLanguage") {
        Some(l) => Some(language(l).map(|l| l.code.clone()).ok_or_else(|| bad(cmd, "`sourceLanguage`: unknown language (dub.languages)"))?),
        None => None,
    };
    let mut glossary = lines::glossary(p.get("glossary").unwrap_or(&Value::Null)).map_err(|e| bad(cmd, e))?;
    if let Some(path) = str_p(p, "glossaryPath") {
        let v = read_json_file(cmd, &crate::export_tools::expand_home(path))?;
        for (k, w) in lines::glossary(&v).map_err(|e| bad(cmd, format!("{path}: {e}")))? {
            if !glossary.iter().any(|(g, _)| *g == k) && glossary.len() < lines::MAX_GLOSSARY {
                glossary.push((k, w));
            }
        }
    }
    let seq_name = s.project.item(seq).map(|i| i.name.clone()).unwrap_or_default();
    let title = match p.get("title") {
        None | Some(Value::Null) => seq_name.clone(),
        Some(Value::String(t)) => t.trim().to_string(),
        Some(_) => return Err(bad(cmd, "`title` is a string")),
    };
    let title: String = title.chars().filter(|c| !c.is_control()).take(MAX_TITLE_CHARS).collect();
    let description = match p.get("description") {
        None | Some(Value::Null) => None,
        Some(Value::String(d)) if d.chars().count() <= MAX_DESCRIPTION_CHARS => Some(d.trim().to_string()).filter(|d| !d.is_empty()),
        Some(_) => return Err(bad(cmd, format!("`description` is text of at most {MAX_DESCRIPTION_CHARS} characters"))),
    };
    let out = match p.get("out") {
        None | Some(Value::Null) => None,
        Some(Value::String(o)) if !o.trim().is_empty() && o.len() <= 4096 => Some(PathBuf::from(crate::export_tools::expand_home(o.trim()))),
        Some(_) => return Err(bad(cmd, "`out` is a folder path")),
    };
    if kind == Kind::Make && out.is_none() {
        return Err(bad(cmd, "`out` is required: the folder the pack is written to"));
    }
    if let Some(o) = &out
        && o.exists()
        && !o.is_dir()
    {
        return Err(bad(cmd, format!("{}: not a folder", o.display())));
    }
    let plan = match p.get("plan") {
        None | Some(Value::Null) => None,
        Some(Value::String(path)) => Some(read_json_file(cmd, &crate::export_tools::expand_home(path))?),
        Some(v @ Value::Object(_)) => Some(v.clone()),
        Some(_) => return Err(bad(cmd, "`plan` is a plan.json path or a plan object")),
    };
    if let Some(pl) = &plan
        && !pl.get("languages").is_some_and(Value::is_array)
    {
        return Err(bad(cmd, "`plan` is a dub.plan outcome (an object with `languages`)"));
    }
    let models = models_dir();
    let voice = match p.get("voice") {
        None | Some(Value::Null) => {
            settings.voice.clone().or_else(|| narration_voice(&s.project, q)).or_else(|| default_voice(models.as_deref())).unwrap_or_default()
        }
        Some(Value::String(v)) => v.trim().to_string(),
        Some(_) => return Err(bad(cmd, "`voice` is `clone:<name>`")),
    };
    if kind == Kind::Make {
        if voice.is_empty() {
            return Err(bad(cmd, "no cloned voice: give `voice` (`clone:<name>`, tts.clonedVoices) or set one with dub.settings"));
        }
        lines::check_voice(&voice).map_err(|e| bad(cmd, e))?;
    }
    let mut engines = settings.engines.clone();
    if let Some(e) = engines_p(cmd, p)? {
        engines.extend(e);
    }
    let vox_prompt = match str_p(p, "voxPrompt").or(settings.vox_prompt.as_deref()) {
        Some(v) => lines::vox_prompt_id(v).map_err(|e| bad(cmd, e))?.to_string(),
        None => "profile".to_string(),
    };
    let format = match str_p(p, "format").unwrap_or("m4a") {
        f @ ("m4a" | "wav") => f.to_string(),
        _ => return Err(bad(cmd, "`format` is m4a or wav")),
    };
    let takes = match p.get("takes").filter(|v| !v.is_null()) {
        None => DEFAULT_TAKES,
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| (1..=MAX_TAKES).contains(n))
            .ok_or_else(|| bad(cmd, format!("`takes` is 1 to {MAX_TAKES}")))?,
    };
    let check = crate::narration::strict_requested(cmd, p)?;
    let dialogue = match str_p(p, "dialogue").unwrap_or("auto") {
        d @ ("auto" | "remove" | "mute" | "keep") => d.to_string(),
        _ => return Err(bad(cmd, "`dialogue` is auto, remove, mute or keep")),
    };
    let max_stretch = match p.get("maxStretch").filter(|v| !v.is_null()) {
        None => dub_audio::MAX_STRETCH,
        Some(v) => v.as_f64().filter(|x| x.is_finite() && (1.0..=1.3).contains(x)).ok_or_else(|| bad(cmd, "`maxStretch` is 1 to 1.3"))?,
    };
    let loudness = match p.get("loudness").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(v.as_f64().filter(|x| x.is_finite() && (-30.0..=-8.0).contains(x)).ok_or_else(|| bad(cmd, "`loudness` is -30 to -8 (LUFS)"))?),
    };
    let original = bool_p(p, "original").unwrap_or(false);
    let range = (Tick::from_seconds_f64(from), Tick::from_seconds_f64(to));
    Ok(Job {
        kind,
        project: s.project.clone(),
        seq,
        seq_name,
        range,
        source,
        caption_track,
        source_language,
        languages: langs,
        glossary,
        title,
        description,
        voice,
        engines,
        vox_prompt,
        format,
        takes,
        check,
        dialogue,
        max_stretch,
        loudness,
        original,
        out,
        plan,
        translator: s.dub.translator.clone(),
        voices: s.dub.voices.clone(),
        ear: s.dub.ear.clone(),
        gate: s.dub.gate.clone(),
        models_dir: models,
        provider: s.media.full_res_provider(s.project.clone(), s.services.clone()),
    })
}

/// The pack job running now, if any.
fn running(s: &Session) -> Option<u64> {
    let id = s.dub.running?;
    let j = s.jobs.iter().find(|j| j.id == id)?;
    (!j.progress.finished.load(Ordering::Relaxed)).then_some(id)
}

fn start(s: &mut Session, p: &Value, kind: Kind) -> Result<Value> {
    let cmd = kind.cmd();
    if let Some(id) = running(s) {
        return Err(bad(cmd, format!("a dub pack job is running (job {id}); wait for it or cancel it (jobs.cancel)")));
    }
    let job = job_from(s, p, kind)?;
    let wait = bool_p(p, "wait").unwrap_or(false);
    let label = match kind {
        Kind::Plan => format!("Planning a dub pack ({} languages)", job.languages.len()),
        Kind::Make => format!("Making a dub pack ({} languages)", job.languages.len()),
    };
    let j = crate::narration::new_job(s, label);
    let id = j.id;
    let (prog, res) = (j.progress.clone(), j.result.clone());
    let outcomes = s.dub.outcomes.clone();
    *lock(&prog.status) = "Starting…".into();
    s.dub.running = Some(id);
    s.dub.last = Some(id);
    let body = move || {
        let t0 = web_time::Instant::now();
        let r = run(job, &prog);
        let r = if prog.cancel.load(Ordering::Relaxed) { Err("cancelled".to_string()) } else { r };
        let status = match &r {
            Ok(v) => {
                let summary = v["summary"].as_str().unwrap_or("done").to_string();
                lock(&outcomes).insert(id, v.clone());
                Ok(summary)
            }
            Err(e) => Err(e.clone()),
        };
        crate::narration::finish(&prog, &res, status, t0);
    };
    let guarded = crate::export_tools::guard_job(j.progress.clone(), j.result.clone(), body);
    s.jobs.push(j);
    // always on a thread of its own, also with `wait` (a host's async runtime must not run the
    // translator's), joined when waiting
    #[cfg(not(target_arch = "wasm32"))]
    {
        // a thread that can't start fails the job, or it would block every later pack as running
        let handle = crate::export_tools::spawn_job_joinable(s, id, "filmcraft-dub", guarded)?;
        if wait {
            let _ = handle.join();
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = wait;
        guarded();
    }
    let mut out = json!({"job": id});
    if wait {
        if let Some(j) = s.jobs.iter().find(|j| j.id == id) {
            let v = j.to_json();
            if let Some(e) = v["result"]["error"].as_str() {
                return Err(EngineError::Other(format!("{cmd} failed: {e}")));
            }
        }
        out["outcome"] = lock(&s.dub.outcomes).get(&id).cloned().unwrap_or(Value::Null);
    }
    Ok(out)
}

/// What finished pack job `job` made (its plan or manifest), for `jobs.list`.
pub fn outcome_json(s: &Session, job: u64) -> Option<Value> {
    lock(&s.dub.outcomes).get(&job).cloned()
}

fn inspect(s: &mut Session, p: &Value) -> Result<Value> {
    let id = u64_p(p, "job").or(s.dub.last);
    let Some(id) = id else { return Ok(json!({"job": null})) };
    let job = s.jobs.iter().find(|j| j.id == id).map(crate::Job::to_json);
    Ok(json!({"job": id, "status": job, "outcome": lock(&s.dub.outcomes).get(&id).cloned()}))
}

// ------------------------------------------------------------------------------------- the run

fn status(p: &filmcraft_export::Progress, msg: impl Into<String>) {
    *lock(&p.status) = msg.into();
}

fn cancelled(p: &filmcraft_export::Progress) -> std::result::Result<(), String> {
    if p.cancel.load(Ordering::Relaxed) { Err("cancelled".into()) } else { Ok(()) }
}

/// The lines of the job's sequence (see [`crate::dub_lines`]) and where they came from.
/// Narration lines come with the voice clips that have no script (imported recordings on the
/// same tracks) transcribed beside them, when a recogniser is here.
fn gather(
    job: &Job,
    ear: Option<&dyn Ear>,
    plan: &SpeechPlan,
    prog: &filmcraft_export::Progress,
) -> std::result::Result<(Vec<Line>, Origin, Vec<String>), String> {
    let q = job.project.sequence(job.seq).ok_or("the sequence is gone")?;
    let mut notes = Vec::new();
    let pick = |o: Origin| -> Vec<Line> {
        match o {
            Origin::Narration => lines::narration_lines(&job.project, q),
            Origin::Captions => lines::caption_lines(q, job.caption_track),
            Origin::Transcript => lines::transcript_lines(&job.project, q, None),
        }
    };
    let order: Vec<Origin> = match job.source {
        Some(o) => vec![o],
        None => vec![Origin::Narration, Origin::Captions, Origin::Transcript],
    };
    for o in &order {
        let mut l = lines::slot(pick(*o), job.range.0, job.range.1);
        if l.is_empty() {
            continue;
        }
        if *o == Origin::Narration {
            let spans = unscripted_spans(job, plan, &l);
            match (spans.is_empty(), ear) {
                (true, _) => {}
                (false, None) => notes.push(format!("{} voice clip(s) have no script and no speech model is here to hear them: not dubbed", spans.len())),
                (false, Some(ear)) => {
                    let lang = job.source_language.clone().unwrap_or_else(|| source_language(job, &l));
                    let mut heard = Vec::new();
                    for (i, span) in spans.iter().enumerate() {
                        status(prog, format!("Transcribing voice clip {} of {} (no script)", i + 1, spans.len()));
                        heard.extend(transcribe(job, ear, plan, *span, Some(&lang), prog)?.0);
                    }
                    let added = lines::join_runs(heard, &lang, Some(' '));
                    notes.push(format!(
                        "{} voice clip(s) without a script were transcribed into {} line(s); check their source text in the plan",
                        spans.len(),
                        added.len()
                    ));
                    l.extend(added);
                    l = lines::slot(l, job.range.0, job.range.1);
                }
            }
        }
        return Ok((l, *o, notes));
    }
    if job.source.is_some_and(|o| o != Origin::Transcript) {
        return Err(format!("the sequence has no {} lines in the range", job.source.map_or("", Origin::id)));
    }
    // nothing kept: hear the speech now
    let ear =
        ear.ok_or("the sequence has no narration clips, captions or transcripts, and no speech model here to transcribe it (transcript.downloadModel)")?;
    status(prog, "Transcribing the speech");
    if plan.is_empty() {
        notes.push("no voice track was found: the whole mix was transcribed".into());
    }
    let lang = job.source_language.as_deref().and_then(language).map(|l| l.code.clone());
    let (words, heard_lang) = transcribe(job, ear, plan, job.range, lang.as_deref(), prog)?;
    let n = words.len();
    let lang = lang.or(heard_lang).unwrap_or_default();
    let l = lines::slot(lines::join_runs(words, &lang, Some(' ')), job.range.0, job.range.1);
    if l.is_empty() {
        return Err("no speech was heard in the range".into());
    }
    notes.push(format!("the lines were transcribed ({n} words); check the plan's source text"));
    Ok((l, Origin::Transcript, notes))
}

/// The voice clips in the range without a script: enabled clips of the voice tracks (narration
/// and voice-over tracks, tracks with narration clips) whose items are no narration and that no
/// narration line covers. At most 500.
fn unscripted_spans(job: &Job, plan: &SpeechPlan, narrated: &[Line]) -> Vec<(Tick, Tick)> {
    let Some(q) = job.project.sequence(job.seq) else { return Vec::new() };
    let mut out = Vec::new();
    for (k, t) in q.audio_tracks.iter().enumerate() {
        let voice = plan.mute_tracks.contains(&k) || t.items.iter().any(|i| plan.mute_clips.contains(&i.id));
        if !voice || t.muted {
            continue;
        }
        for it in t.items.iter().filter(|i| i.enabled && !job.project.narrations.contains_key(&i.item)) {
            let (a, b) = (it.start.max(job.range.0), it.end().min(job.range.1));
            if b <= a {
                continue;
            }
            let covered = narrated.iter().any(|l| l.start < b && l.end > a);
            if !covered && out.len() < 500 {
                out.push((a, b));
            }
        }
    }
    out.sort();
    out
}

/// The words spoken in `span` of the voice (the speech tracks and clips alone; the whole mix
/// when none is known), in sequence time, and the language the recogniser heard.
fn transcribe(
    job: &Job,
    ear: &dyn Ear,
    plan: &SpeechPlan,
    span: (Tick, Tick),
    language: Option<&str>,
    prog: &filmcraft_export::Progress,
) -> std::result::Result<(Vec<(Tick, Tick, String)>, Option<String>), String> {
    let q = job.project.sequence(job.seq).ok_or("the sequence is gone")?;
    let sr = q.settings.sample_rate.max(1);
    let a = (span.0.to_units_floor(i64::from(sr)), span.1.to_units_floor(i64::from(sr)));
    let mut speech = q.clone();
    if !plan.is_empty() {
        // the voice alone: narration tracks and clips, dialogue tracks
        for (k, t) in speech.audio_tracks.iter_mut().enumerate() {
            let voice = plan.mute_tracks.contains(&k) || plan.remove.contains(&k) || t.items.iter().any(|i| plan.mute_clips.contains(&i.id));
            t.muted = !voice;
            t.solo = false;
        }
    }
    let mut mono: Vec<f32> = Vec::new();
    let stream = filmcraft_render::MixStream::new();
    let mut pos = a.0;
    while pos < a.1 {
        cancelled(prog)?;
        let n = usize::try_from((a.1 - pos).min(i64::from(sr))).map_err(|_| "internal: block size")?;
        let b = filmcraft_render::audio::mix_sequence(&job.project, &speech, pos, n, &job.provider, &stream);
        let (Some(l), Some(r)) = (b.channels.first(), b.channels.get(1).or(b.channels.first())) else { break };
        mono.extend(l.iter().zip(r).map(|(x, y)| (x + y) * 0.5));
        pos += n as i64;
    }
    let x16 = dub_audio::resample(&mono, sr, filmcraft_speech::SAMPLE_RATE);
    drop(mono);
    let whisper = language.and_then(language_whisper);
    let t = ear.transcribe(&x16, whisper.as_deref())?;
    let words = t.words.iter().map(|w| (span.0 + w.start, span.0 + w.end.max(w.start), w.text.trim().to_string())).filter(|w| !w.2.is_empty()).collect();
    let heard = (!t.language.is_empty()).then(|| lines::code_of_tag(&t.language));
    Ok((words, heard))
}

/// The recogniser's code of a pack language (`fil` → `tl`).
fn language_whisper(code: &str) -> Option<String> {
    language(code).and_then(|l| l.whisper.clone())
}

/// The lines' language: the job's `sourceLanguage`, else the lines' own (the most common).
fn source_language(job: &Job, lines: &[Line]) -> String {
    if let Some(l) = &job.source_language {
        return l.clone();
    }
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for l in lines.iter().filter(|l| !l.language.is_empty()) {
        *count.entry(l.language.as_str()).or_default() += 1;
    }
    count.into_iter().max_by_key(|(_, n)| *n).map(|(l, _)| l.to_string()).unwrap_or_default()
}

/// A reviewed plan's translations into `code`, by line (a line whose source text changed since
/// is translated again).
fn planned(plan: Option<&Value>, code: &str, lines: &[Line]) -> Vec<Option<String>> {
    let mut out = vec![None; lines.len()];
    let Some(langs) = plan.and_then(|p| p.get("languages")).and_then(Value::as_array) else { return out };
    let Some(l) = langs.iter().find(|l| l["code"].as_str() == Some(code)) else { return out };
    for pl in l["lines"].as_array().into_iter().flatten().take(MAX_LINES) {
        let (Some(i), Some(src), Some(text)) = (pl["index"].as_u64(), pl["source"].as_str(), pl["text"].as_str()) else { continue };
        let Some(line) = usize::try_from(i).ok().and_then(|i| lines.get(i)) else { continue };
        if line.text == src
            && text.chars().any(char::is_alphanumeric)
            && let Some(slot) = out.get_mut(line.index)
        {
            *slot = Some(tdub::clean(text));
        }
    }
    out
}

/// Every language's translation of every line (`None`: none came), and per language what went
/// wrong.
fn translate_all(
    job: &Job,
    lines: &[Line],
    source: &str,
    prog: &filmcraft_export::Progress,
) -> std::result::Result<Vec<(Vec<Option<String>>, Vec<String>)>, String> {
    let source_name = language(source).map_or_else(|| source.to_string(), |l| l.name.clone());
    let mut out = Vec::new();
    for (k, lang) in job.languages.iter().enumerate() {
        cancelled(prog)?;
        let mut warnings = Vec::new();
        let mut got = planned(job.plan.as_ref(), &lang.code, lines);
        if lang.code == source {
            for (g, l) in got.iter_mut().zip(lines) {
                *g = Some(tdub::clean(&l.text));
            }
            out.push((got, warnings));
            continue;
        }
        let todo: Vec<usize> = (0..lines.len()).filter(|i| got.get(*i).is_some_and(Option::is_none)).collect();
        if !todo.is_empty() {
            match &job.translator {
                None => warnings.push("no translator here: the lines were not translated (AutoCut's host installs one; Ollama)".into()),
                Some(t) => {
                    status(prog, format!("Translating into {} ({}/{})", lang.name, k + 1, job.languages.len()));
                    let asks: Vec<Ask> = todo
                        .iter()
                        .filter_map(|i| lines.get(*i))
                        .map(|l| Ask { text: l.text.clone(), max_chars: l.budget_chars(lang.rate), previous: None })
                        .collect();
                    let req = Request { source, source_name: &source_name, target: lang, lines: &asks, glossary: &job.glossary, title: &job.title };
                    let name = lang.name.clone();
                    match t.translate(&req, &mut |m| status(prog, format!("{name}: {m}"))) {
                        Ok(v) => {
                            for (i, tr) in todo.iter().zip(v) {
                                if let Some(slot) = got.get_mut(*i) {
                                    *slot = tr.map(|t| tdub::clean(&t)).filter(|t| t.chars().any(char::is_alphanumeric));
                                }
                            }
                        }
                        Err(e) => warnings.push(format!("translation failed: {e}")),
                    }
                }
            }
        }
        let missing = got.iter().filter(|g| g.is_none()).count();
        if missing > 0 {
            warnings.push(format!("{missing} line(s) have no translation and are left out"));
        }
        dub_audio::advance(prog, lines.len() as u64);
        out.push((got, warnings));
    }
    Ok(out)
}

/// The video's title (and description) in every dubbed language, keyed by the code YouTube
/// takes: `localizations.json`, for `youtube.localize`. Nothing without a translator or a title.
fn localize(job: &Job, source: &str, prog: &filmcraft_export::Progress) -> BTreeMap<String, (String, String)> {
    let mut out = BTreeMap::new();
    let Some(t) = &job.translator else { return out };
    if job.kind != Kind::Make || job.title.trim().is_empty() {
        return out;
    }
    let source_name = language(source).map_or_else(|| source.to_string(), |l| l.name.clone());
    for lang in job.languages.iter().filter(|l| l.code != source) {
        if prog.cancel.load(Ordering::Relaxed) {
            break;
        }
        status(prog, format!("Translating the title into {}", lang.name));
        let mut asks = vec![Ask { text: job.title.clone(), max_chars: 90, previous: None }];
        if let Some(d) = &job.description {
            asks.push(Ask { text: d.clone(), max_chars: MAX_DESCRIPTION_CHARS, previous: None });
        }
        let req = Request { source, source_name: &source_name, target: lang, lines: &asks, glossary: &job.glossary, title: &job.title };
        let Ok(got) = t.translate(&req, &mut |_| {}) else { continue };
        let title = got.first().cloned().flatten().map(|x| x.chars().filter(|c| !c.is_control()).take(100).collect::<String>());
        let desc = got.get(1).cloned().flatten().unwrap_or_default();
        if let Some(title) = title.filter(|x| !x.trim().is_empty()) {
            out.insert(lang.youtube.clone(), (title, desc.chars().take(MAX_DESCRIPTION_CHARS).collect()));
        }
    }
    out
}

/// The plan of one language: each line, its budget and translation, and whether it should fit
/// at the language's speaking rate.
fn plan_language(lang: &Language, lines: &[Line], got: &[Option<String>], warnings: &[String], source: &str, engine_choice: Option<&str>) -> Value {
    let rows: Vec<Value> = lines
        .iter()
        .zip(got)
        .map(|(l, t)| {
            let text = t.clone().unwrap_or_default();
            let chars = tdub::spoken_chars(&text);
            let est = chars as f64 / lang.rate.max(1.0);
            json!({
                "index": l.index,
                "start": round3(l.start.seconds()),
                "end": round3(l.end.seconds()),
                "slot": round3((l.slot_end - l.start).seconds()),
                "budgetSeconds": round3(l.budget_seconds()),
                "budgetChars": l.budget_chars(lang.rate),
                "source": l.text,
                "text": t,
                "chars": chars,
                "estimatedSeconds": round3(est),
                "fits": t.is_some() && est <= l.budget_seconds() * dub_audio::MAX_STRETCH,
                "delivery": l.delivery,
            })
        })
        .collect();
    let tight = rows.iter().filter(|r| r["fits"] == json!(false) && !r["text"].is_null()).count();
    let mut warnings = warnings.to_vec();
    if tight > 0 {
        warnings.push(format!("{tight} line(s) look longer than their slot at a narrator's pace: they will be asked for again, shorter, then sped up"));
    }
    if !lang.speakable() {
        warnings.push(format!("no engine here speaks {}: subtitles only", lang.name));
    }
    json!({
        "code": lang.code,
        "name": lang.name,
        "youtube": lang.youtube,
        "original": lang.code == source,
        "engines": lang.engines.iter().map(|e| e.id()).collect::<Vec<_>>(),
        "engine": engine_choice,
        "lines": rows,
        "warnings": warnings,
    })
}

fn round3(x: f64) -> Value {
    if x.is_finite() { json!((x * 1000.0).round() / 1000.0) } else { Value::Null }
}

fn line_json(l: &Line) -> Value {
    json!({"index": l.index, "start": round3(l.start.seconds()), "end": round3(l.end.seconds()), "slotEnd": round3(l.slot_end.seconds()), "text": l.text, "language": l.language, "delivery": l.delivery, "clip": l.clip})
}

fn run(job: Job, prog: &filmcraft_export::Progress) -> std::result::Result<Value, String> {
    let q = job.project.sequence(job.seq).ok_or("the sequence is gone")?;
    let ear = job.ear.clone().or_else(|| real_ear(job.models_dir.as_deref()));
    let plan = dub_audio::speech_plan(&job.project, q, &job.dialogue);
    status(prog, "Reading the lines");
    let (lines, origin, mut notes) = gather(&job, ear.as_deref(), &plan, prog)?;
    let source = source_language(&job, &lines);
    let mut glossary = job.glossary.clone();
    for n in lines::names_in(&lines) {
        if !glossary.iter().any(|(g, _)| g.eq_ignore_ascii_case(&n)) && glossary.len() < lines::MAX_GLOSSARY {
            glossary.push((n.clone(), n));
        }
    }
    let job = Job { glossary, ..job };
    let n = lines.len() as u64;
    let langs = job.languages.len() as u64;
    prog.total.store(n.saturating_mul(langs).saturating_mul(if job.kind == Kind::Make { 2 } else { 1 }).saturating_add(4), Ordering::Relaxed);
    let translations = translate_all(&job, &lines, &source, prog)?;
    // the title (and description) too, then the model's memory is freed for the voices
    let localized = localize(&job, &source, prog);
    if let Some(t) = &job.translator {
        t.release();
    }
    let source_json = json!({"origin": origin.id(), "language": source, "lines": lines.len(), "notes": notes});
    if job.kind == Kind::Plan {
        let plan_langs: Vec<Value> = job
            .languages
            .iter()
            .zip(&translations)
            .map(|(l, (got, w))| plan_language(l, &lines, got, w, &source, job.engines.get(&l.code).map(String::as_str)))
            .collect();
        let warnings: usize = plan_langs.iter().map(|l| l["warnings"].as_array().map_or(0, Vec::len)).sum();
        let mut v = json!({
            "plan": 1,
            "sequence": {"id": job.seq.0, "name": job.seq_name},
            "range": {"from": round3(job.range.0.seconds()), "to": round3(job.range.1.seconds())},
            "source": source_json,
            "sourceLines": lines.iter().map(line_json).collect::<Vec<_>>(),
            "glossary": job.glossary.iter().map(|(k, w)| json!({"term": k, "spelling": w})).collect::<Vec<_>>(),
            "translator": job.translator.as_ref().map(|t| t.id()),
            "languages": plan_langs,
            "summary": format!("{} lines in {} languages planned; {warnings} warning(s)", lines.len(), job.languages.len()),
        });
        if let Some(out) = &job.out {
            std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
            let path = out.join("plan.json");
            let text = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
            filmcraft_format::atomic_write(&path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
            v["path"] = json!(path.to_string_lossy());
        }
        return Ok(v);
    }
    make(job, lines, source, source_json, translations, localized, plan, ear, &mut notes, prog)
}

// ------------------------------------------------------------------------------------- voicing

/// One line as voiced.
#[derive(Clone, Debug, Default)]
struct Voiced {
    index: usize,
    text: String,
    samples: Vec<f32>,
    rate: u32,
    takes: u32,
    heard: Option<String>,
    cer: Option<f64>,
    similarity: Option<f64>,
    passed: bool,
    shortened: u32,
    error: Option<String>,
}

/// Seed of reading `attempt` of line `index`.
fn seed(index: usize, attempt: u32) -> u64 {
    1u64.wrapping_add((index as u64).wrapping_mul(7919)).wrapping_add(u64::from(attempt).wrapping_mul(104_729))
}

/// The checks a reading goes through.
struct Checks<'a> {
    ear: Option<&'a dyn Ear>,
    gate: Option<&'a dyn filmcraft_tts::heard::VoiceMatch>,
    /// The recogniser's language, and the threshold (none: reported only).
    hear_as: Option<String>,
    max_cer: Option<f64>,
    takes: u32,
}

/// Read `text` until a reading passes the checks (at most `takes` readings), the best kept.
fn read_checked(sp: &dyn Speak, text: &str, lang: &Language, index: usize, c: &Checks<'_>) -> Voiced {
    let mut best: Option<(f64, Voiced)> = None;
    let mut last_err = None;
    let code = tdub::model_code(&lang.code);
    for attempt in 0..c.takes.max(1) {
        let a = match sp.speak(text, &code, seed(index, attempt)) {
            Ok(a) if !a.is_empty() => a,
            Ok(_) => {
                last_err = Some("the voice said nothing".to_string());
                continue;
            }
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };
        let rate = sp.rate().max(1);
        let heard = match (c.ear, &c.hear_as) {
            (Some(e), Some(l)) => e.hear(&a, rate, l).ok(),
            _ => None,
        };
        let cer = heard.as_deref().map(|h| filmcraft_tts::heard::score(text, h).cer);
        let secs = a.len() as f64 / f64::from(rate);
        let similarity = c.gate.filter(|_| secs >= MIN_GATE_SECONDS).and_then(|g| g.similarity(&a, rate).ok()).filter(|s| s.is_finite());
        let text_ok = match (cer, c.max_cer) {
            (Some(x), Some(m)) => x <= m,
            _ => true,
        };
        let voice_ok = similarity.is_none_or(|s| s >= crate::narration::MIN_VOICE_SIMILARITY);
        let passed = text_ok && voice_ok;
        let badness = if c.max_cer.is_some() { cer.unwrap_or(0.0).min(2.0) } else { 0.0 }
            + similarity.filter(|_| !voice_ok).map_or(0.0, |s| 0.5 + crate::narration::MIN_VOICE_SIMILARITY - s)
            + similarity.map_or(0.0, |s| (1.0 - s).max(0.0) * 0.1);
        let v = Voiced { index, text: text.to_string(), samples: a, rate, takes: attempt + 1, heard, cer, similarity, passed, ..Default::default() };
        if best.as_ref().is_none_or(|(b, _)| badness < *b) {
            best = Some((badness, v));
        }
        if passed {
            break;
        }
    }
    match best {
        Some((_, mut v)) => {
            v.takes = v.takes.max(1);
            v
        }
        None => Voiced { index, text: text.to_string(), error: last_err.or(Some("not read".into())), ..Default::default() },
    }
}

/// A line placed on the voice track.
#[derive(Clone, Debug)]
struct Placed {
    voiced: Voiced,
    /// Where it starts and how long it is, seconds from the range's start.
    at: f64,
    seconds: f64,
    stretch: f64,
    late: f64,
    cut: bool,
}

#[allow(clippy::too_many_arguments)]
fn make(
    job: Job,
    lines: Vec<Line>,
    source: String,
    source_json: Value,
    translations: Vec<(Vec<Option<String>>, Vec<String>)>,
    localized: BTreeMap<String, (String, String)>,
    plan: SpeechPlan,
    ear: Option<Arc<dyn Ear>>,
    notes: &mut Vec<String>,
    prog: &filmcraft_export::Progress,
) -> std::result::Result<Value, String> {
    let out = job.out.clone().ok_or("no output folder")?;
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let q = job.project.sequence(job.seq).ok_or("the sequence is gone")?;
    let sr = q.settings.sample_rate.clamp(8_000, 192_000);
    let range = (job.range.0.to_units_floor(i64::from(sr)), job.range.1.to_units_floor(i64::from(sr)));
    let total = usize::try_from(range.1 - range.0).map_err(|_| "the range is empty")?;
    let isolation = if plan.remove.is_empty() { None } else { crate::voice_fx::model().filter(|m| m.neural()) };
    let bed = dub_audio::make_bed(&job.project, q, range, &plan, &job.provider, isolation, &|| prog.cancel.load(Ordering::Relaxed), &mut |m| status(prog, m))?;
    dub_audio::advance(prog, 4);
    // a voice whose files are gone was measured as silence: the original mix's loudness is then
    // the bed's alone, too quiet a target
    let missing = dub_audio::voice_files_missing(&job.project, q, &plan);
    let target = match job.loudness {
        Some(l) => l,
        None if missing > 0 => MISSING_VOICE_LUFS,
        None => bed.original_lufs,
    };
    if missing > 0 {
        let hint = if job.loudness.is_none() { " (give `loudness`: the published video's)" } else { "" };
        notes.push(format!(
            "{missing} voice clip(s) have no file on disk, so the original mix was measured without them: the dubs are mixed to {target:.1} LUFS{hint}"
        ));
    }
    // each engine's readings are compared with the recording it reads after: VoxCPM's with the
    // voice's sample, IndicF5's with its Malayalam reference clip
    let gates = Gates {
        vox: job.gate.clone().or_else(|| real_gate(job.models_dir.as_deref(), &job.voice, Engine::VoxCpm)),
        f5: job.gate.clone().or_else(|| real_gate(job.models_dir.as_deref(), &job.voice, Engine::IndicF5)),
    };
    let voices: Arc<dyn Voices> = match &job.voices {
        Some(v) => v.clone(),
        None => real_voices(job.models_dir.clone())?,
    };
    let vox = vox_prompt(&job, ear.as_deref())?;
    let mut manifest_langs: Vec<Value> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut all_warnings: Vec<String> = Vec::new();
    // the languages read by IndicF5 first, then VoxCPM's: each model loads once
    let mut order: Vec<usize> = (0..job.languages.len()).collect();
    order.sort_by_key(|k| job.languages.get(*k).and_then(|l| l.engines.first().copied()).map_or(2, |e| usize::from(e == Engine::VoxCpm)));
    let mut results: Vec<Option<Value>> = vec![None; job.languages.len()];
    for k in order {
        cancelled(prog)?;
        let (Some(lang), Some((got, tw))) = (job.languages.get(k).copied(), translations.get(k)) else { continue };
        let srt_path = out.join(format!("{}.srt", lang.code));
        let audio_path = out.join(format!("{}.{}", lang.code, job.format));
        let mut warnings = tw.clone();
        if lang.code == source && !job.original {
            // the video's own language: its subtitles only
            // a narration whose speech runs past the next one's start ends its subtitle there
            let cues: Vec<(Tick, Tick, String)> = lines
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    let next = lines.get(i + 1).map_or(job.range.1, |n| n.start).max(l.start);
                    (l.start - job.range.0, l.end.min(next).max(l.start) - job.range.0, l.text.clone())
                })
                .collect();
            filmcraft_format::atomic_write(&srt_path, lines::srt(&cues).as_bytes()).map_err(|e| format!("{}: {e}", srt_path.display()))?;
            files.push(file_name(&srt_path));
            results[k] = Some(
                json!({"code": lang.code, "name": lang.name, "youtube": lang.youtube, "original": true, "srt": file_name(&srt_path), "note": "the video's own language: no dub, its subtitles only (`original: true` voices it too)"}),
            );
            continue;
        }
        if !lang.speakable() {
            warnings.push(format!("no engine here speaks {}", lang.name));
        }
        let speakable = lang.speakable() && got.iter().any(Option::is_some);
        let voiced =
            if speakable { voice_language(&job, lang, &lines, got, voices.as_ref(), &vox, ear.as_deref(), &gates, sr, prog)? } else { LangVoice::default() };
        warnings.extend(voiced.warnings.iter().cloned());
        // the voice track and the subtitles
        let mut track = vec![0f32; total];
        let mut cues: Vec<(Tick, Tick, String)> = Vec::new();
        for p in &voiced.placed {
            let at = (p.at * f64::from(sr)).round().max(0.0) as usize;
            for (i, v) in p.voiced.samples.iter().enumerate() {
                if let Some(d) = track.get_mut(at + i) {
                    *d += v;
                }
            }
            let s = Tick::from_seconds_f64(p.at);
            cues.push((s, s + Tick::from_seconds_f64(p.seconds), p.voiced.text.clone()));
        }
        filmcraft_format::atomic_write(&srt_path, lines::srt(&cues).as_bytes()).map_err(|e| format!("{}: {e}", srt_path.display()))?;
        files.push(file_name(&srt_path));
        let mut entry = json!({
            "code": lang.code,
            "name": lang.name,
            "native": lang.native,
            "youtube": lang.youtube,
            "srt": file_name(&srt_path),
            "warnings": warnings,
        });
        if speakable && !voiced.placed.is_empty() {
            status(prog, format!("Mixing {}", lang.name));
            let (mixed, m) = dub_audio::mix(&bed, &track, target);
            drop(track);
            let bytes = dub_audio::write_audio(&audio_path, &mixed, sr)?;
            files.push(file_name(&audio_path));
            let checks = checks_json(lang, &voiced, ear.as_deref());
            entry["file"] = json!(file_name(&audio_path));
            entry["bytes"] = json!(bytes);
            entry["seconds"] = round3(total as f64 / f64::from(sr));
            entry["samples"] = json!(total);
            entry["lufs"] = round3(m.lufs);
            entry["truePeakDbtp"] = round3(m.true_peak);
            entry["voiceGainDb"] = round3(m.voice_gain_db);
            entry["engine"] = json!(voiced.engine.map(Engine::id));
            entry["similarityTo"] = json!(match voiced.engine {
                Some(Engine::IndicF5) => "the voice's Malayalam reference (IndicF5 reads after it)",
                _ => "the voice's sample",
            });
            entry["voice"] = json!(voiced.describe);
            entry["engineChoice"] = voiced.choice.clone();
            entry["checks"] = checks;
            entry["lines"] = Value::Array(voiced.placed.iter().map(|p| placed_json(p, &lines)).collect());
        }
        for w in entry["warnings"].as_array().into_iter().flatten() {
            if let Some(w) = w.as_str() {
                all_warnings.push(format!("{}: {w}", lang.code));
            }
        }
        results[k] = Some(entry);
    }
    manifest_langs.extend(results.into_iter().flatten());
    let made = crate::media_date::rfc3339(web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0));
    let dubbed = manifest_langs.iter().filter(|l| l.get("file").is_some()).count();
    let summary = format!("{dubbed} dub track(s) and {} subtitle file(s) in {}; {} warning(s)", manifest_langs.len(), out.display(), all_warnings.len());
    notes.extend(bed.notes.iter().cloned());
    let mut manifest = json!({
        "manifest": 1,
        "made": made,
        "by": "AutoCut dub pack (dub.make)",
        "sequence": {"id": job.seq.0, "name": job.seq_name},
        "title": job.title,
        "range": {"from": round3(job.range.0.seconds()), "to": round3(job.range.1.seconds())},
        "seconds": round3(total as f64 / f64::from(sr)),
        "samples": total,
        "sampleRate": sr,
        "format": job.format,
        "voice": job.voice,
        "voxPrompt": vox.id(),
        "translator": job.translator.as_ref().map(|t| t.id()),
        "source": source_json,
        "bed": {"originalLufs": round3(bed.original_lufs), "speechLufs": round3(bed.speech_lufs), "targetLufs": round3(target), "voiceFilesMissing": missing, "notes": bed.notes},
        "check": if job.check { "strict" } else { "off" },
        "takes": job.takes,
        "maxStretch": job.max_stretch,
        "glossary": job.glossary.iter().map(|(k, w)| json!({"term": k, "spelling": w})).collect::<Vec<_>>(),
        "languages": manifest_langs,
        "warnings": all_warnings,
        "notes": notes,
        "summary": summary,
    });
    if !localized.is_empty() {
        let loc: serde_json::Map<String, Value> = localized.iter().map(|(k, (t, d))| (k.clone(), json!({"title": t, "description": d}))).collect();
        let path = out.join("localizations.json");
        let text = serde_json::to_string_pretty(&Value::Object(loc)).map_err(|e| e.to_string())?;
        filmcraft_format::atomic_write(&path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        files.push("localizations.json".into());
        manifest["localizations"] = json!("localizations.json");
    }
    let readme = readme(&manifest);
    let readme_path = out.join("README.txt");
    filmcraft_format::atomic_write(&readme_path, readme.as_bytes()).map_err(|e| format!("{}: {e}", readme_path.display()))?;
    files.push("README.txt".into());
    files.push("manifest.json".into());
    manifest["files"] = json!(files);
    let path = out.join("manifest.json");
    let text = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
    filmcraft_format::atomic_write(&path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    manifest["path"] = json!(path.to_string_lossy());
    Ok(manifest)
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

fn placed_json(p: &Placed, lines: &[Line]) -> Value {
    let l = lines.get(p.voiced.index);
    json!({
        "index": p.voiced.index,
        "source": l.map(|l| l.text.clone()),
        "text": p.voiced.text,
        "start": l.map(|l| round3(l.start.seconds())),
        "at": round3(p.at),
        "seconds": round3(p.seconds),
        "budget": l.map(|l| round3(l.budget_seconds())),
        "stretch": round3(p.stretch),
        "late": round3(p.late),
        "cut": p.cut,
        "shortened": p.voiced.shortened,
        "takes": p.voiced.takes,
        "heard": p.voiced.heard,
        "cer": p.voiced.cer.map(round3),
        "similarity": p.voiced.similarity.map(round3),
        "passed": p.voiced.passed,
        "error": p.voiced.error,
    })
}

fn checks_json(lang: &Language, v: &LangVoice, ear: Option<&dyn Ear>) -> Value {
    let read: Vec<&Voiced> = v.placed.iter().map(|p| &p.voiced).collect();
    let mean = |f: &dyn Fn(&Voiced) -> Option<f64>| {
        let xs: Vec<f64> = read.iter().filter_map(|x| f(x)).collect();
        if xs.is_empty() { Value::Null } else { round3(xs.iter().sum::<f64>() / xs.len() as f64) }
    };
    json!({
        "recogniser": lang.whisper.as_deref().and_then(|w| ear.and_then(|e| e.model(w))),
        "maxCer": lang.max_cer,
        "retakes": lang.max_cer.is_some(),
        "lines": read.len(),
        "passed": read.iter().filter(|x| x.passed).count(),
        "unclear": read.iter().filter(|x| !x.passed).map(|x| x.index).collect::<Vec<_>>(),
        "meanCer": mean(&|x| x.cer),
        "meanSimilarity": mean(&|x| x.similarity),
        "minSimilarity": crate::narration::MIN_VOICE_SIMILARITY,
        "retaken": read.iter().filter(|x| x.takes > 1).count(),
        "shortened": read.iter().filter(|x| x.shortened > 0).count(),
        "stretched": v.placed.iter().filter(|p| p.stretch > 1.0005).count(),
        "late": v.placed.iter().filter(|p| p.late > 0.05).count(),
    })
}

/// A language's voicing.
#[derive(Default)]
struct LangVoice {
    placed: Vec<Placed>,
    engine: Option<Engine>,
    describe: String,
    choice: Value,
    warnings: Vec<String>,
}

/// What VoxCPM speaks after, from the job's `voxPrompt`.
fn vox_prompt(job: &Job, ear: Option<&dyn Ear>) -> std::result::Result<VoxPrompt, String> {
    Ok(match job.vox_prompt.as_str() {
        "reference" => VoxPrompt::Reference,
        "malayalamReference" => VoxPrompt::MalayalamReference,
        "malayalamContinuation" => VoxPrompt::MalayalamContinuation,
        "continuation" => VoxPrompt::Continuation(sample_words(job, ear)?),
        _ => VoxPrompt::Profile,
    })
}

/// The words of the voice's sample: its profile's transcript, else what the recogniser hears.
fn sample_words(job: &Job, ear: Option<&dyn Ear>) -> std::result::Result<String, String> {
    #[cfg(feature = "neural-voices")]
    {
        let dir = job.models_dir.as_deref().ok_or("no data directory for the voice")?;
        let voices = filmcraft_tts::clone::voices_dir(dir);
        let p = filmcraft_tts::clone::load_profile(&voices, &job.voice).map_err(|e| e.to_string())?;
        let n = p.natural.ok_or("the voice has no sample (a natural clone has one)")?;
        if n.transcript.chars().any(char::is_alphanumeric) {
            return Ok(n.transcript);
        }
        let ear = ear.ok_or("a continuation prompt needs the sample's words and no speech model is here to hear them")?;
        let (x, rate) = filmcraft_tts::wav::read(&voices.join(&n.clip)).map_err(|e| e.to_string())?;
        ear.hear(&x, rate, "en")
    }
    #[cfg(not(feature = "neural-voices"))]
    {
        let _ = (job, ear);
        Err("cloned voices are not available in this build".into())
    }
}

/// The GPU while the guard lives (tests and hosts without a lock folder: none).
fn gpu(prog: &filmcraft_export::Progress, what: &str) -> std::result::Result<Option<filmcraft_locks::Guard>, String> {
    use filmcraft_locks::{LockError, Resource};
    if cfg!(test) || cfg!(target_arch = "wasm32") {
        return Ok(None);
    }
    let mut waiting = |e: &LockError| status(prog, format!("Waiting for the GPU: {e}"));
    match filmcraft_locks::acquire(Resource::Gpu, what, GPU_WAIT, &mut waiting) {
        Ok(g) => Ok(Some(g)),
        Err(e @ LockError::Busy(..)) => Err(format!("{e}; try again when it is free (`filmcraft-cli locks`)")),
        Err(LockError::Io(_)) => Ok(None),
    }
}

/// The engines to try for `lang`: the job's choice, else the language's (both for `auto`).
fn engines_to_try(job: &Job, lang: &Language) -> Vec<Engine> {
    match job.engines.get(&lang.code).map(String::as_str) {
        Some(e) if e != "auto" => Engine::from_id(e).into_iter().filter(|e| lang.engines.contains(e)).collect(),
        _ => lang.engines.clone(),
    }
}

#[allow(clippy::too_many_arguments)]
fn voice_language(
    job: &Job,
    lang: &Language,
    lines: &[Line],
    got: &[Option<String>],
    voices: &dyn Voices,
    vox: &VoxPrompt,
    ear: Option<&dyn Ear>,
    gates: &Gates,
    sr: u32,
    prog: &filmcraft_export::Progress,
) -> std::result::Result<LangVoice, String> {
    let mut lv = LangVoice::default();
    let _gpu = if job.voices.is_some() { None } else { gpu(prog, &format!("AutoCut dub pack ({})", lang.name))? };
    status(prog, format!("Loading the voice for {}", lang.name));
    let mut speakers: Vec<(Engine, Box<dyn Speak>)> = Vec::new();
    for e in engines_to_try(job, lang) {
        match voices.load(&job.voice, e, vox) {
            Ok(sp) => speakers.push((e, sp)),
            Err(err) => lv.warnings.push(format!("{} could not load: {err}", e.name())),
        }
    }
    if speakers.is_empty() {
        lv.warnings.push(format!("no voice for {}: subtitles only", lang.name));
        return Ok(lv);
    }
    let hear_as = if job.check { lang.whisper.clone().filter(|w| ear.is_some_and(|e| e.model(w).is_some())) } else { None };
    if job.check && lang.whisper.is_some() && hear_as.is_none() {
        lv.warnings.push("no recogniser for this language installed: the readings were not heard back".into());
    }
    let checks_for = |e: Engine| Checks {
        ear,
        gate: if job.check { gates.of(e) } else { None },
        hear_as: hear_as.clone(),
        max_cer: lang.max_cer,
        takes: if job.check { job.takes } else { 1 },
    };
    let todo: Vec<(usize, String)> = got.iter().enumerate().filter_map(|(i, t)| t.clone().map(|t| (i, t))).collect();
    // two engines: the first lines read with both, the better kept
    let mut trial: HashMap<usize, Voiced> = HashMap::new();
    if speakers.len() > 1 {
        status(prog, format!("{}: comparing {}", lang.name, speakers.iter().map(|(e, _)| e.name()).collect::<Vec<_>>().join(" and ")));
        let mut scores: Vec<(Engine, f64, Value, Vec<Voiced>)> = Vec::new();
        for (e, sp) in &speakers {
            let mut read = Vec::new();
            for (i, t) in todo.iter().take(ENGINE_TRIAL_LINES) {
                cancelled(prog)?;
                read.push(read_checked(sp.as_ref(), t, lang, *i, &checks_for(*e)));
            }
            let ok: Vec<&Voiced> = read.iter().filter(|v| v.error.is_none()).collect();
            let cer = mean_of(ok.iter().filter_map(|v| v.cer));
            let sim = mean_of(ok.iter().filter_map(|v| v.similarity));
            let failed = read.len() - ok.len();
            let score = cer.unwrap_or(0.0) + sim.map_or(0.0, |s| (1.0 - s).max(0.0)) + failed as f64;
            scores.push((
                *e,
                score,
                json!({"engine": e.id(), "meanCer": cer.map(round3), "meanSimilarity": sim.map(round3), "failed": failed, "score": round3(score)}),
                read,
            ));
        }
        scores.sort_by(|a, b| a.1.total_cmp(&b.1));
        lv.choice = json!({"lines": ENGINE_TRIAL_LINES.min(todo.len()), "tried": scores.iter().map(|s| s.2.clone()).collect::<Vec<_>>()});
        if let Some((best, _, _, read)) = scores.into_iter().next() {
            speakers.retain(|(e, _)| *e == best);
            for v in read {
                trial.insert(v.index, v);
            }
        }
    }
    let Some((engine, sp)) = speakers.into_iter().next() else { return Ok(lv) };
    let checks = checks_for(engine);
    lv.engine = Some(engine);
    lv.describe = sp.describe();
    let gap = dub_lines_gap();
    let mut prev_end = 0.0f64;
    for (i, text) in todo {
        cancelled(prog)?;
        let Some(line) = lines.get(i) else { continue };
        status(prog, format!("{}: line {} of {}", lang.name, i + 1, lines.len()));
        let budget = line.budget_seconds();
        let mut v = trial.remove(&i).unwrap_or_else(|| read_checked(sp.as_ref(), &text, lang, i, &checks));
        // too long: a shorter translation, at most twice
        let mut shortened = 0;
        while v.error.is_none() && secs_of(&v) > budget + 0.02 && shortened < MAX_SHORTER {
            let Some(t) = &job.translator else { break };
            let have = tdub::spoken_chars(&v.text).max(1) as f64;
            let max_chars = ((have * budget / secs_of(&v)) * 0.92).floor().max(4.0) as usize;
            let ask = [Ask { text: line.text.clone(), max_chars, previous: Some(v.text.clone()) }];
            let src_name = language(&line.language).map_or_else(|| line.language.clone(), |l| l.name.clone());
            let req = Request { source: &line.language, source_name: &src_name, target: lang, lines: &ask, glossary: &job.glossary, title: &job.title };
            let shorter = t.translate(&req, &mut |_| {}).ok().and_then(|r| r.into_iter().next().flatten()).map(|s| tdub::clean(&s));
            shortened += 1;
            match shorter {
                Some(s) if s.chars().any(char::is_alphanumeric) && tdub::spoken_chars(&s) < tdub::spoken_chars(&v.text) => {
                    let w = read_checked(sp.as_ref(), &s, lang, i, &checks);
                    if w.error.is_none() && secs_of(&w) < secs_of(&v) {
                        v = Voiced { shortened, ..w };
                    }
                }
                _ => {}
            }
        }
        v.shortened = v.shortened.max(if shortened > 0 && v.text != text { shortened } else { 0 });
        if let Some(e) = &v.error {
            lv.warnings.push(format!("line {}: not read: {e}", i + 1));
            continue;
        }
        // at the pack's rate, sped up at its pitch when still too long
        let mut x = dub_audio::resample(&v.samples, v.rate, sr);
        let d = x.len() as f64 / f64::from(sr);
        let mut stretch = 1.0;
        if d > budget + 0.02 {
            stretch = (d / budget).min(job.max_stretch).max(1.0);
            x = dub_audio::stretch(&x, sr, stretch)?;
        }
        let seconds = x.len() as f64 / f64::from(sr);
        let want = (line.start - job.range.0).seconds();
        let at = want.max(if prev_end > 0.0 { prev_end + gap } else { 0.0 });
        let late = (at - want).max(0.0);
        let room = (job.range.1 - job.range.0).seconds() - at;
        let cut = seconds > room + 1e-6;
        if late > 0.05 {
            lv.warnings.push(format!("line {} starts {late:.2} s late: the line before ran long", i + 1));
        }
        if cut {
            lv.warnings.push(format!("line {} runs {:.2} s past the end and is cut there", i + 1, seconds - room));
            x.truncate((room.max(0.0) * f64::from(sr)) as usize);
        }
        prev_end = at + x.len() as f64 / f64::from(sr);
        v.samples = x;
        v.rate = sr;
        lv.placed.push(Placed { seconds: v.samples.len() as f64 / f64::from(sr), voiced: v, at, stretch, late, cut });
        dub_audio::advance(prog, 1);
    }
    let unclear = lv.placed.iter().filter(|p| !p.voiced.passed).count();
    if unclear > 0 {
        lv.warnings.push(format!("{unclear} line(s) never passed the check (the best reading kept; see `lines`)"));
    }
    Ok(lv)
}

fn dub_lines_gap() -> f64 {
    lines::GAP
}

fn secs_of(v: &Voiced) -> f64 {
    v.samples.len() as f64 / f64::from(v.rate.max(1))
}

fn mean_of(xs: impl Iterator<Item = f64>) -> Option<f64> {
    let v: Vec<f64> = xs.filter(|x| x.is_finite()).collect();
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
}

/// README.txt: what is in the pack and the YouTube Studio steps.
fn readme(m: &Value) -> String {
    let title = m["title"].as_str().unwrap_or_default();
    let secs = m["seconds"].as_f64().unwrap_or(0.0);
    let dur = format!("{}:{:02}", (secs / 60.0).floor() as u64, (secs % 60.0).floor() as u64);
    let src = m["source"]["language"].as_str().unwrap_or_default();
    let src_name = language(src).map_or_else(|| src.to_string(), |l| l.name.clone());
    let mut rows = String::new();
    for l in m["languages"].as_array().into_iter().flatten() {
        let name = l["name"].as_str().unwrap_or_default();
        let code = l["code"].as_str().unwrap_or_default();
        let yt = l["youtube"].as_str().unwrap_or_default();
        match l["file"].as_str() {
            Some(f) => rows.push_str(&format!("  {name} ({yt}): {f} + {}\n", l["srt"].as_str().unwrap_or_default())),
            None if l["original"] == json!(true) => {
                rows.push_str(&format!("  {name} ({yt}): the video's own language — {} only\n", l["srt"].as_str().unwrap_or_default()))
            }
            None => rows.push_str(&format!("  {name} ({yt}): subtitles only ({}.srt) — see manifest.json\n", code)),
        }
    }
    format!(
        "Dub pack: {title}\n\
         Made {made} by AutoCut. Length {dur} ({secs:.3} s); the video's language: {src_name}.\n\n\
         Each audio file is one language's whole soundtrack: the cloned voice reading the\n\
         translated voice-over over the video's music and effects, as long as the video and as\n\
         loud as the original mix. Each .srt has the same words as subtitles.\n\n\
         {rows}\n\
         Add the dubs in YouTube Studio on a computer (the YouTube Data API cannot upload\n\
         audio tracks). Multi-language audio is offered to channels with access to YouTube's\n\
         advanced features; each file must be audio only and about as long as the video.\n\
         1. YouTube Studio > Languages (left menu) > the video. Set the video's language to\n\
            {src_name} if it is not set.\n\
         2. Add language > choose the language.\n\
         3. Next to Dub, Add > Select file > the language's audio file above > Publish.\n\
            If YouTube made an automatic dub in that language, delete it first.\n\
         4. Repeat for each language.\n\n\
         Subtitles: in the same row, Subtitles > Add > Upload file > With timing > the .srt;\n\
         or from AutoCut: filmcraft-cli youtube captions <video id> --dir <this folder>\n\
         (once: filmcraft-cli youtube auth --captions).\n\
         Titles and descriptions per language: Languages > Title & description > Add, or\n\
         filmcraft-cli youtube localize <video id> --file localizations.json.\n\n\
         manifest.json lists every line: the source, the translation, where it is said, how\n\
         much it was sped up, what the recogniser heard (character error rate), how like the\n\
         voice it sounds, and every warning. Check it (dub.check) before uploading.\n",
        made = m["made"].as_str().unwrap_or_default(),
    )
}

// ------------------------------------------------------------------------------------- dub.check

fn check_cmd(_: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "dub.check";
    let out = str_p(p, "out").ok_or_else(|| bad(cmd, "`out` is the pack's folder"))?;
    let dir = PathBuf::from(crate::export_tools::expand_home(out));
    let path = dir.join("manifest.json");
    let m = read_json_file(cmd, &path.to_string_lossy())?;
    let want = m["samples"].as_u64().unwrap_or(0);
    let rate = m["sampleRate"].as_u64().and_then(|r| u32::try_from(r).ok()).unwrap_or(48_000).max(1);
    let secs = want as f64 / f64::from(rate);
    let mut problems: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut langs: Vec<Value> = Vec::new();
    for l in m["languages"].as_array().into_iter().flatten().take(MAX_LANGUAGES) {
        let code = l["code"].as_str().unwrap_or("?");
        let mut issues: Vec<String> = Vec::new();
        let mut audio_secs = Value::Null;
        if let Some(f) = l["file"].as_str() {
            let fp = dir.join(safe_name(f));
            match probe_seconds(&fp) {
                Some(d) => {
                    audio_secs = round3(d);
                    if (d - secs).abs() > 0.1 {
                        issues.push(format!("{f} is {d:.3} s; the video is {secs:.3} s"));
                    }
                }
                None => issues.push(format!("{f} is missing or unreadable")),
            }
        }
        let mut cues_n = 0usize;
        if let Some(f) = l["srt"].as_str() {
            let fp = dir.join(safe_name(f));
            match std::fs::read(&fp)
                .map_err(|e| e.to_string())
                .and_then(|b| filmcraft_captions::parse(&b, filmcraft_captions::Format::Srt).map_err(|e| e.to_string()))
            {
                Ok(doc) => {
                    cues_n = doc.cues.len();
                    let mut last = Tick::ZERO;
                    for (i, c) in doc.cues.iter().enumerate() {
                        if c.start < last {
                            issues.push(format!("{f}: subtitle {} overlaps the one before", i + 1));
                        }
                        if c.end.seconds() > secs + 0.05 {
                            issues.push(format!("{f}: subtitle {} ends after the video", i + 1));
                        }
                        last = c.end;
                    }
                }
                Err(e) => issues.push(format!("{f}: {e}")),
            }
        }
        let unclear = l["checks"]["unclear"].as_array().map_or(0, Vec::len);
        if unclear > 0 {
            warnings.push(format!("{code}: {unclear} line(s) never passed the back-check: listen to them (manifest `lines`)"));
        }
        for i in &issues {
            problems.push(format!("{code}: {i}"));
        }
        langs.push(json!({"code": code, "file": l["file"], "seconds": audio_secs, "subtitles": cues_n, "ok": issues.is_empty(), "issues": issues}));
    }
    Ok(
        json!({"out": dir.to_string_lossy(), "seconds": round3(secs), "languages": langs, "ok": problems.is_empty(), "problems": problems, "warnings": warnings}),
    )
}

/// The length of a media file, seconds (none: missing or unreadable).
fn probe_seconds(path: &Path) -> Option<f64> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let src = filmcraft_media::open_path(path, &filmcraft_codecs::openers()).ok()?;
        let d = src.info().duration.seconds();
        d.is_finite().then_some(d)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = path;
        None
    }
}

/// A file name from a manifest, never a path out of the folder.
fn safe_name(f: &str) -> String {
    Path::new(f).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

// ------------------------------------------------------------------------------------- real models

#[cfg(feature = "neural-voices")]
struct ClonedVoices {
    dir: PathBuf,
}

#[cfg(feature = "neural-voices")]
struct ClonedSpeaker(filmcraft_tts::dub::Speaker);

#[cfg(feature = "neural-voices")]
impl Speak for ClonedSpeaker {
    fn rate(&self) -> u32 {
        self.0.rate()
    }
    fn speak(&self, text: &str, language: &str, seed: u64) -> std::result::Result<Vec<f32>, String> {
        self.0.speak(text, language, seed).map_err(|e| e.to_string())
    }
    fn describe(&self) -> String {
        self.0.describe()
    }
}

#[cfg(feature = "neural-voices")]
impl Voices for ClonedVoices {
    fn load(&self, voice: &str, engine: Engine, prompt: &VoxPrompt) -> std::result::Result<Box<dyn Speak>, String> {
        filmcraft_tts::dub::Speaker::load(&self.dir, voice, engine, prompt).map(|s| Box::new(ClonedSpeaker(s)) as Box<dyn Speak>).map_err(|e| match e {
            filmcraft_tts::TtsError::NotInstalled => format!("{} is not downloaded (tts.downloadCloneModel {{\"model\": \"{}\"}})", engine.name(), engine.id()),
            e => e.to_string(),
        })
    }
}

fn real_voices(dir: Option<PathBuf>) -> std::result::Result<Arc<dyn Voices>, String> {
    #[cfg(feature = "neural-voices")]
    {
        let dir = dir.ok_or("no data directory for the voice models")?;
        Ok(Arc::new(ClonedVoices { dir }))
    }
    #[cfg(not(feature = "neural-voices"))]
    {
        let _ = dir;
        Err("cloned voices are not available in this build (built without `neural-voices`)".into())
    }
}

#[cfg(feature = "whisper")]
struct WhisperEar {
    dir: PathBuf,
    loaded: Mutex<Vec<(String, Arc<dyn filmcraft_speech::Transcriber>)>>,
}

#[cfg(feature = "whisper")]
impl WhisperEar {
    fn installed(&self, id: &str) -> bool {
        speech_installed(&self.dir, id)
    }

    fn model_id(&self, language: &str) -> Option<&'static str> {
        if language == "ml" && self.installed(filmcraft_speech::models::MALAYALAM_MODEL) {
            return Some(filmcraft_speech::models::MALAYALAM_MODEL);
        }
        self.installed(filmcraft_speech::models::TURBO_MODEL).then_some(filmcraft_speech::models::TURBO_MODEL)
    }

    fn load(&self, id: &str) -> std::result::Result<Arc<dyn filmcraft_speech::Transcriber>, String> {
        let mut g = lock(&self.loaded);
        if let Some((_, t)) = g.iter().find(|(k, _)| k == id) {
            return Ok(t.clone());
        }
        let t = filmcraft_speech::load_on(&self.dir, id, true).map_err(|e| e.to_string())?;
        g.push((id.to_string(), t.clone()));
        let extra = g.len().saturating_sub(2);
        g.drain(..extra);
        Ok(t)
    }
}

#[cfg(feature = "whisper")]
impl Ear for WhisperEar {
    fn model(&self, language: &str) -> Option<String> {
        self.model_id(language).map(str::to_string)
    }

    fn hear(&self, samples: &[f32], rate: u32, language: &str) -> std::result::Result<String, String> {
        let id = self.model_id(language).ok_or_else(|| format!("no speech model hears `{language}` here"))?;
        let t = self.load(id)?;
        let mut each = |piece: &[f32]| {
            let x16 = filmcraft_audio_dsp::resample::resample_sinc(piece, rate, filmcraft_speech::SAMPLE_RATE);
            t.hear(&x16, language).map_err(|e| filmcraft_tts::TtsError::Model(e.to_string()))
        };
        filmcraft_tts::heard::hear_in_pieces(samples, rate, filmcraft_tts::heard::HEARD_SECONDS, &mut each).map_err(|e| e.to_string())
    }

    fn transcribe(&self, audio: &[f32], language: Option<&str>) -> std::result::Result<filmcraft_project::Transcript, String> {
        let id = self.model_id(language.unwrap_or("en")).ok_or("no speech model to transcribe with (transcript.downloadModel)")?;
        let t = self.load(id)?;
        let opts = filmcraft_speech::Options { language: language.map(str::to_string), diarize: false, ..Default::default() };
        // a model fine-tuned for one language (Malayalam's) reads best without timestamps: the
        // speech is heard chunk by chunk (voice activity, 12 s at most), as transcript.generate does
        let chunked = filmcraft_speech::models::find(id).is_some_and(|m| m.language.is_some()) || language == Some("ml");
        let mut tr = if chunked {
            let silero = filmcraft_speech::vad::load_silero(&self.dir);
            let (segs, _) = filmcraft_speech::vad::speech_segments(audio, silero.as_deref(), &filmcraft_speech::silero::SegmentParams::default());
            let sr = filmcraft_speech::SAMPLE_RATE as usize;
            let chunks = filmcraft_speech::vad::chunks(audio, &segs, 12 * sr, sr / 5);
            t.transcribe_chunks(audio, &chunks, &opts, &mut |_, _| true).map_err(|e| e.to_string())?
        } else {
            t.transcribe(audio, &opts, &mut |_, _| true).map_err(|e| e.to_string())?
        };
        tr.normalize();
        Ok(tr)
    }
}

/// Whisper from the data directory (feature `whisper`), when a model that hears is installed.
fn real_ear(dir: Option<&Path>) -> Option<Arc<dyn Ear>> {
    #[cfg(feature = "whisper")]
    {
        let dir = dir?;
        if !filmcraft_speech::available() {
            return None;
        }
        let ear = WhisperEar { dir: dir.to_path_buf(), loaded: Mutex::new(Vec::new()) };
        (ear.installed(filmcraft_speech::models::TURBO_MODEL) || ear.installed(filmcraft_speech::models::MALAYALAM_MODEL))
            .then(|| Arc::new(ear) as Arc<dyn Ear>)
    }
    #[cfg(not(feature = "whisper"))]
    {
        let _ = dir;
        None
    }
}

#[cfg(all(feature = "whisper", feature = "neural-voices"))]
struct EcapaGate {
    model: Arc<filmcraft_speech::ecapa::Ecapa>,
    reference: Vec<f32>,
    voice: String,
    against: &'static str,
}

#[cfg(all(feature = "whisper", feature = "neural-voices"))]
impl filmcraft_tts::heard::VoiceMatch for EcapaGate {
    fn similarity(&self, samples: &[f32], rate: u32) -> std::result::Result<f64, String> {
        let x16 = filmcraft_audio_dsp::resample::resample_sinc(samples, rate, filmcraft_speech::SAMPLE_RATE);
        let e = self.model.embed(&x16).map_err(|e| e.to_string())?;
        Ok(f64::from(filmcraft_speech::ecapa::cosine(&e, &self.reference)))
    }
    fn id(&self) -> String {
        format!("{} {} ({})", filmcraft_speech::models::ECAPA_MODEL, self.voice, self.against)
    }
}

/// The speaker check of `voice`: ECAPA against the voice's sample, when the model is installed.
fn real_gate(dir: Option<&Path>, voice: &str, engine: Engine) -> Option<Arc<dyn filmcraft_tts::heard::VoiceMatch>> {
    #[cfg(all(feature = "whisper", feature = "neural-voices"))]
    {
        let dir = dir?;
        let model = filmcraft_speech::ecapa::load_cached(dir)?;
        let voices = filmcraft_tts::clone::voices_dir(dir);
        let profile = filmcraft_tts::clone::load_profile(&voices, voice).ok()?;
        let path = match engine {
            Engine::IndicF5 => voices.join(filmcraft_tts::clone::cross_reference(dir, voice).ok()??.clip),
            Engine::VoxCpm => {
                filmcraft_tts::clone::sample_path(&voices, &profile).or_else(|| filmcraft_tts::clone::full_sample_path(&voices, &profile).ok())?
            }
        };
        let (x, rate) = filmcraft_tts::wav::read(&path).ok()?;
        let x16 = filmcraft_audio_dsp::resample::resample_sinc(&x, rate, filmcraft_speech::SAMPLE_RATE);
        let reference = model.embed(&x16).ok()?;
        let against = match engine {
            Engine::IndicF5 => "its Malayalam reference",
            Engine::VoxCpm => "its sample",
        };
        Some(Arc::new(EcapaGate { model, reference, voice: voice.to_string(), against }))
    }
    #[cfg(not(all(feature = "whisper", feature = "neural-voices")))]
    {
        let _ = (dir, voice, engine);
        None
    }
}

/// The speaker check of each engine (see [`real_gate`]).
struct Gates {
    vox: Option<Arc<dyn filmcraft_tts::heard::VoiceMatch>>,
    f5: Option<Arc<dyn filmcraft_tts::heard::VoiceMatch>>,
}

impl Gates {
    fn of(&self, e: Engine) -> Option<&dyn filmcraft_tts::heard::VoiceMatch> {
        match e {
            Engine::VoxCpm => self.vox.as_deref(),
            Engine::IndicF5 => self.f5.as_deref(),
        }
    }
}
