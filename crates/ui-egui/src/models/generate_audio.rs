//! The Generate Audio panel's model: the sound effect or music bed being made, the commands its
//! buttons run (`audio.generate`, `music.preview`, `music.suggest`, `music.soundfonts`,
//! `music.useSoundfont`, `music.downloadSoundfont`, `music.generateNeural`) and the jobs it
//! follows (a preview rendering, the GeneralUser GS download, a neural generation).
//!
//! Sound effects are synthesized; music is found by feel (a mood and a genre, or one of the
//! styles that fit them, from `music.suggest`), with its energy, length, tempo and key; Preview
//! renders it and the view plays it ([`Event::Play`]); each stem can be muted or rebalanced, or
//! placed on its own track; Add at playhead places exactly what was heard. With the ACE-Step model
//! installed the engine can also be neural ([`GenerateAudioDraft::neural_active`]). The same
//! settings and seed always give the same sound; "New variation" picks another seed.
//!
//! The draft is UI state (`UiState::generate_audio`, `ui.set {generateAudio: {...}}`); what the
//! panel reads from the session is in its `cache`, never serialised.

use std::ops::RangeInclusive;
use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use filmcraft_audio_dsp::music::{Genre, Stem, Style};
use filmcraft_audio_dsp::synth::{Kind, Mood};
use filmcraft_engine::Session;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Keys offered for music and drones.
pub const KEYS: [&str; 12] = ["A", "Bb", "B", "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab"];
/// The procedural soundtrack engine (instant; oscillators or a SoundFont).
pub const ENGINE_PROCEDURAL: &str = "procedural";
/// ACE-Step 1.5 text to music (a background job), when its model is installed.
pub const ENGINE_NEURAL: &str = "neural";
/// Stem level range in the panel, dB.
pub const LEVEL_DB: RangeInclusive<f64> = -24.0..=6.0;
/// The length neural music takes, seconds.
pub const NEURAL_SECONDS: RangeInclusive<f64> = 5.0..=240.0;
/// Styles listed under "Styles that fit".
pub const STYLES_SHOWN: usize = 3;

/// The cue being made (UI state, serde so agents can read and set it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GenerateAudioDraft {
    /// `whoosh`, `impact`, `riser`, `drone` or `music`.
    pub kind: String,
    /// Length, seconds.
    pub seconds: f64,
    /// 0..1 (music: its energy).
    pub intensity: f64,
    /// Music: a mood id (`epic`, `tense`, `uplifting`, `calm`, `happy`, `dark`, `dreamy`,
    /// `energetic`, `sad`).
    pub mood: String,
    /// Music and drones.
    pub key: String,
    /// Music, beats per minute.
    pub bpm: f64,
    /// The variation; `None` until "New variation" picks one (or a preview settles one), then
    /// each cue of a kind gets the next seed.
    pub seed: Option<u64>,
    /// Music: a genre id (`cinematic`, `electronic`, `pop`, `ambient`, `lofi`, `piano`), or ""
    /// for the mood's usual one.
    pub genre: String,
    /// Music: place the four stems on their own tracks instead of the mix.
    pub stems: bool,
    /// Music: each stem's level, dB (drums, bass, melody, pad).
    pub levels: [f64; 4],
    /// Music: muted stems (drums, bass, melody, pad).
    pub muted: [bool; 4],
    /// Music: `procedural`, or `neural` (ACE-Step 1.5, when installed).
    pub engine: String,
    /// Neural music: the description (empty: made from the mood, genre and tempo).
    pub prompt: String,
    /// Instruments ▸ Custom: the `.sf2` file to use.
    pub soundfont_path: String,
    /// The GeneralUser GS licence and download confirmation is showing.
    pub confirm_soundfont: bool,
    /// The running GeneralUser GS download.
    pub soundfont_job: Option<u64>,
    /// The preview being rendered.
    pub preview_job: Option<u64>,
    /// The neural generation running.
    pub neural_job: Option<u64>,
    /// A preview is playing.
    pub previewing: bool,
    /// What the panel read from the session (never serialised).
    #[serde(skip)]
    pub cache: Cache,
}

