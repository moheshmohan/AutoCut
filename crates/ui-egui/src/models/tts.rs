//! The Text to Speech panel's model: the narration being written (its script, language, voice,
//! vocal pitch, emotion, pace and, for a cloned voice reading Malayalam, how its digits are said
//! and its voice style), the commands the panel runs (`tts.render`, `tts.preview`, `tts.create`,
//! `tts.edit`, `tts.downloadVoices`, `tts.cloneVoice`, `tts.downloadCloneModel`) and the jobs it
//! follows: a synthesis, the natural voices' download, a cloning or its model's download.
//!
//! - **Synthesis** runs as a background job (`tts.render`, [`start`]); when it finishes, the
//!   action waiting for it ([`Pending`]: a preview, a new narration, an edit) runs on the cached
//!   audio ([`poll`]). A preview asks the view to play it ([`Event::Play`]). A Malayalam
//!   narration is heard back by a speech model, and what that strict check found goes on the
//!   status line ([`check_status`]).
//! - **Selection**: a narration clip selected on the timeline loads into the draft
//!   ([`follow_selection`]); Save then regenerates it in place.
//! - **Cloned voices** (`clone:<name>`): made from the speech in the selected clips once the user
//!   named the voice and confirmed it is theirs or that the speaker agreed ([`clone_voice`]), by
//!   the engine chosen (natural VoxCPM, or OpenVoice for the timbre only); a cloning model not yet
//!   downloaded is asked for first, with its size, source and licence ([`CloneModel`]).
//! - **Emotion** (a narration's delivery) and, for a cloned voice reading a Malayalam script, its
//!   voice style ([`style_line`]) and the sampler over the emotion's preset ([`Knob`]).
//! - **Downloads**: the natural voices' one-time download, confirmed first ([`download_voices`]).
//!
//! The draft is UI state (`UiState::tts`, `ui.set {tts: {...}}`), under the serde names it had.

use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use filmcraft_engine::Session;
use filmcraft_project::{ClipId, Delivery, NumberStyle, VocalPitch};
use filmcraft_tts::VoiceInfo;
use filmcraft_tts::styles::Sampler;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The cloning engine of natural clones (VoxCPM: the speaker's timbre, accent and rhythm).
pub const ENGINE_NATURAL: &str = "voxcpm";
/// The cloning engine of timbre-only clones (a Kokoro voice re-voiced by OpenVoice).
pub const ENGINE_TIMBRE: &str = "openvoice";
/// The cloning model OpenVoice clones use.
pub const OPENVOICE_MODEL: &str = "openvoice-v2";
/// The tags Insert tag offers: the voice styles, then `plain` (back to the emotion) and `breath`.
pub fn style_tags() -> impl Iterator<Item = &'static str> {
    filmcraft_tts::styles::STYLES.iter().copied().chain(["plain", "breath"])
}

/// What the panel is writing (UI state, serde so agents can read it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TtsDraft {
    pub text: String,
    pub language: String,
    pub voice: String,
    pub pitch: VocalPitch,
    pub delivery: Delivery,
    pub pace: f64,
    /// How a Malayalam script's digits are said (English words, the default, or Malayalam).
    pub numbers: NumberStyle,
    /// A Malayalam narration's sampler over its emotion's preset (None: the preset's).
    pub temperature: Option<f64>,
    pub emphasis: Option<f64>,
    pub speed: Option<f64>,
    /// …and its pitch range after synthesis (None: the preset's).
    pub expressiveness: Option<f64>,
    pub advanced_open: bool,
    /// The narration clip and item the draft was loaded from (None: a new narration).
    pub loaded_from: Option<(u64, u64)>,
    /// An action waiting for its synthesis job.
    pub pending: Option<Pending>,
    /// The download confirmation is showing.
    pub confirm_download: bool,
    /// The running natural-voice download job.
    pub download_job: Option<u64>,
    /// The "Clone a voice" section is open.
    pub clone_open: bool,
    /// Name for the next cloned voice.
    pub clone_name: String,
    /// The user confirmed it is their voice, or the speaker agreed.
    pub clone_consent: bool,
    /// The running cloning (or cloning-model download) job, and the voice it makes.
    pub clone_job: Option<(u64, Option<String>)>,
    /// How new clones are made: `voxcpm` (natural) or `openvoice` (timbre only).
    pub clone_engine: String,
    /// The VoxCPM release natural clones use.
    pub clone_model: String,
    /// The cloning model's download confirmation is showing.
    pub clone_confirm: bool,
}

/// A command to run when the synthesis job `job` finishes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    pub cmd: String,
    pub params: Value,
    /// Play the preview afterwards.
    pub play: bool,
    pub job: u64,
}

impl Default for TtsDraft {
    fn default() -> Self {
        TtsDraft {
            text: String::new(),
            language: "en-US".into(),
            voice: if natural_installed() { "kokoro-heart".into() } else { filmcraft_tts::default_voice_id().into() },
            pitch: VocalPitch::Default,
            delivery: Delivery::Plain,
            pace: 1.0,
            numbers: NumberStyle::English,
            temperature: None,
            emphasis: None,
            speed: None,
            expressiveness: None,
            advanced_open: true,
            loaded_from: None,
            pending: None,
            confirm_download: false,
            download_job: None,
            clone_open: false,
            clone_name: String::new(),
            clone_consent: false,
            clone_job: None,
            clone_engine: ENGINE_NATURAL.into(),
            clone_model: filmcraft_engine::voice_clone::default_natural_model().into(),
            clone_confirm: false,
        }
    }
}

impl TtsDraft {
    /// The `tts.preview` / `tts.create` / `tts.edit` parameters of the draft.
    pub fn params(&self) -> Value {
        let mut p = json!({"text": self.text, "voice": self.voice, "pitch": self.pitch.id(), "delivery": self.delivery.id(), "pace": self.pace, "numbers": self.numbers.id()});
        // the sampler shapes a Malayalam narration only (English voices refuse it)
        if self.malayalam() {
            for (k, v) in [("temperature", self.temperature), ("emphasis", self.emphasis), ("speed", self.speed), ("expressiveness", self.expressiveness)] {
                p[k] = json!(v);
            }
        }
        p
    }

    /// Hear this voice: a sample sentence in the voice, pitch, emotion and pace chosen.
    pub fn sample_params(&self) -> Value {
        json!({"sample": true, "voice": self.voice, "pitch": self.pitch.id(), "delivery": self.delivery.id(), "pace": self.pace})
    }

    /// Save: regenerate the narration clip the draft was loaded from (`tts.edit`), or add a new
    /// one at the playhead (`tts.create`).
    pub fn save(&self) -> (&'static str, Value) {
        let mut p = self.params();
        match self.editing() {
            Some(c) => {
                p["clip"] = json!(c);
                ("tts.edit", p)
            }
            None => ("tts.create", p),
        }
    }

    /// The narration clip being edited (None: a new narration).
    pub fn editing(&self) -> Option<u64> {
        self.loaded_from.map(|(c, _)| c)
    }

    /// A synthesis is running for an action.
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// The voice is one of the natural voices (which need their download).
    pub fn natural_voice(&self) -> bool {
        filmcraft_tts::catalog::find(&self.voice).is_some()
    }

    /// Preview and Save can say the script: it is valid, the voice can speak (`installed`: the
    /// natural voices are), and no synthesis is running.
    pub fn can_say(&self, installed: bool) -> bool {
        filmcraft_tts::check_text(&self.text).is_ok() && (!self.natural_voice() || installed) && !self.busy()
    }

    /// The script is Malayalam, read by a cloned voice (IndicF5): the voice-style controls apply.
    pub fn malayalam(&self) -> bool {
        self.voice.starts_with(filmcraft_tts::CLONE_PREFIX) && filmcraft_tts::malayalam::detect(&self.text)
    }

    /// The script is Malayalam (its digits can be said in English or Malayalam words).
    pub fn malayalam_script(&self) -> bool {
        filmcraft_tts::malayalam::detect(&self.text)
    }

    /// The sampler as the next reading has it: what is set, over the emotion's preset.
    pub fn sampler(&self) -> Sampler {
        let base = filmcraft_tts::styles::preset(filmcraft_tts::styles::find(self.delivery.id())).unwrap_or(Sampler::PLAIN);
        Sampler {
            temperature: self.temperature.map_or(base.temperature, |v| v as f32),
            emphasis: self.emphasis.map_or(base.emphasis, |v| v as f32),
            speed: self.speed.map_or(base.speed, |v| v as f32),
            expressiveness: self.expressiveness.map_or(base.expressiveness, |v| v as f32),
        }
    }

    /// Something of the sampler is set over the emotion's preset.
    pub fn sampler_set(&self) -> bool {
        self.temperature.is_some() || self.emphasis.is_some() || self.speed.is_some() || self.expressiveness.is_some()
    }

    /// Use the emotion's preset again.
    pub fn reset_sampler(&mut self) {
        (self.temperature, self.emphasis, self.speed, self.expressiveness) = (None, None, None, None);
    }

    /// Insert tag: `[tag] ` at the end of the script, after a space.
    pub fn insert_tag(&mut self, tag: &str) {
        if !self.text.is_empty() && !self.text.ends_with(char::is_whitespace) {
            self.text.push(' ');
        }
        self.text.push_str(&format!("[{tag}] "));
    }

    /// Add pause: `[pause 1s] ` at the end of the script, after a space.
    pub fn add_pause(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with(' ') {
            self.text.push(' ');
        }
        self.text.push_str(filmcraft_tts::script::PAUSE_MARKER);
        self.text.push(' ');
    }

    /// A new narration's draft: the language, voice, pitch, pace and emotion stay, and so does a
    /// running natural-voice download.
    pub fn fresh(&self) -> TtsDraft {
        TtsDraft {
            language: self.language.clone(),
            voice: self.voice.clone(),
            pitch: self.pitch,
            pace: self.pace,
            delivery: self.delivery,
            download_job: self.download_job,
            ..Default::default()
        }
    }

    /// Load a narration (the clip and item it is on) into the draft.
    pub fn load(&mut self, n: filmcraft_project::narration::Narration, clip: u64, item: u64) {
        self.text = n.text;
        self.language = n.language;
        self.voice = n.voice;
        self.pitch = n.pitch;
        self.delivery = n.delivery;
        self.pace = n.pace;
        self.numbers = n.numbers;
        self.temperature = n.temperature;
        self.emphasis = n.emphasis;
        self.speed = n.speed;
        self.expressiveness = n.expressiveness;
        self.loaded_from = Some((clip, item));
    }

    /// New clones are timbre only (OpenVoice).
    pub fn timbre_only(&self) -> bool {
        self.clone_engine == ENGINE_TIMBRE
    }

    /// Make new clones with this engine (`voxcpm` or `openvoice`); the model's confirmation goes.
    pub fn choose_clone_engine(&mut self, engine: &str) {
        self.clone_engine = engine.into();
        self.clone_confirm = false;
    }

    /// Make natural clones with this VoxCPM release; the model's confirmation goes.
    pub fn choose_clone_model(&mut self, id: String) {
        self.clone_model = id;
        self.clone_confirm = false;
    }

    /// The cloning model new clones use.
    pub fn clone_model_id(&self) -> String {
        if self.timbre_only() { OPENVOICE_MODEL.to_string() } else { self.clone_model.clone() }
    }

    /// A clone can start: it is named, the user confirmed the voice is theirs or agreed to, and no
    /// cloning runs.
    pub fn can_clone(&self) -> bool {
        !self.clone_name.trim().is_empty() && self.clone_consent && self.clone_job.is_none()
    }

    /// The `tts.cloneVoice` parameters: a voice named `name` from the speech in `clips`.
    pub fn clone_params(&self, name: &str, clips: &[u64]) -> Value {
        let mut p = json!({"name": name, "consent": true, "clips": clips, "engine": self.clone_engine});
        if !self.timbre_only() {
            p["model"] = json!(self.clone_model);
        }
        p
    }
}

/// The natural voices can speak: this build has them and their package is downloaded (a build
/// without them must not default to a voice it cannot use, even where the files are on disk).
pub fn natural_installed() -> bool {
    natural_installed_in(filmcraft_engine::transcript::models_dir().as_deref())
}

/// [`natural_installed`] with the models in `models`.
pub fn natural_installed_in(models: Option<&std::path::Path>) -> bool {
    filmcraft_tts::NATURAL_VOICES && models.is_some_and(filmcraft_tts::catalog::installed)
}

// ---------------------------------------------------------------------------------------------
// jobs and actions
// ---------------------------------------------------------------------------------------------