/// What the panel read from the session (refreshed when stale, [`refresh`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cache {
    /// `music.suggest` for (mood, genre, energy, length).
    pub suggest_key: String,
    pub styles: Vec<StyleRow>,
    /// `music.soundfonts`.
    pub fonts: Option<Value>,
    /// Whether the ACE-Step model is installed (and this build runs it).
    pub neural: Option<bool>,
    /// When the playing preview ends.
    pub preview_ends: Option<web_time::Instant>,
}

/// One style that fits the brief.
#[derive(Clone, Debug, PartialEq)]
pub struct StyleRow {
    pub mood: String,
    pub genre: String,
    pub bpm: f64,
    pub energy: f64,
    pub feel: String,
    pub uses: String,
}

impl Default for GenerateAudioDraft {
    fn default() -> Self {
        Self {
            kind: Kind::Whoosh.id().into(),
            seconds: Kind::Whoosh.default_seconds(),
            intensity: 0.7,
            mood: Mood::Epic.id().into(),
            key: "A".into(),
            bpm: 96.0,
            seed: None,
            genre: String::new(),
            stems: false,
            levels: [0.0; 4],
            muted: [false; 4],
            engine: ENGINE_PROCEDURAL.into(),
            prompt: String::new(),
            soundfont_path: String::new(),
            confirm_soundfont: false,
            soundfont_job: None,
            preview_job: None,
            neural_job: None,
            previewing: false,
            cache: Cache::default(),
        }
    }
}

impl GenerateAudioDraft {
    /// The kind of cue (an unknown one, from a hand-edited state, is a whoosh).
    pub fn kind(&self) -> Kind {
        Kind::from_id(&self.kind).unwrap_or(Kind::Whoosh)
    }

    /// The music's mood (an unknown one is epic).
    pub fn mood(&self) -> Mood {
        Mood::from_id(&self.mood).unwrap_or(Mood::Epic)
    }

    /// The music's genre (none: the mood's usual).
    pub fn genre(&self) -> Option<Genre> {
        Genre::ALL.into_iter().find(|g| g.id() == self.genre)
    }

    /// The ACE-Step model is installed here.
    pub fn neural_installed(&self) -> bool {
        self.cache.neural == Some(true)
    }

    /// Add at playhead generates music with ACE-Step (in the background).
    pub fn neural_active(&self) -> bool {
        self.kind() == Kind::Music && self.engine == ENGINE_NEURAL && self.neural_installed()
    }

    /// Another kind of cue: its usual length, and the next variation.
    pub fn choose_kind(&mut self, k: Kind) {
        if k != self.kind() {
            self.kind = k.id().into();
            self.seconds = k.default_seconds();
            self.seed = None;
        }
    }

    /// Another mood: its style's usual tempo and energy (in the genre chosen).
    pub fn choose_mood(&mut self, m: Mood) {
        if m != self.mood() {
            self.mood = m.id().into();
            let s = Style::of(m, self.genre());
            self.bpm = s.bpm.1;
            self.intensity = s.energy;
            self.seed = None;
        }
    }

    /// Another genre: its style's usual tempo; none: the mood's usual genre (nothing else
    /// changes).
    pub fn choose_genre(&mut self, g: Option<Genre>) {
        match g {
            None => self.genre.clear(),
            Some(x) if Some(x) != self.genre() => {
                self.genre = x.id().into();
                let s = Style::of(self.mood(), Some(x));
                self.bpm = s.bpm.1;
                self.seed = None;
            }
            Some(_) => {}
        }
    }

    /// One of the styles that fit: its mood, genre, tempo and energy.
    pub fn choose_style(&mut self, s: &StyleRow) {
        self.mood = s.mood.clone();
        self.genre = s.genre.clone();
        self.bpm = s.bpm;
        self.intensity = s.energy;
        self.seed = None;
    }

    /// Whether style row `i` is the one chosen (the first stands for the mood's usual genre).
    pub fn is_chosen_style(&self, i: usize, s: &StyleRow) -> bool {
        s.mood == self.mood && (self.genre == s.genre || (self.genre.is_empty() && i == 0))
    }

    /// Another variation of the same settings.
    pub fn new_variation(&mut self) {
        self.seed = Some(next_seed(self.seed));
    }

    /// The `audio.generate` parameters (placed at the playhead).
    pub fn params(&self) -> Value {
        let k = self.kind();
        if k == Kind::Music {
            return self.music_params();
        }
        let mut p = json!({"kind": k.id(), "duration": self.seconds.clamp(0.1, k.max_seconds()), "intensity": self.intensity.clamp(0.0, 1.0)});
        if k == Kind::Drone {
            p["key"] = json!(self.key);
        }
        if let Some(seed) = self.seed {
            p["seed"] = json!(seed);
        }
        p
    }

    /// The music's `audio.generate` parameters (`music.preview` takes the same, without stems).
    pub fn music_params(&self) -> Value {
        let mut p = json!({
            "kind": "music",
            "duration": finite(self.seconds, 30.0).clamp(0.1, Kind::Music.max_seconds()),
            "energy": finite(self.intensity, 0.7).clamp(0.0, 1.0),
            "mood": self.mood().id(),
            "key": self.key,
            "bpm": finite(self.bpm, 96.0).clamp(40.0, 200.0),
        });
        if let Some(g) = self.genre() {
            p["genre"] = json!(g.id());
        }
        let mut levels = serde_json::Map::new();
        let mut mute = Vec::new();
        for (i, s) in Stem::ALL.iter().enumerate() {
            if self.muted.get(i).copied().unwrap_or(false) {
                mute.push(json!(s.id()));
            } else if let Some(db) = self.levels.get(i).copied().filter(|d| d.is_finite() && d.abs() > 1e-9) {
                levels.insert(s.id().into(), json!(db.clamp(*LEVEL_DB.start(), *LEVEL_DB.end())));
            }
        }
        if !levels.is_empty() {
            p["levels"] = Value::Object(levels);
        }
        if !mute.is_empty() {
            p["mute"] = json!(mute);
        }
        if self.stems {
            p["stems"] = json!(true);
        }
        if let Some(seed) = self.seed {
            p["seed"] = json!(seed);
        }
        p
    }

    /// The `music.preview` parameters.
    pub fn preview_params(&self) -> Value {
        let mut p = self.music_params();
        if let Some(o) = p.as_object_mut() {
            o.remove("stems");
            o.remove("kind");
        }
        p
    }

    /// The `music.generateNeural` description: the prompt, else made from the mood and genre.
    pub fn neural_prompt(&self) -> String {
        let p = self.prompt.trim();
        if !p.is_empty() {
            return p.to_string();
        }
        let style = Style::of(self.mood(), self.genre());
        format!(
            "{} {} instrumental, {}, {:.0} BPM",
            self.mood().name().to_lowercase(),
            style.genre.name().to_lowercase(),
            style.feel,
            self.bpm.clamp(40.0, 200.0)
        )
    }

    /// The `music.generateNeural` parameters, placed at `at` (ticks).
    pub fn neural_params(&self, at: i64) -> Value {
        let mut p = json!({
            "prompt": self.neural_prompt(),
            "seconds": finite(self.seconds, 30.0).clamp(*NEURAL_SECONDS.start(), *NEURAL_SECONDS.end()),
            "bpm": finite(self.bpm, 96.0).clamp(40.0, 200.0).round(),
            "atTime": at,
        });
        if let Some(seed) = self.seed {
            p["seed"] = json!(seed);
        }
        p
    }
}

/// `x`, or `or` when it is not a number.
pub fn finite(x: f64, or: f64) -> f64 {
    if x.is_finite() { x } else { or }
}