/// State of job `id`: `None` while running, else its result.
pub fn job_outcome(session: &Session, id: u64) -> Option<Result<(), String>> {
    let Some(j) = session.jobs.iter().find(|j| j.id == id) else { return Some(Err(tl!("the job disappeared").into())) };
    if !j.progress.finished.load(Ordering::Relaxed) {
        return None;
    }
    Some(match &*j.result.lock().unwrap_or_else(PoisonError::into_inner) {
        Some(Ok(_)) => Ok(()),
        Some(Err(e)) => Err(e.clone()),
        None => Err(tl!("the job stopped").into()),
    })
}

/// `(fraction, status)` of job `id`.
pub fn job_progress(session: &Session, id: u64) -> Option<(f32, String)> {
    session.jobs.iter().find(|j| j.id == id).map(|j| (j.progress.fraction(), j.progress.status.lock().unwrap_or_else(PoisonError::into_inner).clone()))
}

/// Ask a running job to stop.
pub fn cancel_job(session: &Session, id: u64) {
    if let Some(j) = session.jobs.iter().find(|j| j.id == id) {
        j.progress.cancel.store(true, Ordering::Relaxed);
    }
}

/// What the view does after the model ran a command or followed a job.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Say this on the status line.
    Status(String),
    /// The preview is ready: play it, then say [`played`].
    Play {
        /// What the strict check of a Malayalam narration found.
        check: Option<String>,
    },
}

/// What the strict check of a Malayalam narration found, for the status bar (None: English, or
/// nothing to say).
pub fn check_status(r: &Value) -> Option<String> {
    let c = &r["check"];
    match c["status"].as_str()? {
        "clear" => Some(tl!("every sentence heard clearly").into()),
        "unclear" => {
            let n = c["utterances"].as_array().map_or(0, |u| u.iter().filter(|x| x["passed"].as_bool() != Some(true)).count());
            Some(tlf!("{n} sentence(s) not heard clearly after retakes: listen, or read it again with another take", n))
        }
        "skipped" => Some(tlf!("not heard back: {reason}", reason = c["reason"].as_str().unwrap_or(tl!("no Malayalam speech model")))),
        _ => None,
    }
}

/// The view played the preview (or could not: why): the status line, if there is one to say.
pub fn played(result: Result<(), String>, check: Option<String>) -> Option<String> {
    match result {
        Err(e) => Some(e),
        Ok(()) => check.map(|c| tlf!("Preview: {c}", c)),
    }
}

/// Run `cmd` now that its audio is cached: a preview to play, or what was added or updated.
pub fn run_now(session: &mut Session, cmd: &str, params: Value, play: bool) -> Event {
    match session.execute(cmd, params) {
        Ok(r) if play => Event::Play { check: check_status(&r) },
        Ok(r) => {
            let done = match cmd {
                "tts.create" => tlf!("Narration added on {track}", track = r["track"].as_str().unwrap_or(tl!("an audio track"))),
                _ => tl!("Narration updated").into(),
            };
            Event::Status(match check_status(&r) {
                Some(c) => format!("{done} · {c}"),
                None => done,
            })
        }
        Err(e) => Event::Status(e.to_string()),
    }
}

/// Start an action: synthesize in the background (`tts.render`; [`poll`] runs `cmd` when it is
/// done), or run it at once when the audio is cached.
pub fn start(session: &mut Session, d: &mut TtsDraft, cmd: &str, params: Value, play: bool) -> Event {
    let mut render = params.clone();
    if let Some(o) = render.as_object_mut() {
        o.remove("dir");
        o.remove("time");
    }
    match session.execute("tts.render", render) {
        Ok(r) => match r["job"].as_u64() {
            Some(job) => {
                d.pending = Some(Pending { cmd: cmd.to_string(), params, play, job });
                Event::Status(tl!("Synthesizing narration…").into())
            }
            None => run_now(session, cmd, params, play),
        },
        Err(e) => Event::Status(e.to_string()),
    }
}

/// Follow the panel's jobs: run the action waiting for a finished synthesis, and say how a
/// cloning, a cloning model's download or the natural voices' download ended. What happened, in
/// order (a later status line replaces an earlier one).
pub fn poll(session: &mut Session, d: &mut TtsDraft) -> Vec<Event> {
    let mut out = Vec::new();
    if let Some(p) = d.pending.clone() {
        match job_outcome(session, p.job) {
            None => {}
            Some(Ok(())) => {
                d.pending = None;
                out.push(run_now(session, &p.cmd, p.params, p.play));
            }
            Some(Err(e)) => {
                d.pending = None;
                out.push(Event::Status(tlf!("Text to Speech: {e}", e)));
            }
        }
    }
    if let Some((j, voice)) = d.clone_job.clone()
        && let Some(r) = job_outcome(session, j)
    {
        d.clone_job = None;
        out.push(Event::Status(match (r, voice) {
            (Ok(()), Some(v)) => {
                d.voice = v.clone();
                tlf!("Cloned voice ready: {v}", v)
            }
            (Ok(()), None) => tl!("Cloning model installed").into(),
            (Err(e), _) => tlf!("Voice cloning failed: {e}", e),
        }));
    }
    if let Some(j) = d.download_job
        && let Some(r) = job_outcome(session, j)
    {
        d.download_job = None;
        out.push(Event::Status(match r {
            Ok(()) => tl!("Natural voices installed").into(),
            Err(e) => tlf!("Download of the natural voices failed: {e}", e),
        }));
    }
    out
}

/// The selected narration clip and its item, if any.
pub fn selected_narration(session: &Session) -> Option<(ClipId, u64)> {
    let clip = filmcraft_engine::narration::target_clip(session, &Value::Null)?;
    let item = session.active_sequence()?.find_item(clip)?.1.item;
    Some((clip, item.0))
}

/// Load the selected narration clip into the draft when the selection moves to a different one;
/// deselected, the draft keeps its text so it can be saved as a new narration. True when the
/// panel should come forward (a clip loaded for the first time).
pub fn follow_selection(session: &Session, d: &mut TtsDraft) -> bool {
    match selected_narration(session) {
        Some((clip, item)) if d.loaded_from != Some((clip.0, item)) => {
            let first_time = d.editing() != Some(clip.0);
            let Some(n) = session.project.narrations.get(&filmcraft_project::ItemId(item)).cloned() else { return false };
            d.load(n, clip.0, item);
            first_time
        }
        None if d.loaded_from.is_some() => {
            d.loaded_from = None;
            false
        }
        _ => false,
    }
}