/// A music mood's name, translated.
pub fn mood_name(m: Mood) -> &'static str {
    crate::i18n::t(m.name())
}

/// A music genre's name, translated ("Pop" is also a text animation and a sound effect).
pub fn genre_name(g: Genre) -> &'static str {
    crate::i18n::tr_ctx("music genre", g.name())
}

/// A seed different from `prev`, from the clock (a splitmix step so close times differ widely).
pub fn next_seed(prev: Option<u64>) -> u64 {
    let now = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let mut z = now ^ prev.unwrap_or(0).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (z ^ (z >> 31)) % 1_000_000
}

/// `(fraction, status)` of job `id`.
pub fn job_progress(session: &Session, id: u64) -> Option<(f32, String)> {
    session.jobs.iter().find(|j| j.id == id).map(|j| (j.progress.fraction(), j.progress.status.lock().unwrap_or_else(PoisonError::into_inner).clone()))
}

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

/// Ask a running job to stop.
pub fn cancel_job(session: &Session, id: u64) {
    if let Some(j) = session.jobs.iter().find(|j| j.id == id) {
        j.progress.cancel.store(true, Ordering::Relaxed);
    }
}

/// What the view does after the model followed a job or ran a command.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Say this on the status line.
    Status(String),
    /// The latest preview is ready: play it ([`played`] says what it is), with the preview's
    /// warning.
    Play { what: String, warning: Option<String> },
}

/// Follow the panel's jobs: a preview ready to play, the GeneralUser GS download, a neural
/// generation. What happened, in order (a later status line replaces an earlier one).
pub fn poll_jobs(session: &Session, d: &mut GenerateAudioDraft) -> Vec<Event> {
    let mut out = Vec::new();
    if let Some(job) = d.preview_job
        && let Some(done) = job_outcome(session, job)
    {
        d.preview_job = None;
        match session.music_preview.outcome(job) {
            Some(Ok(p)) => {
                let what = tlf!(
                    "{mood} {genre} · seed {seed} · {instruments}",
                    mood = mood_name(p.track.plan.mood),
                    genre = genre_name(p.track.plan.genre),
                    seed = p.request.seed,
                    instruments = p.track.instruments
                );
                out.push(Event::Play { what, warning: p.warning.clone() });
            }
            Some(Err(e)) => out.push(Event::Status(tlf!("Music preview: {e}", e))),
            None => {
                if let Err(e) = done {
                    out.push(Event::Status(tlf!("Music preview: {e}", e)));
                }
            }
        }
    }
    if let Some(job) = d.soundfont_job
        && let Some(r) = job_outcome(session, job)
    {
        d.soundfont_job = None;
        d.cache.fonts = None;
        out.push(Event::Status(match r {
            Ok(()) => tl!("GeneralUser GS installed: music now plays on it").into(),
            Err(e) => tlf!("GeneralUser GS download failed: {e}", e),
        }));
    }
    if let Some(job) = d.neural_job
        && let Some(r) = job_outcome(session, job)
    {
        d.neural_job = None;
        out.push(Event::Status(match r {
            Ok(()) => tl!("Neural music placed").into(),
            Err(e) => tlf!("Neural music: {e}", e),
        }));
    }
    out
}

/// A playing preview has ended: the Preview button is Preview again.
pub fn end_preview_if_over(d: &mut GenerateAudioDraft) {
    if d.previewing && d.cache.preview_ends.is_some_and(|t| web_time::Instant::now() >= t) {
        d.previewing = false;
        d.cache.preview_ends = None;
    }
}

/// The view tried to play the latest preview (`result`: its length in seconds, or why not): the
/// status line saying what it is.
pub fn played(d: &mut GenerateAudioDraft, result: Result<f64, String>, what: &str, warning: Option<String>) -> String {
    let status = match result {
        Ok(secs) => {
            d.previewing = true;
            let len = std::time::Duration::try_from_secs_f64(if secs.is_finite() { secs.clamp(0.0, 3600.0) } else { 0.0 }).unwrap_or_default();
            d.cache.preview_ends = Some(web_time::Instant::now() + len);
            tlf!("Playing {what}", what)
        }
        Err(e) => {
            d.previewing = false;
            tlf!("Preview ready ({what}) — {e}", what, e)
        }
    };
    match warning {
        Some(w) => format!("{status} · {w}"),
        None => status,
    }
}

/// Preview the music (`music.preview`; the view has stopped what was playing): rendered in the
/// background ([`poll_jobs`] says when it is ready) or ready at once ([`Event::Play`]). The seed
/// it settles on is kept: what is heard is what Add places.
pub fn preview(session: &mut Session, d: &mut GenerateAudioDraft) -> Event {
    d.previewing = false;
    match session.execute("music.preview", d.preview_params()) {
        Ok(r) => {
            if let Some(seed) = r["seed"].as_u64() {
                d.seed = Some(seed);
            }
            match r["job"].as_u64() {
                Some(job) => {
                    d.preview_job = Some(job);
                    Event::Status(tl!("Rendering the music preview…").into())
                }
                None => {
                    let what = tlf!(
                        "{mood} {genre} · seed {seed}",
                        mood = r["taxonomy"]["mood"].as_str().unwrap_or(""),
                        genre = r["taxonomy"]["genre"].as_str().unwrap_or(""),
                        seed = r["seed"]
                    );
                    Event::Play { what, warning: r["warning"].as_str().map(str::to_string) }
                }
            }
        }
        Err(e) => Event::Status(e.to_string()),
    }
}

/// The preview was stopped.
pub fn stop_preview(d: &mut GenerateAudioDraft) {
    d.previewing = false;
    d.cache.preview_ends = None;
}