/// New: a new narration (the selection clears, so no clip loads back).
pub fn new_narration(session: &mut Session, d: &mut TtsDraft) {
    session.state.selection.clear();
    *d = d.fresh();
}

/// Download the natural voices (`tts.downloadVoices`, a job), confirmed: the status line when it
/// could not start.
pub fn download_voices(session: &mut Session, d: &mut TtsDraft) -> Option<String> {
    d.confirm_download = false;
    match session.execute("tts.downloadVoices", json!({})) {
        Ok(r) => {
            d.download_job = r["job"].as_u64();
            None
        }
        Err(e) => Some(e.to_string()),
    }
}

/// Clone a voice named `name` from the speech in the selected clips (`tts.cloneVoice`, a job):
/// the status line.
pub fn clone_voice(session: &mut Session, d: &mut TtsDraft, name: &str) -> String {
    let clips: Vec<u64> = session.state.selection.iter().map(|c| c.0).collect();
    if clips.is_empty() {
        return tl!("Select a clip with the voice to clone").into();
    }
    match session.execute("tts.cloneVoice", d.clone_params(name, &clips)) {
        Ok(r) => {
            d.clone_job = r["job"].as_u64().map(|j| (j, r["voice"].as_str().map(str::to_string)));
            tlf!("Cloning voice {name}…", name)
        }
        Err(e) => e.to_string(),
    }
}

/// Download cloning model `model` (`tts.downloadCloneModel`, a job), confirmed: the status line
/// when it could not start.
pub fn download_clone_model(session: &mut Session, d: &mut TtsDraft, model: &str) -> Option<String> {
    d.clone_confirm = false;
    match session.execute("tts.downloadCloneModel", json!({"model": model})) {
        Ok(r) => {
            d.clone_job = r["job"].as_u64().map(|j| (j, None));
            None
        }
        Err(e) => Some(e.to_string()),
    }
}

/// Cancel the cloning job (or the cloning model's download).
pub fn cancel_clone_job(session: &Session, d: &TtsDraft) {
    if let Some((id, _)) = d.clone_job {
        cancel_job(session, id);
    }
}

/// Cancel the natural voices' download.
pub fn cancel_download(session: &Session, d: &TtsDraft) {
    if let Some(id) = d.download_job {
        cancel_job(session, id);
    }
}

/// The natural voices' download in progress: `(fraction, status)`.
pub fn download_progress(session: &Session, d: &TtsDraft) -> Option<(f32, String)> {
    d.download_job.and_then(|id| job_progress(session, id))
}

/// The cloning job's progress, and whether it is the cloning model's download.
pub fn clone_progress(session: &Session, d: &TtsDraft) -> Option<(f32, String, bool)> {
    let (id, voice) = d.clone_job.as_ref()?;
    job_progress(session, *id).map(|(f, s)| (f, s, voice.is_none()))
}

// ---------------------------------------------------------------------------------------------
// voices
// ---------------------------------------------------------------------------------------------

/// A cloned voice in the voice menu.
#[derive(Clone, Debug, PartialEq)]
pub struct ClonedVoice {
    pub id: String,
    pub name: String,
    /// How it was made (natural or timbre only, model and quality).
    pub summary: String,
}

/// The cloned voices of a `tts.clonedVoices` list.
pub fn cloned_voices(list: &Value) -> Vec<ClonedVoice> {
    list.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| Some(ClonedVoice { id: v["id"].as_str()?.to_string(), name: v["name"].as_str()?.to_string(), summary: clone_summary(v) }))
                .collect()
        })
        .unwrap_or_default()
}

/// What the voice menu shows for `voice`: a voice's name, a cloned voice's name marked as cloned,
/// else the id.
pub fn voice_name(voices: &[VoiceInfo], cloned: &[ClonedVoice], voice: &str) -> String {
    voices
        .iter()
        .find(|v| v.id == voice)
        .map(|v| v.name.to_string())
        .or_else(|| cloned.iter().find(|c| c.id == voice).map(|c| tlf!("{name} (cloned)", name = c.name)))
        .unwrap_or_else(|| voice.to_string())
}

/// A voice in the menu: its name, marked when it needs the download.
pub fn voice_label(v: &VoiceInfo) -> String {
    if v.engine == "neural" && !v.installed { tlf!("{name} (download)", name = v.name) } else { v.name.to_string() }
}

/// The voices of `language` made by `engine` (`neural` or `basic`).
pub fn voices_of<'a>(voices: &'a [VoiceInfo], language: &'a str, engine: &'a str) -> impl Iterator<Item = &'a VoiceInfo> {
    voices.iter().filter(move |v| v.language == language && v.engine == engine)
}

/// A TTS language's name (its id when it has none).
pub fn language_name(id: &str) -> &str {
    filmcraft_tts::LANGUAGES.iter().find(|(l, _)| *l == id).map_or(id, |(_, n)| crate::i18n::t(n))
}

/// "Natural cloning, faster (VoxCPM1.5)" → "VoxCPM1.5"; a name without parentheses as is.
pub fn short_name(name: &str) -> &str {
    name.rsplit_once('(').and_then(|(_, r)| r.strip_suffix(')')).filter(|s| !s.is_empty()).unwrap_or(name)
}

/// One line on how a cloned voice (`tts.clonedVoices` entry) was made.
pub fn clone_summary(v: &Value) -> String {
    match v["engine"].as_str() {
        Some("voxcpm") => tlf!(
            "Cloned · natural ({model}) · {steps} steps, guidance {cfg}",
            model = v["modelName"].as_str().filter(|s| !s.is_empty()).map(short_name).unwrap_or_else(|| v["model"].as_str().unwrap_or("VoxCPM")),
            steps = v["steps"].as_u64().unwrap_or(10),
            cfg = format!("{:.1}", v["cfg"].as_f64().unwrap_or(2.0))
        ),
        _ => tlf!("Cloned · timbre only (OpenVoice) through {voice}", voice = v["baseVoice"].as_str().unwrap_or(tl!("a natural voice"))),
    }
}

/// `voice` speaks with a delivery: a natural (VoxCPM) cloned voice of `cloned` (`tts.clonedVoices`).
pub fn takes_delivery(cloned: &Value, voice: &str) -> bool {
    cloned.as_array().is_some_and(|a| a.iter().any(|v| v["id"] == voice && v["engine"] == "voxcpm"))
}