/// Refresh what the music section shows from the session (cheap: only what is stale).
pub fn refresh(session: &mut Session, d: &mut GenerateAudioDraft) {
    if d.kind() != Kind::Music {
        return;
    }
    let key = format!("{}|{}|{:.2}|{:.1}", d.mood, d.genre, d.intensity, d.seconds);
    if d.cache.suggest_key != key {
        let mut q = json!({"mood": d.mood().id(), "duration": finite(d.seconds, 30.0).clamp(1.0, Kind::Music.max_seconds()), "count": STYLES_SHOWN, "energy": finite(d.intensity, 0.7).clamp(0.0, 1.0)});
        if let Some(g) = d.genre() {
            q["genre"] = json!(g.id());
        }
        let styles = session
            .execute("music.suggest", q)
            .ok()
            .and_then(|r| r["suggestions"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|s| StyleRow {
                mood: s["style"]["mood"].as_str().unwrap_or_default().to_string(),
                genre: s["style"]["genre"].as_str().unwrap_or_default().to_string(),
                bpm: s["style"]["bpm"]["usual"].as_f64().unwrap_or(96.0),
                energy: s["style"]["energy"].as_f64().unwrap_or(0.6),
                feel: s["style"]["feel"].as_str().unwrap_or_default().to_string(),
                uses: s["style"]["useCases"].as_array().map(|u| u.iter().filter_map(Value::as_str).take(3).collect::<Vec<_>>().join(", ")).unwrap_or_default(),
            })
            .collect();
        d.cache.suggest_key = key;
        d.cache.styles = styles;
    }
    if d.cache.fonts.is_none() {
        d.cache.fonts = session.execute("music.soundfonts", json!({})).ok();
    }
    if d.cache.neural.is_none() {
        let installed = filmcraft_engine::music_neural::available()
            && filmcraft_engine::music_neural::models_json().as_array().is_some_and(|m| m.iter().any(|x| x["installed"] == json!(true)));
        d.cache.neural = Some(installed);
    }
}

/// Play the music on `choice` (`auto`, `oscillators`, `generaluser-gs` or a `.sf2` path): the
/// status line.
pub fn use_soundfont(session: &mut Session, d: &mut GenerateAudioDraft, choice: &str) -> String {
    let status = match session.execute("music.useSoundfont", json!({"soundfont": choice})) {
        Ok(r) => tlf!("Music plays on {name}", name = r["active"]["name"].as_str().unwrap_or(tl!("the chosen instruments"))),
        Err(e) => e.to_string(),
    };
    d.cache.fonts = None;
    status
}

/// Download GeneralUser GS, its licence agreed to (a background job [`poll_jobs`] follows): the
/// status line.
pub fn download_soundfont(session: &mut Session, d: &mut GenerateAudioDraft) -> String {
    d.confirm_soundfont = false;
    match session.execute("music.downloadSoundfont", json!({"consent": true})) {
        Ok(r) => {
            d.soundfont_job = r["job"].as_u64();
            if r["job"].is_null() {
                d.cache.fonts = None;
            }
            tl!("Downloading GeneralUser GS…").into()
        }
        Err(e) => e.to_string(),
    }
}

/// Add at playhead: the cue (music: what was previewed, or ACE-Step in the background). The
/// status line.
pub fn add(session: &mut Session, d: &mut GenerateAudioDraft) -> String {
    if d.neural_active() {
        let p = d.neural_params(session.playhead().0);
        return match session.execute("music.generateNeural", p) {
            Ok(r) => {
                d.neural_job = r["job"].as_u64();
                tl!("Generating music with ACE-Step…").into()
            }
            Err(e) => e.to_string(),
        };
    }
    match session.execute("audio.generate", d.params()) {
        Ok(r) => {
            let what = r["path"].as_str().and_then(|p| std::path::Path::new(p).file_stem()).map_or(tl!("the cue").into(), |s| s.to_string_lossy().into_owned());
            let stems = r["stems"].as_array().map_or(0, Vec::len);
            if stems > 0 {
                tlf!("Added {what} as {stems} stems", what, stems)
            } else {
                tlf!("Added {what} on {track}", what, track = r["track"].as_str().unwrap_or(tl!("an audio track")))
            }
        }
        Err(e) => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn params_carry_only_what_the_kind_uses() {
        let d = GenerateAudioDraft::default();
        let p = d.params();
        assert_eq!(p["kind"], "whoosh");
        assert!(p.get("mood").is_none() && p.get("key").is_none() && p.get("seed").is_none());
        let music = GenerateAudioDraft { kind: "music".into(), seconds: 5000.0, bpm: 999.0, seed: Some(7), ..Default::default() };
        let p = music.params();
        assert_eq!((p["mood"].as_str(), p["key"].as_str(), p["seed"].as_u64()), (Some("epic"), Some("A"), Some(7)));
        assert_eq!(p["bpm"], 200.0, "hostile values are clamped");
        assert_eq!(p["duration"], Kind::Music.max_seconds());
        assert!(p.get("genre").is_none() && p.get("levels").is_none() && p.get("mute").is_none() && p.get("stems").is_none());
        // an unknown kind (from a hand-edited state) falls back to a whoosh
        assert_eq!(GenerateAudioDraft { kind: "laser".into(), ..Default::default() }.params()["kind"], "whoosh");
    }

    #[test]
    fn music_params_carry_the_feel_and_the_stem_mix() {
        let d = GenerateAudioDraft {
            kind: "music".into(),
            mood: "calm".into(),
            genre: "piano".into(),
            intensity: f64::NAN,
            levels: [0.0, -6.0, 99.0, 0.0],
            muted: [true, false, false, false],
            stems: true,
            ..Default::default()
        };
        let p = d.params();
        assert_eq!(p["genre"], "piano");
        assert_eq!(p["energy"], 0.7, "a non-number energy falls back");
        assert_eq!(p["mute"], json!(["drums"]));
        assert_eq!(p["levels"], json!({"bass": -6.0, "melody": 6.0}));
        assert_eq!(p["stems"], true);
        let q = d.preview_params();
        assert!(q.get("stems").is_none() && q.get("kind").is_none());
        assert_eq!(q["mute"], json!(["drums"]));
        // an unknown genre or mood (hand-edited) is the mood's usual / epic
        let odd = GenerateAudioDraft { kind: "music".into(), mood: "jazzy".into(), genre: "polka".into(), ..Default::default() };
        assert_eq!(odd.params()["mood"], "epic");
        assert!(odd.params().get("genre").is_none());
        assert!(odd.neural_prompt().contains("epic cinematic"));
        assert_eq!(GenerateAudioDraft { prompt: "  warm synthwave ".into(), ..Default::default() }.neural_prompt(), "warm synthwave");
    }

    #[test]
    fn a_new_variation_differs() {
        let a = next_seed(None);
        assert_ne!(next_seed(Some(a)), a);
        let mut d = GenerateAudioDraft::default();
        d.new_variation();
        assert!(d.seed.is_some_and(|s| s < 1_000_000));
    }

    /// The choices of the music section set what goes with them, and start a new variation.
    #[test]
    fn choices_set_what_goes_with_them() {
        let mut d = GenerateAudioDraft { seed: Some(5), ..Default::default() };
        d.choose_kind(Kind::Drone);
        assert_eq!((d.kind.as_str(), d.seconds, d.seed), ("drone", Kind::Drone.default_seconds(), None));
        d.seed = Some(5);
        d.choose_kind(Kind::Drone);
        assert_eq!(d.seed, Some(5), "the same kind changes nothing");
        d.choose_kind(Kind::Music);
        d.choose_mood(Mood::Calm);
        let calm = Style::of(Mood::Calm, None);
        assert_eq!((d.mood.as_str(), d.bpm, d.intensity), ("calm", calm.bpm.1, calm.energy));
        d.seed = Some(5);
        d.choose_genre(Some(Genre::Piano));
        assert_eq!((d.genre.as_str(), d.bpm, d.seed), ("piano", Style::of(Mood::Calm, Some(Genre::Piano)).bpm.1, None));
        d.seed = Some(5);
        d.choose_genre(None);
        assert_eq!((d.genre.as_str(), d.seed), ("", Some(5)), "the mood's usual genre changes nothing else");
        let row = StyleRow { mood: "dark".into(), genre: "ambient".into(), bpm: 70.0, energy: 0.3, feel: "slow".into(), uses: "thriller".into() };
        d.choose_style(&row);
        assert_eq!((d.mood.as_str(), d.genre.as_str(), d.bpm, d.intensity, d.seed), ("dark", "ambient", 70.0, 0.3, None));
        assert!(d.is_chosen_style(1, &row));
        d.genre.clear();
        assert!(d.is_chosen_style(0, &row) && !d.is_chosen_style(1, &row), "the first row stands for the mood's usual genre");
    }

    #[test]
    fn neural_music_needs_the_model_and_takes_its_own_lengths() {
        let mut d = GenerateAudioDraft { kind: "music".into(), engine: ENGINE_NEURAL.into(), seconds: 1.0, bpm: 120.4, seed: Some(3), ..Default::default() };
        assert!(!d.neural_active(), "not installed");
        d.cache.neural = Some(true);
        assert!(d.neural_active() && d.neural_installed());
        let p = d.neural_params(99);
        assert_eq!((p["seconds"].as_f64(), p["bpm"].as_f64(), p["atTime"].as_i64(), p["seed"].as_u64()), (Some(5.0), Some(120.0), Some(99), Some(3)));
        d.seconds = f64::INFINITY;
        assert_eq!(d.neural_params(0)["seconds"].as_f64(), Some(30.0));
        d.engine = ENGINE_PROCEDURAL.into();
        assert!(!d.neural_active());
    }

    #[test]
    fn a_played_preview_says_what_it_is_and_ends() {
        let mut d = GenerateAudioDraft::default();
        assert_eq!(played(&mut d, Ok(2.0), "Calm Piano", None), "Playing Calm Piano");
        assert!(d.previewing && d.cache.preview_ends.is_some());
        assert_eq!(played(&mut d, Err("no audio output".into()), "Calm Piano", Some("quiet".into())), "Preview ready (Calm Piano) — no audio output · quiet");
        assert!(!d.previewing);
        // a hostile length plays for no time and ends at once
        played(&mut d, Ok(f64::NAN), "x", None);
        end_preview_if_over(&mut d);
        assert!(!d.previewing && d.cache.preview_ends.is_none());
        d.previewing = true;
        stop_preview(&mut d);
        assert!(!d.previewing);
    }

    fn job(s: &mut Session, id: u64, finished: bool, result: Option<Result<filmcraft_export::Report, String>>) -> Arc<filmcraft_export::Progress> {
        let progress = Arc::new(filmcraft_export::Progress::default());
        progress.finished.store(finished, Ordering::Relaxed);
        s.jobs.push(filmcraft_engine::Job { id, label: "music".into(), progress: progress.clone(), result: Arc::new(Mutex::new(result)) });
        progress
    }

    /// The panel's jobs, followed: each says how it ended once; one still running waits.
    #[test]
    fn jobs_are_followed_to_their_end() {
        let mut s = Session::default();
        job(&mut s, 1, true, Some(Err("the renderer stopped".into())));
        job(&mut s, 2, true, Some(Ok(filmcraft_export::Report::default())));
        let running = job(&mut s, 3, false, None);
        let mut d = GenerateAudioDraft { preview_job: Some(1), soundfont_job: Some(2), neural_job: Some(42), ..Default::default() };
        d.cache.fonts = Some(json!({}));
        let events = poll_jobs(&s, &mut d);
        assert_eq!(
            events,
            [
                Event::Status("Music preview: the renderer stopped".into()),
                Event::Status("GeneralUser GS installed: music now plays on it".into()),
                Event::Status("Neural music: the job disappeared".into()),
            ]
        );
        assert_eq!((d.preview_job, d.soundfont_job, d.neural_job, d.cache.fonts.clone()), (None, None, None, None));
        assert!(poll_jobs(&s, &mut d).is_empty(), "said once");
        // a running download waits, and Cancel asks it to stop
        d.soundfont_job = Some(3);
        assert!(poll_jobs(&s, &mut d).is_empty());
        assert_eq!(d.soundfont_job, Some(3));
        running.total.store(4, Ordering::Relaxed);
        running.done.store(2, Ordering::Relaxed);
        *running.status.lock().unwrap() = "downloading".into();
        assert_eq!(job_progress(&s, 3), Some((0.5, "downloading".to_string())));
        cancel_job(&s, 3);
        assert!(running.cancel.load(Ordering::Relaxed));
        assert_eq!(job_outcome(&s, 3), None);
        // finished without a result: stopped
        running.finished.store(true, Ordering::Relaxed);
        assert_eq!(job_outcome(&s, 3), Some(Err("the job stopped".into())));
        assert!(job_progress(&s, 99).is_none());
    }

    #[test]
    fn the_music_section_reads_the_session_only_for_music() {
        let mut s = Session::default();
        let mut d = GenerateAudioDraft::default();
        refresh(&mut s, &mut d);
        assert_eq!(d.cache, Cache::default(), "a whoosh reads nothing");
        d.choose_kind(Kind::Music);
        refresh(&mut s, &mut d);
        assert_eq!(d.cache.suggest_key, format!("epic||0.70|{:.1}", Kind::Music.default_seconds()));
        assert!(d.cache.styles.len() <= STYLES_SHOWN && d.cache.neural.is_some());
        // choosing instruments reads them again
        d.cache.fonts = Some(json!({}));
        use_soundfont(&mut s, &mut d, "oscillators");
        assert!(d.cache.fonts.is_none());
        // no sequence: nothing is added, and the engine says why
        let status = add(&mut s, &mut d);
        assert!(!status.is_empty() && !status.starts_with("Added"), "{status}");
    }
}