/// The voice reads plainly: it takes no emotion (only natural cloned voices, and cloned voices
/// reading Malayalam, do).
pub fn plain_only(cloned: &Value, d: &TtsDraft) -> bool {
    !takes_delivery(cloned, &d.voice) && !d.malayalam()
}

/// The Emotion menu's hint: what the emotion does with this voice.
pub fn delivery_hint(cloned: &Value, d: &TtsDraft) -> &'static str {
    if plain_only(cloned, d) {
        tl!("This voice reads plainly: natural cloned voices speak with an emotion")
    } else if d.malayalam() {
        tl!(
            "How the line is spoken: in Malayalam the voice reads after its own recording of that emotion (its voice style), with the emotion's temperature, emphasis and speed"
        )
    } else {
        tl!("How the line is spoken: warm, excited, amazed…")
    }
}

/// A vocal pitch's name, translated.
pub fn pitch_name(p: VocalPitch) -> &'static str {
    crate::i18n::tr_ctx("vocal pitch", p.label())
}

/// An emotion's name, translated.
pub fn delivery_name(d: Delivery) -> &'static str {
    crate::i18n::tr_ctx("speech emotion", d.label())
}

/// How digits are said, translated.
pub fn numbers_name(n: NumberStyle) -> &'static str {
    crate::i18n::t(n.label())
}

/// The voice styles a cloned voice keeps references for (`tts.clonedVoices` entry's `styles`).
pub fn voice_styles(cloned: &Value, voice: &str) -> Vec<String> {
    cloned
        .as_array()
        .and_then(|a| a.iter().find(|v| v["id"] == voice))
        .and_then(|v| v["styles"].as_array())
        .map(|s| s.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// The voice style line: the references the voice has, and which one the emotion reads after.
pub fn style_line(d: &TtsDraft, have: &[String]) -> String {
    let has = |s: &str| have.iter().any(|h| h == s);
    let reads = filmcraft_tts::styles::resolve(filmcraft_tts::styles::find(d.delivery.id()), &has).unwrap_or("main");
    let refs = if have.is_empty() { tl!("References: main only").to_string() } else { tlf!("References: main, {styles}", styles = have.join(", ")) };
    format!("{refs} · {}", tlf!("{emotion} reads after the {style} one", emotion = delivery_name(d.delivery), style = reads))
}

/// One of the sampler's knobs (a cloned voice reading Malayalam).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Knob {
    Temperature,
    Emphasis,
    Speed,
    Expressiveness,
}

impl Knob {
    pub const ALL: [Knob; 4] = [Knob::Temperature, Knob::Emphasis, Knob::Speed, Knob::Expressiveness];

    /// Its name, translated.
    pub fn name(self) -> &'static str {
        match self {
            // the sampling temperature, not a colour's
            Knob::Temperature => crate::i18n::tr_ctx("sampling", "Temperature"),
            Knob::Emphasis => tl!("Emphasis"),
            Knob::Speed => tl!("Speed"),
            Knob::Expressiveness => tl!("Expressiveness"),
        }
    }

    /// Its automation id.
    pub fn id(self) -> &'static str {
        match self {
            Knob::Temperature => "tts.temperature",
            Knob::Emphasis => "tts.emphasis",
            Knob::Speed => "tts.speed",
            Knob::Expressiveness => "tts.expressiveness",
        }
    }

    /// Its range.
    pub fn range(self) -> (f64, f64) {
        match self {
            Knob::Temperature => filmcraft_project::narration::TEMPERATURE,
            Knob::Emphasis => filmcraft_project::narration::EMPHASIS,
            Knob::Speed => filmcraft_project::narration::SPEED,
            Knob::Expressiveness => filmcraft_project::narration::EXPRESSIVENESS,
        }
    }

    /// What it does.
    pub fn hint(self) -> &'static str {
        match self {
            Knob::Temperature => tl!("How free the reading is: lower is steadier and flatter, higher livelier and riskier (1 is the model's own)"),
            Knob::Emphasis => tl!("How closely the voice follows the words and its style reference (guidance; 2 is the model's own)"),
            Knob::Speed => tl!("Speaking speed on top of the pace (1 is the natural rate)"),
            Knob::Expressiveness => tl!(
                "The pitch range after the voice reads it: above 1 livelier (questions rise, stressed syllables lift), below 1 flatter (1 leaves the reading as it is)"
            ),
        }
    }

    /// Its label: its name, marked when it is the emotion's preset.
    pub fn label(self, d: &TtsDraft) -> String {
        if self.value(d).is_some() { self.name().to_string() } else { tlf!("{name} (emotion's preset)", name = self.name()) }
    }

    /// Its value in the draft (None: the emotion's preset).
    pub fn value(self, d: &TtsDraft) -> Option<f64> {
        match self {
            Knob::Temperature => d.temperature,
            Knob::Emphasis => d.emphasis,
            Knob::Speed => d.speed,
            Knob::Expressiveness => d.expressiveness,
        }
    }

    /// What the next reading uses: the value set, else the emotion's preset.
    pub fn now(self, d: &TtsDraft) -> f64 {
        let s = d.sampler();
        f64::from(match self {
            Knob::Temperature => s.temperature,
            Knob::Emphasis => s.emphasis,
            Knob::Speed => s.speed,
            Knob::Expressiveness => s.expressiveness,
        })
    }

    /// The user moved its slider from `now` to `v`: a value of its own (the slider also snaps a
    /// preset's f32 to its grid, which is no change).
    pub fn moved(self, d: &mut TtsDraft, now: f64, v: f64) {
        if (v - now).abs() <= 1e-4 || !v.is_finite() {
            return;
        }
        let (lo, hi) = self.range();
        let v = v.clamp(lo.min(hi), hi.max(lo));
        match self {
            Knob::Temperature => d.temperature = Some(v),
            Knob::Emphasis => d.emphasis = Some(v),
            Knob::Speed => d.speed = Some(v),
            Knob::Expressiveness => d.expressiveness = Some(v),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// downloads
// ---------------------------------------------------------------------------------------------

/// `bytes` as MB, or GB from 1000 MB.
pub fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb >= 1000.0 { format!("{:.2} GB", mb / 1000.0) } else { format!("{mb:.0} MB") }
}

/// A cloning model (`tts.clonedVoices`' `models` entry).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CloneModel {
    pub id: String,
    pub name: String,
    pub description: String,
    pub engine: String,
    pub installed: bool,
    pub size: u64,
    pub source: String,
    pub license: String,
}

impl CloneModel {
    fn of(m: &Value) -> Self {
        let s = |k: &str| m[k].as_str().unwrap_or_default().to_string();
        CloneModel {
            id: s("id"),
            name: s("name"),
            description: s("description"),
            engine: s("engine"),
            installed: m["installed"].as_bool().unwrap_or(false),
            size: m["size"].as_u64().unwrap_or(0),
            source: s("source"),
            license: s("license"),
        }
    }

    /// The menu's text: its name, marked when it needs the download.
    pub fn label(&self) -> String {
        if self.installed { self.name.clone() } else { tlf!("{name} (download)", name = self.name) }
    }

    /// Its download, asked: "Download VoxCPM2? 1.20 GB, once." and where it comes from.
    pub fn ask(&self) -> (String, String) {
        let name = if self.name.is_empty() { tl!("the cloning model") } else { short_name(&self.name) };
        (
            tlf!("Download {name}? {size}, once.", name, size = size_text(self.size)),
            tlf!("From {source}. Licence: {license}. Every file is checked against a pinned SHA-256.", source = self.source, license = self.license),
        )
    }
}

/// The cloning models of `models_json`: the one with `id` (empty when unknown).
pub fn clone_model(models: &Value, id: &str) -> CloneModel {
    models.as_array().and_then(|a| a.iter().find(|m| m["id"] == id)).map(CloneModel::of).unwrap_or_default()
}

/// The natural (VoxCPM) cloning models, for the model menu.
pub fn natural_models(models: &Value) -> Vec<CloneModel> {
    models.as_array().into_iter().flatten().filter(|m| m["engine"] == ENGINE_NATURAL).map(CloneModel::of).collect()
}

/// What the clone button says: working, clone, or the model's download first.
pub fn clone_button(d: &TtsDraft, model: &CloneModel) -> String {
    match (d.clone_job.is_some(), model.installed) {
        (true, _) => tl!("Working…").to_string(),
        (false, true) => tl!("Clone from selected clip").to_string(),
        (false, false) => tlf!("Download cloning model ({size})…", size = size_text(model.size)),
    }
}

/// The natural voices' download, asked: "Download the natural voices? 337 MB, once." and where
/// they come from.
pub fn voices_download_ask() -> (String, String) {
    (
        tlf!("Download the natural voices? {mb} MB, once.", mb = format!("{:.0}", filmcraft_tts::catalog::size() as f64 / 1e6)),
        tlf!(
            "From {source} and github.com/cmusphinx/cmudict (pronunciations). Licence: {license}. Every file is checked against a pinned SHA-256.",
            source = filmcraft_tts::catalog::SOURCE,
            license = filmcraft_tts::catalog::LICENSE
        ),
    )
}

/// The natural voices' download button.
pub fn voices_download_button() -> String {
    tlf!("Download natural voices ({mb} MB)…", mb = format!("{:.0}", filmcraft_tts::catalog::size() as f64 / 1e6))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn ml() -> TtsDraft {
        TtsDraft {
            text: "ഇത് കൊള്ളാം!".into(), voice: "clone:me".into(), delivery: Delivery::Excited, temperature: Some(0.8), ..TtsDraft::default()
        }
    }

    #[test]
    fn the_voice_style_controls_shape_malayalam_only() {
        let ml = ml();
        assert!(ml.malayalam() && ml.malayalam_script());
        let p = ml.params();
        assert_eq!((p["temperature"].as_f64(), &p["emphasis"], &p["speed"]), (Some(0.8), &json!(null), &json!(null)), "null: the preset");
        // the sliders show what the next reading uses: the set value over the emotion's preset
        let s = ml.sampler();
        let excited = filmcraft_tts::styles::preset(Some("excited")).unwrap();
        assert_eq!((s.temperature, s.emphasis, s.speed), (0.8, excited.emphasis, excited.speed));
        assert_eq!(TtsDraft { delivery: Delivery::Plain, temperature: None, ..ml.clone() }.sampler(), Sampler::PLAIN);
        // English, or a voice that is not cloned: no sampler params (English refuses them)
        for d in [TtsDraft { text: "Hello.".into(), ..ml.clone() }, TtsDraft { voice: "kokoro-heart".into(), ..ml.clone() }] {
            assert!(!d.malayalam());
            assert!(d.params().get("temperature").is_none());
        }
        // the draft is serde (agents read and set it)
        let v = serde_json::to_value(&ml).unwrap();
        assert_eq!(v["temperature"], json!(0.8));
        assert_eq!(serde_json::from_value::<TtsDraft>(v).unwrap(), ml);
    }

    #[test]
    fn the_strict_check_is_said_in_the_status_bar() {
        assert_eq!(check_status(&json!({})), None, "English: nothing");
        assert_eq!(check_status(&json!({"check": {"status": "off"}})), None);
        assert_eq!(check_status(&json!({"check": {"status": "clear"}})).as_deref(), Some("every sentence heard clearly"));
        let unclear = json!({"check": {"status": "unclear", "utterances": [{"passed": true}, {"passed": false}]}});
        assert!(check_status(&unclear).is_some_and(|s| s.starts_with("1 sentence")));
        assert!(check_status(&json!({"check": {"status": "skipped", "reason": "no model"}})).is_some_and(|s| s.contains("no model")));
        assert_eq!(check_status(&json!({"check": {"status": "skipped"}})).as_deref(), Some("not heard back: no Malayalam speech model"));
        assert_eq!(check_status(&json!({"check": {"status": 3}})), None);
        // after the preview played: the check; when it could not play: why
        assert_eq!(played(Ok(()), Some("every sentence heard clearly".into())).as_deref(), Some("Preview: every sentence heard clearly"));
        assert_eq!(played(Ok(()), None), None);
        assert_eq!(played(Err("no audio output".into()), Some("x".into())).as_deref(), Some("no audio output"));
    }

    /// Save edits the narration loaded, or adds a new one; New keeps the voice settings.
    #[test]
    fn save_new_and_the_script_helpers() {
        let mut d =
            TtsDraft { text: "Hello".into(), loaded_from: Some((7, 9)), pace: 1.2, delivery: Delivery::Warm, download_job: Some(3), ..Default::default() };
        let (cmd, p) = d.save();
        assert_eq!((cmd, p["clip"].as_u64(), p["text"].as_str()), ("tts.edit", Some(7), Some("Hello")));
        let fresh = d.fresh();
        assert_eq!((fresh.text.as_str(), fresh.loaded_from, fresh.pace, fresh.delivery, fresh.download_job), ("", None, 1.2, Delivery::Warm, Some(3)));
        assert_eq!(fresh.save().0, "tts.create");
        d.add_pause();
        assert_eq!(d.text, format!("Hello {} ", filmcraft_tts::script::PAUSE_MARKER));
        let mut d = TtsDraft { text: "ശരി.".into(), ..Default::default() };
        d.insert_tag("calm");
        d.insert_tag("breath");
        assert_eq!(d.text, "ശരി. [calm] [breath] ");
        let s = d.sample_params();
        assert_eq!((s["sample"].as_bool(), s["voice"].as_str()), (Some(true), Some(d.voice.as_str())));
        assert!(style_tags().any(|t| t == "plain") && style_tags().any(|t| t == "excited"));
    }

    #[test]
    fn preview_and_save_need_a_script_a_voice_and_no_synthesis() {
        let mut d = TtsDraft { voice: filmcraft_tts::default_voice_id().into(), ..Default::default() };
        assert!(!d.can_say(false), "an empty script");
        d.text = "Hello there.".into();
        assert!(d.can_say(false));
        d.pending = Some(Pending { cmd: "tts.preview".into(), params: json!({}), play: true, job: 1 });
        assert!(d.busy() && !d.can_say(true));
        d.pending = None;
        d.voice = "kokoro-heart".into();
        assert!(d.natural_voice());
        assert!(!d.can_say(false) && d.can_say(true), "a natural voice needs its download");
    }

    /// The sampler's knobs: a moved slider sets a value of its own (clamped), a snap is no change,
    /// and the preset comes back.
    #[test]
    fn the_knobs_set_values_over_the_preset() {
        let mut d = ml();
        d.temperature = None;
        let now = Knob::Temperature.now(&d);
        assert_eq!(Knob::Temperature.label(&d), "Temperature (emotion's preset)");
        Knob::Temperature.moved(&mut d, now, now + 0.00001);
        assert_eq!(d.temperature, None, "a snap to the grid is no change");
        Knob::Temperature.moved(&mut d, now, f64::NAN);
        assert_eq!(d.temperature, None, "a hostile value is no change");
        Knob::Temperature.moved(&mut d, now, 0.5);
        assert_eq!((d.temperature, Knob::Temperature.label(&d)), (Some(0.5), "Temperature".to_string()));
        let (_, hi) = Knob::Expressiveness.range();
        Knob::Expressiveness.moved(&mut d, 1.0, 1e9);
        assert_eq!(d.expressiveness, Some(hi), "clamped to the range");
        assert!(d.sampler_set());
        d.reset_sampler();
        assert!(!d.sampler_set());
        assert_eq!(Knob::ALL.map(Knob::id), ["tts.temperature", "tts.emphasis", "tts.speed", "tts.expressiveness"]);
    }

    #[test]
    fn cloned_voices_and_their_summaries() {
        let list = json!([
            {"id": "clone:me", "name": "Me", "engine": "voxcpm", "modelName": "Natural cloning, faster (VoxCPM1.5)", "steps": 10, "cfg": 2.0, "styles": ["excited", 3]},
            {"id": "clone:fast", "name": "Fast", "engine": "openvoice", "baseVoice": "kokoro-heart"},
            {"name": "no id"},
            "hostile",
        ]);
        let cloned = cloned_voices(&list);
        assert_eq!(cloned.len(), 2);
        assert_eq!(cloned[0].summary, "Cloned · natural (VoxCPM1.5) · 10 steps, guidance 2.0");
        assert_eq!(cloned[1].summary, "Cloned · timbre only (OpenVoice) through kokoro-heart");
        assert_eq!(clone_summary(&json!({})), "Cloned · timbre only (OpenVoice) through a natural voice");
        assert_eq!(voice_name(&[], &cloned, "clone:me"), "Me (cloned)");
        assert_eq!(voice_name(&[], &cloned, "unknown-voice"), "unknown-voice");
        assert!(takes_delivery(&list, "clone:me") && !takes_delivery(&list, "clone:fast"));
        assert_eq!(voice_styles(&list, "clone:me"), ["excited"]);
        assert!(voice_styles(&list, "clone:fast").is_empty());
        assert_eq!((short_name("Natural (VoxCPM2)"), short_name("Plain"), short_name("Odd ()")), ("VoxCPM2", "Plain", "Odd ()"));
        // the emotion: a basic voice reads plainly, a natural clone takes it, Malayalam reads after a style
        let basic = TtsDraft { voice: filmcraft_tts::default_voice_id().into(), ..Default::default() };
        assert!(plain_only(&list, &basic) && delivery_hint(&list, &basic).starts_with("This voice reads plainly"));
        let clone = TtsDraft { voice: "clone:me".into(), text: "Hello.".into(), ..Default::default() };
        assert!(!plain_only(&list, &clone) && delivery_hint(&list, &clone).ends_with("amazed…"));
        let mut d = ml();
        assert!(delivery_hint(&list, &d).contains("in Malayalam"));
        assert_eq!(style_line(&d, &[]), "References: main only · Excited reads after the main one");
        assert_eq!(style_line(&d, &["excited".into()]), "References: main, excited · Excited reads after the excited one");
        d.delivery = Delivery::Amazed;
        assert_eq!(style_line(&d, &["excited".into()]), "References: main, excited · Amazed reads after the excited one", "the nearest style");
        assert_eq!(
            (pitch_name(VocalPitch::ExtraLow), delivery_name(Delivery::Calm), numbers_name(NumberStyle::Malayalam)),
            ("Extra low", "Calm", "Malayalam words")
        );
        assert_eq!(language_name("en-US"), "English (United States)");
        assert_eq!(language_name("xx-YY"), "xx-YY");
    }

    #[test]
    fn cloning_models_are_asked_for_first() {
        let models = json!([
            {"id": "openvoice-v2", "engine": "openvoice", "name": "OpenVoice", "installed": true, "size": 200_000_000},
            {"id": "voxcpm-2", "engine": "voxcpm", "name": "Natural cloning (VoxCPM2)", "installed": false, "size": 1_500_000_000u64, "source": "huggingface.co/openbmb/VoxCPM2", "license": "Apache-2.0"},
            {"id": "voxcpm-1.5", "engine": "voxcpm", "name": "Natural cloning, faster (VoxCPM1.5)", "installed": true, "size": 800_000_000},
        ]);
        let mut d = TtsDraft { clone_model: "voxcpm-2".into(), clone_confirm: true, ..Default::default() };
        assert_eq!(natural_models(&models).iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["voxcpm-2", "voxcpm-1.5"]);
        let m = clone_model(&models, &d.clone_model_id());
        assert_eq!(m.label(), "Natural cloning (VoxCPM2) (download)");
        assert_eq!(
            m.ask(),
            (
                "Download VoxCPM2? 1.50 GB, once.".to_string(),
                "From huggingface.co/openbmb/VoxCPM2. Licence: Apache-2.0. Every file is checked against a pinned SHA-256.".to_string()
            )
        );
        assert_eq!(clone_button(&d, &m), "Download cloning model (1.50 GB)…");
        assert_eq!(clone_model(&models, "missing"), CloneModel::default());
        assert_eq!(CloneModel::default().ask().0, "Download the cloning model? 0 MB, once.");
        // the timbre-only engine has its own model, and choosing it drops the confirmation
        d.choose_clone_engine(ENGINE_TIMBRE);
        assert!(d.timbre_only() && !d.clone_confirm);
        assert_eq!(d.clone_model_id(), OPENVOICE_MODEL);
        assert_eq!(clone_button(&d, &clone_model(&models, &d.clone_model_id())), "Clone from selected clip");
        d.choose_clone_model("voxcpm-1.5".into());
        assert_eq!(d.clone_model, "voxcpm-1.5");
        // a clone needs a name and consent, and one at a time
        assert!(!d.can_clone());
        d.clone_name = " Me ".into();
        d.clone_consent = true;
        assert!(d.can_clone());
        assert_eq!(d.clone_params("Me", &[4, 5]), json!({"name": "Me", "consent": true, "clips": [4, 5], "engine": "openvoice"}));
        d.choose_clone_engine(ENGINE_NATURAL);
        assert_eq!(d.clone_params("Me", &[4])["model"], "voxcpm-1.5");
        d.clone_job = Some((1, None));
        assert!(!d.can_clone());
        assert_eq!(clone_button(&d, &m), "Working…");
        assert_eq!((size_text(337_000_000), size_text(2_340_000_000)), ("337 MB".to_string(), "2.34 GB".to_string()));
        assert!(voices_download_ask().0.ends_with("MB, once.") && voices_download_button().ends_with("MB)…"));
    }

    fn job(s: &mut Session, id: u64, finished: bool, result: Option<Result<filmcraft_export::Report, String>>) -> Arc<filmcraft_export::Progress> {
        let progress = Arc::new(filmcraft_export::Progress::default());
        progress.finished.store(finished, Ordering::Relaxed);
        s.jobs.push(filmcraft_engine::Job { id, label: "tts".into(), progress: progress.clone(), result: Arc::new(Mutex::new(result)) });
        progress
    }

    /// The panel's jobs, followed: each says how it ended once; one still running waits.
    #[test]
    fn jobs_are_followed_to_their_end() {
        let mut s = Session::default();
        job(&mut s, 1, true, Some(Err("the voice model stopped".into())));
        job(&mut s, 2, true, Some(Ok(filmcraft_export::Report::default())));
        let running = job(&mut s, 3, false, None);
        let mut d = TtsDraft {
            pending: Some(Pending { cmd: "tts.preview".into(), params: json!({}), play: true, job: 1 }),
            clone_job: Some((2, Some("clone:me".into()))),
            download_job: Some(42),
            ..Default::default()
        };
        let events = poll(&mut s, &mut d);
        assert_eq!(
            events,
            [
                Event::Status("Text to Speech: the voice model stopped".into()),
                Event::Status("Cloned voice ready: clone:me".into()),
                Event::Status("Download of the natural voices failed: the job disappeared".into()),
            ]
        );
        assert_eq!((d.pending.clone(), d.clone_job.clone(), d.download_job, d.voice.as_str()), (None, None, None, "clone:me"));
        assert!(poll(&mut s, &mut d).is_empty(), "said once");
        // a model download that ended, a download still running (and cancelled)
        d.clone_job = Some((2, None));
        d.download_job = Some(3);
        assert_eq!(poll(&mut s, &mut d), [Event::Status("Cloning model installed".into())]);
        assert_eq!(d.download_job, Some(3));
        running.total.store(4, Ordering::Relaxed);
        running.done.store(1, Ordering::Relaxed);
        *running.status.lock().unwrap() = "downloading".into();
        assert_eq!(download_progress(&s, &d), Some((0.25, "downloading".to_string())));
        cancel_download(&s, &d);
        assert!(running.cancel.load(Ordering::Relaxed));
        d.clone_job = Some((3, None));
        assert_eq!(clone_progress(&s, &d), Some((0.25, "downloading".to_string(), true)));
        running.finished.store(true, Ordering::Relaxed);
        assert_eq!(job_outcome(&s, 3), Some(Err("the job stopped".into())));
        // a synthesis whose action fails says the command's error
        job(&mut s, 5, true, Some(Ok(filmcraft_export::Report::default())));
        d.clone_job = None;
        d.download_job = None;
        d.pending = Some(Pending { cmd: "tts.edit".into(), params: json!({"clip": 999}), play: false, job: 5 });
        let events = poll(&mut s, &mut d);
        assert!(matches!(events.as_slice(), [Event::Status(_)]), "{events:?}");
        assert!(d.pending.is_none());
    }

    #[test]
    fn selection_loads_narrations_and_new_clears_it() {
        let mut s = Session::default();
        let mut d = TtsDraft { loaded_from: Some((1, 2)), text: "kept".into(), ..Default::default() };
        assert!(!follow_selection(&s, &mut d));
        assert_eq!((d.loaded_from, d.text.as_str()), (None, "kept"), "deselected: the text stays for a new narration");
        assert!(selected_narration(&s).is_none());
        s.state.selection.push(ClipId(5));
        new_narration(&mut s, &mut d);
        assert!(s.state.selection.is_empty() && d.text.is_empty());
        assert_eq!(clone_voice(&mut s, &mut d, "Me"), "Select a clip with the voice to clone");
        assert!(d.clone_job.is_none());
    }
}
