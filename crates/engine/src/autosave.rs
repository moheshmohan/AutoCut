//! Auto-save ring + crash-recovery journal, and the preferences that drive them.
//!
//! **Auto Save** (Premiere behaviour, Preferences ▸ Auto Save): every *interval* minutes, if the
//! project changed since the last auto-save, a copy is written to the `Auto-Save` folder next to the
//! project as `<name>-YYYY-MM-DD_HH-MM-SS.fcproj`, keeping at most *Maximum Project Versions* files.
//! Optionally the project file itself is saved too.
//!
//! **Recovery journal** (FilmCraft addition): while the project has unsaved changes, a snapshot is
//! written to `<data dir>/Recovery/<session>/snapshot.fcproj` shortly after each change (debounced,
//! and at least every *N* seconds while edits keep coming). Each running app holds an OS lock on
//! `<session>/lock`; when the process dies (crash, `kill -9`, power cut) the lock is released, so on
//! the next launch any session directory whose lock can be taken and that holds a snapshot is a
//! recovery candidate ("Recover unsaved changes from <time>?").
//!
//! **Newer saved project.** The journal also records a fingerprint of the project file as the
//! session last opened or saved it ([`JournalMeta::based_on`]). Before a candidate is offered, the
//! file on disk is compared with it ([`check_project_file`]): when the project was saved again after
//! the snapshot (by FilmCraft or another program, e.g. the headless CLI), recovering would replace
//! that newer file with older changes, so the prompt warns and keeps the saved project as the
//! primary choice ([`RecoveryAction`]). The comparison needs no clock; journals without a
//! fingerprint fall back to the file's modification time. Recovery data is never deleted by this.
//!
//! **Threading.** The UI thread only hands the worker an `Arc<Project>` (the immutable snapshot the
//! engine already keeps for undo) — a pointer copy and a channel send. Serialization and all file
//! I/O happen on the worker thread, so neither ever stalls the UI.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use filmcraft_format::autosave as names;
use filmcraft_project::Project;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use web_time::{Instant, SystemTime, UNIX_EPOCH};

use crate::settings;

// ------------------------------------------------------------------ preferences

/// Preferences ▸ Auto Save.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutoSavePrefs {
    /// "Automatically save projects".
    pub enabled: bool,
    /// "Automatically Save Every: N minute(s)".
    pub interval_minutes: u32,
    /// "Maximum Project Versions".
    pub max_versions: u32,
    /// "Auto Save also saves the current project(s)".
    pub save_current_project: bool,
    /// Keep a crash-recovery journal of unsaved changes.
    pub recovery_journal: bool,
    /// Longest time (s) unsaved changes may stay out of the journal while edits keep coming.
    pub recovery_interval_seconds: u32,
    /// Folders chosen in Project Settings ▸ Scratch Disks on this computer. A project file may
    /// name these, or folders inside its own folder; see
    /// [`crate::project_tools::trusted_scratch`].
    pub scratch_folders: Vec<String>,
}

impl Default for AutoSavePrefs {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_minutes: 5,
            max_versions: 20,
            save_current_project: false,
            recovery_journal: true,
            recovery_interval_seconds: 5,
            scratch_folders: Vec::new(),
        }
    }
}

impl AutoSavePrefs {
    fn clamp(&mut self) {
        self.interval_minutes = self.interval_minutes.clamp(1, 1440);
        self.max_versions = self.max_versions.clamp(1, 1000);
        self.recovery_interval_seconds = self.recovery_interval_seconds.clamp(1, 600);
    }
}

/// Settings ▸ Playback.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlaybackPrefs {
    /// "Preroll: N seconds" (Play Around, trim-mode loop playback).
    pub preroll_seconds: f64,
    /// Maximum wait for decoded frames before starting the playback clock (0.1–2 s).
    pub start_wait_seconds: f64,
    /// Lead-in for Lined Script mark and row cues in the Source monitor.
    pub lined_script_preroll_seconds: f64,
    /// "Postroll: N seconds".
    pub postroll_seconds: f64,
    /// "Step forward/back many: N frames" (Shift+Right / Shift+Left).
    pub step_many_frames: u32,
    pub pause_encoder_queue: bool,
    pub enable_transmit: bool,
    pub disable_video_in_background: bool,
    /// Draft decoding while playing at 1/2 resolution or lower: H.264 non-reference pictures
    /// skip deblocking (faster; those frames are approximate). Never used for exports, renders or
    /// a paused frame. Off by default.
    pub draft_decode: bool,
    /// "Hardware decoding": `auto` (default: the system's hardware decoder for streams it
    /// supports, e.g. VideoToolbox H.264 / HEVC on macOS, falling back to FilmCraft's own decoder)
    /// or `off` (always FilmCraft's own decoders). Media already open keeps its decoder until it
    /// is reopened.
    pub hardware_decoding: String,
}

impl PlaybackPrefs {
    /// The wait for the first frames after Play, bounded even for preferences built by hand.
    pub fn start_wait(&self) -> f64 {
        if self.start_wait_seconds.is_finite() { self.start_wait_seconds.clamp(0.1, 2.0) } else { 0.5 }
    }
}

impl Default for PlaybackPrefs {
    fn default() -> Self {
        Self {
            preroll_seconds: 3.0,
            start_wait_seconds: 0.5,
            lined_script_preroll_seconds: 0.5,
            postroll_seconds: 2.0,
            step_many_frames: 5,
            pause_encoder_queue: true,
            enable_transmit: false,
            disable_video_in_background: true,
            draft_decode: false,
            hardware_decoding: "auto".into(),
        }
    }
}

/// Settings ▸ Trim.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TrimPrefs {
    /// "Large Trim Offset: N frames" (Trim Forward/Backward Many, the Trim Monitor's ±N buttons).
    pub large_trim_offset: u32,
    /// The audio Large Trim Offset (audio time units).
    pub large_trim_offset_audio: u32,
    /// "Allow Selection tool to choose Roll and Ripple trims without modifier key".
    pub selection_tool_roll_ripple: bool,
    pub tool_changes_trim_type: bool,
    pub shift_overlapping_clips: bool,
    pub ripple_adds_edits: bool,
    /// "Playhead position determines trim monitor loop playback" (else the edit point does).
    pub playhead_determines_loop: bool,
    pub dynamic_ripple_updates: bool,
}

impl Default for TrimPrefs {
    fn default() -> Self {
        Self {
            large_trim_offset: 5,
            large_trim_offset_audio: 100,
            selection_tool_roll_ripple: false,
            tool_changes_trim_type: true,
            shift_overlapping_clips: false,
            ripple_adds_edits: false,
            playhead_determines_loop: false,
            dynamic_ripple_updates: true,
        }
    }
}

/// User preferences (persisted as JSON in the per-user data directory). Keys are dotted camelCase
/// paths: `autoSave.enabled`, `autoSave.intervalMinutes`, `playback.prerollSeconds`, …
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Preferences {
    /// File layout version ([`crate::settings::PREFS_VERSION`]); older files are migrated on load.
    pub version: u32,
    pub general: settings::GeneralPrefs,
    pub appearance: settings::AppearancePrefs,
    pub audio: AudioPrefs,
    pub audio_hardware: settings::AudioHardwarePrefs,
    pub auto_save: AutoSavePrefs,
    pub color: settings::ColorPrefs,
    pub graphics: settings::GraphicsPrefs,
    pub labels: settings::LabelPrefs,
    pub media: MediaPrefs,
    pub media_analysis: settings::MediaAnalysisPrefs,
    pub media_cache: settings::MediaCachePrefs,
    pub memory: settings::MemoryPrefs,
    pub playback: PlaybackPrefs,
    pub plugins: settings::PluginPrefs,
    pub timeline: settings::TimelinePrefs,
    pub trim: TrimPrefs,
    pub essential_sound: EssentialSoundPrefs,
    pub guides: GuidePrefs,
    /// Voice-Over Record Settings (timeline track header ▸ right-click the microphone).
    pub voice_over: crate::voiceover::VoiceOverPrefs,
    /// Project panel: view, List view columns and sort, view presets, Freeform options.
    pub project_panel: crate::project_panel::ProjectPanelPrefs,
    /// Media Browser: Favorites, recent directories, file types, view, columns.
    pub media_browser: crate::media_browser::MediaBrowserPrefs,
    /// Generated music: what it plays on (`music.useSoundfont`).
    pub music: crate::soundfonts::MusicPrefs,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            version: settings::PREFS_VERSION,
            general: Default::default(),
            appearance: Default::default(),
            audio: Default::default(),
            audio_hardware: Default::default(),
            auto_save: Default::default(),
            color: Default::default(),
            graphics: Default::default(),
            labels: Default::default(),
            media: Default::default(),
            media_analysis: Default::default(),
            media_cache: Default::default(),
            memory: Default::default(),
            playback: Default::default(),
            plugins: Default::default(),
            timeline: Default::default(),
            trim: Default::default(),
            essential_sound: Default::default(),
            guides: Default::default(),
            voice_over: Default::default(),
            project_panel: Default::default(),
            media_browser: Default::default(),
            music: Default::default(),
        }
    }
}

/// View ▸ Guide Templates: guide sets saved from the Program Monitor.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GuidePrefs {
    pub templates: Vec<GuideTemplate>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GuideTemplate {
    pub name: String,
    pub guides: Vec<Guide>,
}

/// A monitor guide: a vertical line at x = `position` or a horizontal line at y = `position`
/// (frame pixels).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Guide {
    pub vertical: bool,
    pub position: f64,
}

/// Settings ▸ Media.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MediaPrefs {
    /// "Indeterminate Media Timebase": the frame rate of stills (`29.97df`, `25`, …).
    pub indeterminate_timebase: String,
    /// "Timecode": `useMediaSource` | `generate`.
    pub timecode: String,
    /// "Frame Count": `startAt0` | `startAt1` | `timecodeConversion`.
    pub frame_count: String,
    /// "Default Media Scaling": `none` | `scaleToFrameSize` | `setToFrameSize`.
    pub default_media_scaling: String,
    pub write_xmp_id: bool,
    pub validate_content_credentials: bool,
    pub write_clip_markers_to_xmp: bool,
    pub enable_xmp_linking: bool,
    pub include_captions_on_import: bool,
    /// "Enable proxies": playback and monitors read attached proxies (the monitors' Toggle
    /// Proxies button). Export always uses full-resolution media.
    pub enable_proxies: bool,
    pub allow_duplicate_media: bool,
    pub create_folder_for_imported_projects: bool,
    pub auto_hide_dependent_clips: bool,
    pub import_image_sequences: bool,
    /// "Find media": which saved path of a media file a project tries first when it opens,
    /// `relativeFirst` | `savedLocationFirst` ([`crate::doc_path::FindMedia`]).
    pub find_media: String,
    pub refresh_growing_files: bool,
    pub resume_growing_playback: bool,
    pub growing_refresh_seconds: u32,
    pub hardware_decoding: bool,
    pub prores_hardware_encoding: bool,
}

impl Default for MediaPrefs {
    fn default() -> Self {
        Self {
            indeterminate_timebase: "29.97df".into(),
            timecode: "useMediaSource".into(),
            frame_count: "startAt0".into(),
            default_media_scaling: "none".into(),
            write_xmp_id: false,
            validate_content_credentials: true,
            write_clip_markers_to_xmp: false,
            enable_xmp_linking: false,
            include_captions_on_import: true,
            enable_proxies: false,
            allow_duplicate_media: false,
            create_folder_for_imported_projects: false,
            auto_hide_dependent_clips: false,
            import_image_sequences: false,
            find_media: "relativeFirst".into(),
            refresh_growing_files: true,
            resume_growing_playback: false,
            growing_refresh_seconds: 60,
            hardware_decoding: true,
            prores_hardware_encoding: true,
        }
    }
}

/// Essential Sound: user presets saved from the panel (built-in presets live in
/// `filmcraft_project::essential`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EssentialSoundPrefs {
    pub user_presets: Vec<UserSoundPreset>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UserSoundPreset {
    pub name: String,
    pub settings: filmcraft_project::EssentialSound,
}

/// Preferences ▸ Audio (the mixer-automation part) and the Track Mixer panel-menu toggle.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioPrefs {
    /// "Automatch Time" (s): how long Touch takes to return to the existing automation.
    pub automatch_time: f64,
    /// "Large Volume Adjustment" (dB) for the Increase/Decrease Clip Volume Many commands.
    pub large_volume_adjustment: f64,
    /// Automation Keyframe Optimization: "Linear keyframe thinning".
    pub linear_keyframe_thinning: bool,
    /// "Minimum time interval thinning".
    pub minimum_time_interval_thinning: bool,
    /// "Minimum time" (ms).
    pub minimum_time_ms: u32,
    /// Track Mixer ▸ "Switch to Touch after Write".
    pub switch_to_touch_after_write: bool,
    /// "5.1 Mixdown Type": `front` | `frontRear` | `frontLfe` | `frontRearLfe`.
    pub mixdown_type: String,
    pub sum_to_mono_in_source: bool,
    pub scrub_audio: bool,
    pub maintain_pitch_shuttling: bool,
    pub mute_input_during_recording: bool,
    pub generate_waveforms_on_import: bool,
    pub multithreaded_waveforms: bool,
    pub render_audio_with_video: bool,
    pub auto_tag_audio_types: bool,
    pub always_override_audio_tags: bool,
    /// "Render Edit in Audition files to": `scratch` | `nextToMedia`.
    pub edit_in_audition_location: String,
    /// Essential Sound Loudness Auto-Match targets (integrated LUFS) per audio type.
    pub dialogue_target_lufs: f64,
    pub music_target_lufs: f64,
    pub sfx_target_lufs: f64,
    pub ambience_target_lufs: f64,
}

impl Default for AudioPrefs {
    fn default() -> Self {
        Self {
            automatch_time: 1.0,
            large_volume_adjustment: 6.0,
            linear_keyframe_thinning: true,
            minimum_time_interval_thinning: false,
            minimum_time_ms: 20,
            switch_to_touch_after_write: true,
            mixdown_type: "frontRear".into(),
            sum_to_mono_in_source: true,
            scrub_audio: true,
            maintain_pitch_shuttling: true,
            mute_input_during_recording: false,
            generate_waveforms_on_import: true,
            multithreaded_waveforms: false,
            render_audio_with_video: false,
            auto_tag_audio_types: true,
            always_override_audio_tags: false,
            edit_in_audition_location: "nextToMedia".into(),
            dialogue_target_lufs: -23.0,
            music_target_lufs: -25.0,
            sfx_target_lufs: -21.0,
            ambience_target_lufs: -30.0,
        }
    }
}

impl AudioPrefs {
    /// Auto-Match target for an audio type.
    pub fn loudness_target(&self, t: filmcraft_project::AudioType) -> f64 {
        match t {
            filmcraft_project::AudioType::Dialogue => self.dialogue_target_lufs,
            filmcraft_project::AudioType::Music => self.music_target_lufs,
            filmcraft_project::AudioType::Sfx => self.sfx_target_lufs,
            filmcraft_project::AudioType::Ambience => self.ambience_target_lufs,
        }
    }
    fn clamp(&mut self) {
        self.automatch_time = if self.automatch_time.is_finite() { self.automatch_time.clamp(0.0, 30.0) } else { 1.0 };
        self.large_volume_adjustment = if self.large_volume_adjustment.is_finite() { self.large_volume_adjustment.clamp(0.0, 96.0) } else { 6.0 };
        self.minimum_time_ms = self.minimum_time_ms.clamp(1, 10_000);
        for (v, d) in [
            (&mut self.dialogue_target_lufs, -23.0),
            (&mut self.music_target_lufs, -25.0),
            (&mut self.sfx_target_lufs, -21.0),
            (&mut self.ambience_target_lufs, -30.0),
        ] {
            *v = if v.is_finite() { v.clamp(-60.0, 0.0) } else { d };
        }
    }
}

impl Preferences {
    fn clamp(&mut self) {
        self.auto_save.clamp();
        self.audio.clamp();
        let secs = |v: f64| if v.is_finite() { v.clamp(0.0, 60.0) } else { 0.0 };
        self.playback.start_wait_seconds = self.playback.start_wait();
        self.playback.preroll_seconds = secs(self.playback.preroll_seconds);
        self.playback.postroll_seconds = secs(self.playback.postroll_seconds);
        self.trim.large_trim_offset = self.trim.large_trim_offset.clamp(1, 1000);
        self.labels.sanitize_labels();
        self.appearance.sync_color_theme();
        self.version = settings::PREFS_VERSION;
    }

    /// Parse a preferences document: migrate older layouts, repair values against the schema.
    pub fn from_value(mut v: Value) -> Self {
        settings::migrate(&mut v);
        settings::sanitize(&mut v, &Self::default().to_value());
        let mut p: Preferences = serde_json::from_value(v).unwrap_or_default();
        p.clamp();
        p
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_default()
    }

    /// All leaf keys (`autoSave.enabled`, …).
    pub fn keys(&self) -> Vec<String> {
        fn walk(prefix: &str, v: &Value, out: &mut Vec<String>) {
            match v {
                Value::Object(m) => {
                    for (k, c) in m {
                        walk(&if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") }, c, out);
                    }
                }
                _ => out.push(prefix.to_string()),
            }
        }
        let mut out = Vec::new();
        walk("", &self.to_value(), &mut out);
        out
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        let v = self.to_value();
        key.split('.').try_fold(&v, |v, k| v.get(k)).cloned()
    }

    /// Set one key (type-checked against the schema, values clamped to their ranges).
    pub fn set(&mut self, key: &str, value: Value) -> Result<(), String> {
        let mut v = self.to_value();
        let mut slot = &mut v;
        for k in key.split('.') {
            slot = slot.get_mut(k).ok_or_else(|| format!("unknown preference `{key}`"))?;
        }
        if slot.is_object() {
            return Err(format!("`{key}` is a group; set one of its keys"));
        }
        settings::validate(key, &value)?;
        let value = match (&*slot, value) {
            // Numeric choices (buffer size, sample rate) arrive as strings from the dialog.
            (Value::Number(_), Value::String(t)) if t.parse::<u64>().is_ok() => Value::from(t.parse::<u64>().unwrap_or_default()),
            // Accept 5.0 for integer prefs (agents often send floats).
            (Value::Number(n), Value::Number(m)) if n.is_u64() && !m.is_u64() => {
                Value::from(m.as_f64().filter(|f| f.is_finite() && *f >= 0.0).ok_or_else(|| format!("`{key}` must be a non-negative number"))?.round() as u64)
            }
            (_, v) => v,
        };
        *slot = value;
        let _: Preferences = serde_json::from_value(v.clone()).map_err(|e| format!("`{key}`: {e}"))?;
        settings::sanitize(&mut v, &Self::default().to_value());
        let mut p: Preferences = serde_json::from_value(v).map_err(|e| format!("`{key}`: {e}"))?;
        // Old clients that set the single Color Theme still pick the theme they name (before
        // `clamp`, which brings `colorTheme` back in line with the mode and theme choices).
        if key == "appearance.colorTheme" {
            let theme = p.appearance.color_theme.clone();
            p.appearance.select_theme(&theme);
        }
        p.clamp();
        *self = p;
        Ok(())
    }

    pub fn load(path: &Path) -> Self {
        fs::read(path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).map(Self::from_value).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(d) = path.parent() {
            names::create_private_dir(d)?;
        }
        filmcraft_format::atomic_write(path, &serde_json::to_vec_pretty(self).unwrap_or_default())
    }
}

/// A file with this name next to the executable makes the install portable: its data directory is
/// `<exe dir>/data` instead of the per-user one (the Windows portable zip ships it).
pub const PORTABLE_MARKER: &str = "portable.txt";

/// `<exe_dir>/data` when `exe_dir` holds [`PORTABLE_MARKER`], else `None`.
pub fn portable_data_dir(exe_dir: &Path) -> Option<PathBuf> {
    exe_dir.join(PORTABLE_MARKER).is_file().then(|| exe_dir.join("data"))
}

/// The data directory. `FILMCRAFT_DATA_DIR` overrides; a test (see [`test_data_dir`]) has one of
/// its own; a portable install ([`PORTABLE_MARKER`] next to the executable) uses `<exe dir>/data`;
/// otherwise the per-user directory: macOS `~/Library/Application Support/FilmCraft`, Windows
/// `%APPDATA%\FilmCraft`, elsewhere `$XDG_DATA_HOME/filmcraft` or `~/.local/share/filmcraft`.
pub fn default_data_dir() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(d) = env("FILMCRAFT_DATA_DIR") {
        return Some(d);
    }
    if let Some(d) = test_data_dir() {
        return Some(d);
    }
    if let Some(d) = std::env::current_exe().ok().and_then(|exe| exe.parent().and_then(portable_data_dir)) {
        return Some(d);
    }
    if cfg!(target_os = "macos") {
        return env("HOME").map(|h| h.join("Library/Application Support/FilmCraft"));
    }
    if cfg!(windows) {
        return env("APPDATA").map(|h| h.join("FilmCraft"));
    }
    env("XDG_DATA_HOME").map(|d| d.join("filmcraft")).or_else(|| env("HOME").map(|h| h.join(".local/share/filmcraft")))
}

/// A test's own data directory: a test binary (its executable in cargo's `deps` folder, where
/// cargo builds unit and integration tests — never the app, its examples or an install) gets a
/// fresh temporary one, so no test sees the user's downloaded models (loading them took 14 GB a
/// test with the workspace's features), caches, sign-ins or settings, or writes into them. A
/// measuring test that wants the downloaded models names the real directory in
/// `FILMCRAFT_DATA_DIR`.
pub fn test_data_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        in_cargo_deps(&exe).then(|| std::env::temp_dir().join(format!("filmcraft-test-data-{}", std::process::id())))
    })
    .clone()
}

/// Whether an executable is one cargo built into its `deps` folder (a test).
pub fn in_cargo_deps(exe: &Path) -> bool {
    filmcraft_locks::in_cargo_deps(exe)
}

pub fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// ------------------------------------------------------------------ recovery candidates

/// Snapshot meta written next to `snapshot.fcproj`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JournalMeta {
    pub pid: u32,
    pub started_unix: i64,
    pub saved_unix: i64,
    pub revision: u64,
    pub project_name: String,
    pub project_path: Option<String>,
    pub generator: String,
    pub bytes: usize,
    /// True when the app was closed normally while changes were unsaved (no crash).
    pub clean_exit: bool,
    /// The project file at `project_path` as the session last opened or saved it: the base its
    /// unsaved changes build on. None for a never-saved project and for journals written before
    /// fingerprints were recorded.
    pub based_on: Option<FileStamp>,
}

/// Fingerprint of a project file: its length and a 64-bit FNV-1a hash of its bytes. Comparing
/// fingerprints tells whether a file changed without trusting any clock.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FileStamp {
    pub bytes: u64,
    /// FNV-1a (64-bit) of the contents, as 16 lowercase hex digits.
    pub hash: String,
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

fn fnv1a(mut h: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// Project files larger than this are not fingerprinted when checked (reported as unverifiable).
const MAX_STAMP_BYTES: u64 = 1 << 30;

impl FileStamp {
    pub fn of_bytes(bytes: &[u8]) -> Self {
        Self { bytes: bytes.len() as u64, hash: format!("{:016x}", fnv1a(FNV_OFFSET, bytes)) }
    }

    /// Fingerprint of a regular file, read in chunks. Anything but a regular file (a FIFO would
    /// block, a device never end) and files over [`MAX_STAMP_BYTES`] are errors.
    pub fn of_file(path: &Path) -> io::Result<Self> {
        let md = fs::metadata(path)?;
        if !md.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
        }
        let too_big = || io::Error::new(io::ErrorKind::InvalidData, "too large to fingerprint");
        if md.len() > MAX_STAMP_BYTES {
            return Err(too_big());
        }
        let mut f = File::open(path)?;
        let mut buf = vec![0u8; 64 * 1024];
        let (mut h, mut n) = (FNV_OFFSET, 0u64);
        loop {
            match f.read(&mut buf) {
                Ok(0) => break,
                Ok(k) => {
                    let Some(chunk) = buf.get(..k) else { return Err(io::Error::other("short read buffer")) };
                    h = fnv1a(h, chunk);
                    n = n.saturating_add(k as u64);
                    // (the file may grow while it is read)
                    if n > MAX_STAMP_BYTES {
                        return Err(too_big());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(Self { bytes: n, hash: format!("{h:016x}") })
    }
}

/// Whether the file at `path` holds other bytes than `known`. Its contents decide, not its times:
/// network drives and cloud folders touch those without changing it. No file is no change; one that
/// can't be read is no longer the one this session read or wrote.
pub(crate) fn changed_since(services: &dyn crate::Services, path: &str, known: &FileStamp) -> bool {
    let read = match services.file_size(path) {
        Ok(size) if size != known.bytes => return true,
        Ok(size) => services.read_file_bounded(path, size),
        Err(e) => Err(e),
    };
    match read {
        Ok(bytes) => FileStamp::of_bytes(&bytes) != *known,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => {
            log::warn!("{path}: can't compare the file with what was last saved: {e}");
            true
        }
    }
}

/// Do two paths name one existing file (another spelling, a symlink)?
pub(crate) fn same_file(a: &str, b: &str) -> bool {
    a == b || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// Longest wait for another save of the same file. A save takes well under a second; one that
/// hangs must not keep the others from saving.
const SAVE_WAIT: Duration = Duration::from_secs(5);

/// The turn to save the project file at `path`, against every session on this machine (the app,
/// the command line tool, the auto-save workers).
pub(crate) fn save_turn(path: &str) -> filmcraft_format::SaveTurn {
    filmcraft_format::SaveTurn::take(filmcraft_locks::dir().as_deref(), Path::new(path), SAVE_WAIT)
}

/// The project file a candidate would be recovered over, compared with the file its snapshot was
/// based on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ProjectFileState {
    /// The snapshot is of a project that was never saved: no file to compare.
    #[default]
    Untitled,
    /// The file is still the one the session opened or last saved (or, for a journal without a
    /// fingerprint, was last modified before the snapshot): recovering loses nothing on disk.
    Unchanged,
    /// The file changed after the session last opened or saved it: it was saved again (by FilmCraft
    /// or another program) and holds work the snapshot does not have.
    Newer,
    /// There is no file at the project path any more (moved, renamed, deleted, drive unmounted).
    Missing,
    /// The file could not be checked (unreadable, not a regular file, or a journal without a
    /// fingerprint whose time can't be trusted).
    Unknown,
}

/// The choice the recovery prompt makes primary for a candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RecoveryAction {
    /// Recover the unsaved changes (nothing newer on disk would be replaced).
    Recover,
    /// Open the saved project and keep the snapshot for later ("Recover Anyway" stays available).
    OpenSaved,
    /// Decide later (the saved project can't be opened from its recorded path).
    Later,
}

impl ProjectFileState {
    /// Only a file known to be unchanged (or no file at all) makes Recover the primary choice;
    /// everything else keeps what is on disk.
    pub fn primary_action(self) -> RecoveryAction {
        match self {
            Self::Untitled | Self::Unchanged => RecoveryAction::Recover,
            Self::Newer | Self::Unknown => RecoveryAction::OpenSaved,
            Self::Missing => RecoveryAction::Later,
        }
    }
}

/// How far ahead of this machine's clock a snapshot time may be before it is distrusted (s).
const CLOCK_SLACK_SECS: i64 = 300;

/// Compare the file at a journal's project path with the file its snapshot was based on. `now` is
/// the current unix time. Returns the state and the file's modification time (unix s) when known.
///
/// With a fingerprint the answer needs no clock: the file is unchanged only if it is byte for byte
/// the one the session opened or last saved. Without one (older journals) the file's modification
/// time is compared with the snapshot time, and a snapshot time that is unset or in the future
/// gives [`ProjectFileState::Unknown`]. Never fails; anything unexpected is `Unknown`.
pub fn check_project_file(meta: &JournalMeta, now: i64) -> (ProjectFileState, Option<i64>) {
    use ProjectFileState::*;
    let Some(path) = meta.project_path.as_deref().filter(|p| !p.is_empty()) else { return (Untitled, None) };
    let md = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (Missing, None),
        Err(_) => return (Unknown, None),
    };
    let modified = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).and_then(|d| i64::try_from(d.as_secs()).ok());
    if !md.is_file() {
        return (Unknown, modified);
    }
    let state = match &meta.based_on {
        Some(base) if base.bytes != md.len() => Newer,
        Some(base) => match FileStamp::of_file(Path::new(path)) {
            Ok(stamp) if stamp == *base => Unchanged,
            Ok(_) => Newer,
            Err(_) => Unknown,
        },
        None if meta.saved_unix <= 0 || meta.saved_unix > now.saturating_add(CLOCK_SLACK_SECS) => Unknown,
        None => match modified {
            Some(m) if m > meta.saved_unix => Newer,
            Some(m) if m < meta.saved_unix => Unchanged,
            // the same second (which came first is unknowable) or no modification time
            _ => Unknown,
        },
    };
    (state, modified)
}

/// Size and modification time of a file (None when it can't be read): a cheap "did it change?".
type FileSig = Option<(u64, Option<std::time::SystemTime>)>;

fn file_sig(path: Option<&str>) -> FileSig {
    let m = fs::metadata(path?).ok()?;
    Some((m.len(), m.modified().ok()))
}

/// Unsaved changes left behind by a session that is no longer running.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryCandidate {
    /// Session directory name (pass to `file.recover {id}`).
    pub id: String,
    #[serde(skip)]
    pub dir: PathBuf,
    #[serde(flatten)]
    pub meta: JournalMeta,
    /// The project file on disk compared with the one the snapshot is based on.
    pub project_file: ProjectFileState,
    /// Modification time of the project file (unix s), when it could be read.
    pub project_modified_unix: Option<i64>,
    /// [`FileSig`] of the project file when `project_file` was worked out.
    #[serde(skip)]
    checked: Option<FileSig>,
}

#[cfg(test)]
impl RecoveryCandidate {
    /// A candidate as the scan of the recovery folder makes one (its project file not checked).
    pub(crate) fn for_test(id: &str, dir: PathBuf, meta: JournalMeta) -> Self {
        Self { id: id.into(), dir, meta, project_file: ProjectFileState::Untitled, project_modified_unix: None, checked: None }
    }
}

impl RecoveryCandidate {
    /// (Re)check the project file on disk ([`check_project_file`]). The file is fingerprinted again
    /// only when its size or modification time changed since the last check.
    pub fn check_project_file(&mut self, now: i64) {
        let sig = file_sig(self.meta.project_path.as_deref().filter(|p| !p.is_empty()));
        if self.checked.as_ref() == Some(&sig) {
            return;
        }
        (self.project_file, self.project_modified_unix) = check_project_file(&self.meta, now);
        self.checked = Some(sig);
    }

    pub fn primary_action(&self) -> RecoveryAction {
        self.project_file.primary_action()
    }
}

const SNAPSHOT: &str = "snapshot.fcproj";
const META: &str = "session.json";
const LOCK: &str = "lock";

pub fn recovery_root(data_dir: &Path) -> PathBuf {
    data_dir.join("Recovery")
}

/// Is the session directory's lock free (owner gone)?
fn lock_is_stale(dir: &Path) -> bool {
    let Ok(f) = File::options().read(true).write(true).open(dir.join(LOCK)) else { return true };
    match f.try_lock() {
        Ok(()) => true,
        Err(fs::TryLockError::WouldBlock) => false,
        // Locking unsupported on this file system: fall back to the meta's pid being gone is not
        // knowable portably, so treat as stale (the snapshot is offered, never deleted silently).
        Err(fs::TryLockError::Error(_)) => true,
    }
}

/// Find snapshots of sessions that are no longer running, each with its project file checked
/// ([`RecoveryCandidate::project_file`]). Stale session directories without a snapshot (nothing
/// unsaved) are removed. `skip` is the caller's own session directory.
pub fn scan_candidates(data_dir: &Path, skip: Option<&Path>) -> Vec<RecoveryCandidate> {
    let Ok(rd) = fs::read_dir(recovery_root(data_dir)) else { return Vec::new() };
    let now = unix_now();
    let mut out = Vec::new();
    for e in rd.filter_map(|e| e.ok()) {
        let dir = e.path();
        if !dir.is_dir() || Some(dir.as_path()) == skip || !lock_is_stale(&dir) {
            continue;
        }
        let snap = dir.join(SNAPSHOT);
        if !snap.is_file() {
            // Empty leftover dirs (clean exit, or a crash before the first snapshot).
            let _ = fs::remove_dir_all(&dir);
            continue;
        }
        // Keep the snapshot even when session.json is missing or unreadable: the project
        // is still recoverable. Meta fields fall back to defaults.
        let meta = fs::read(dir.join(META)).ok().and_then(|b| serde_json::from_slice::<JournalMeta>(&b).ok()).unwrap_or_default();
        let mut c = RecoveryCandidate {
            id: e.file_name().to_string_lossy().into_owned(),
            dir,
            meta,
            project_file: ProjectFileState::Untitled,
            project_modified_unix: None,
            checked: None,
        };
        c.check_project_file(now);
        out.push(c);
    }
    out.sort_by(|a, b| b.meta.saved_unix.cmp(&a.meta.saved_unix).then(b.id.cmp(&a.id)));
    out
}

/// Load a candidate's snapshot.
pub fn load_candidate(c: &RecoveryCandidate) -> Result<filmcraft_format::Loaded, String> {
    let b = filmcraft_media::reader::read_regular_file_bounded(&c.dir.join(SNAPSHOT), filmcraft_format::MAX_PROJECT_BYTES)
        .map_err(|e| format!("{}: {e}", c.dir.display()))?;
    filmcraft_format::decode(&b).map_err(|e| e.to_string())
}

pub fn discard_candidate(c: &RecoveryCandidate) -> io::Result<()> {
    fs::remove_dir_all(&c.dir)
}

// ------------------------------------------------------------------ worker

/// Host configuration for [`Persistence::start`].
#[derive(Clone)]
pub struct AutosaveConfig {
    pub data_dir: PathBuf,
    /// Local UTC offset (seconds) at a unix time — used for auto-save file names and display.
    pub local_offset: fn(i64) -> i32,
    /// Quiet period after a change before the journal is written.
    pub journal_debounce: Duration,
}

impl AutosaveConfig {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self { data_dir: data_dir.into(), local_offset: |_| 0, journal_debounce: Duration::from_millis(1000) }
    }
}

/// What the session last told the worker.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sent {
    pub revision: u64,
    pub saved_revision: u64,
    pub path: Option<String>,
    pub based_on: Option<FileStamp>,
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub(crate) project: Arc<Project>,
    /// The media pool the project's stored paths resolve through ([`crate::doc_path`]).
    pub(crate) media: Arc<crate::MediaPool>,
    pub(crate) revision: u64,
    pub(crate) path: Option<String>,
    /// The file at `path` as the session last opened or saved it ([`JournalMeta::based_on`]).
    pub(crate) based_on: Option<FileStamp>,
    /// [`crate::Session::loaded_schema`].
    pub(crate) loaded_schema: u32,
    /// [`crate::Session::document_epoch`].
    pub(crate) epoch: u64,
}

enum Msg {
    /// The project has unsaved changes at this revision.
    Dirty(Snapshot),
    /// Nothing unsaved (just saved / opened): drop the journal.
    Clean,
    Prefs(AutoSavePrefs),
    AutoSaveNow(Sender<Result<PathBuf, String>>),
    Flush(Sender<()>),
    Stop,
}

/// Worker → session notifications.
#[derive(Clone, Debug)]
pub enum WorkerEvent {
    Journaled {
        revision: u64,
        unix: i64,
        serialize_ms: f64,
        write_ms: f64,
        bytes: usize,
    },
    AutoSaved {
        path: PathBuf,
        revision: u64,
        unix: i64,
        serialize_ms: f64,
        write_ms: f64,
        bytes: usize,
    },
    /// "Auto Save also saves the current project" wrote the project file at this revision.
    SavedProject {
        path: String,
        revision: u64,
        /// Fingerprint of what was written (the new base of later unsaved changes).
        based_on: FileStamp,
        /// The schema it was written in.
        schema: u32,
        /// [`crate::Session::document_epoch`] of the project written: another may be open by now.
        epoch: u64,
    },
    Error(String),
}

/// Last activity, for `file.autoSaveStatus` and the UI.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub last_auto_save: Option<String>,
    pub last_auto_save_unix: Option<i64>,
    pub auto_saves_written: u64,
    pub last_journal_unix: Option<i64>,
    pub journaled_revision: u64,
    pub journals_written: u64,
    /// Worker-side cost of the last write (serialize = JSON encode of the snapshot).
    pub last_serialize_ms: f64,
    pub last_write_ms: f64,
    pub last_bytes: usize,
    pub last_error: Option<String>,
}

/// The running auto-save/recovery machinery of one session.
pub struct Persistence {
    pub data_dir: PathBuf,
    pub session_dir: PathBuf,
    pub local_offset: fn(i64) -> i32,
    pub candidates: Vec<RecoveryCandidate>,
    pub status: Status,
    pub(crate) last_sent: Option<Sent>,
    /// The project file as the session last saved it, set before the save's turn ends: the worker
    /// may check the file before it hears of the save.
    saved: Arc<Mutex<Option<FileStamp>>>,
    lock: Option<File>,
    tx: Sender<Msg>,
    events: Receiver<WorkerEvent>,
    thread: Option<JoinHandle<()>>,
}

impl Persistence {
    /// Create this session's journal directory (holding its lock), find recovery candidates left by
    /// dead sessions, and start the worker thread.
    pub fn start(cfg: &AutosaveConfig, prefs: AutoSavePrefs) -> io::Result<Self> {
        let root = recovery_root(&cfg.data_dir);
        names::create_private_dir(&root)?;
        let started = unix_now();
        let pid = std::process::id();
        // Unique even for several sessions in one process within a second (tests, future multi-window).
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let session_dir = root.join(if seq == 0 { format!("{started}-{pid}") } else { format!("{started}-{pid}-{seq}") });
        names::create_private_dir(&session_dir)?;
        let lock = File::options().create(true).truncate(false).read(true).write(true).open(session_dir.join(LOCK))?;
        // Unsupported locking only weakens stale detection; it must not stop the app.
        let _ = lock.try_lock();
        let candidates = scan_candidates(&cfg.data_dir, Some(&session_dir));
        let (tx, rx) = channel();
        let (etx, events) = channel();
        let saved = Arc::new(Mutex::new(None));
        let mut w = Worker {
            session_saved: saved.clone(),
            wrote: None,
            changed_told: false,
            data_dir: cfg.data_dir.clone(),
            session_dir: session_dir.clone(),
            local_offset: cfg.local_offset,
            debounce: cfg.journal_debounce,
            prefs,
            events: etx,
            latest: None,
            journaled: 0,
            autosaved: 0,
            first_pending: None,
            last_change: Instant::now(),
            next_autosave: Instant::now(),
            meta: JournalMeta { pid, started_unix: started, generator: filmcraft_format::generator(), ..Default::default() },
            space_retry: SpaceRetry::default(),
        };
        w.next_autosave = Instant::now() + w.autosave_interval();
        let thread = std::thread::Builder::new().name("filmcraft-autosave".into()).spawn(move || w.run(rx))?;
        Ok(Self {
            data_dir: cfg.data_dir.clone(),
            session_dir,
            local_offset: cfg.local_offset,
            candidates,
            status: Status::default(),
            last_sent: None,
            saved,
            lock: Some(lock),
            tx,
            events,
            thread: Some(thread),
        })
    }

    pub(crate) fn send_dirty(&self, snapshot: Snapshot) {
        let _ = self.tx.send(Msg::Dirty(snapshot));
    }

    /// The session wrote its project file, which now holds `stamp` (call before the save's turn ends).
    pub(crate) fn note_saved(&self, stamp: FileStamp) {
        *self.saved.lock().unwrap_or_else(PoisonError::into_inner) = Some(stamp);
    }

    pub(crate) fn send_clean(&self) {
        let _ = self.tx.send(Msg::Clean);
    }

    pub fn set_prefs(&self, p: AutoSavePrefs) {
        let _ = self.tx.send(Msg::Prefs(p));
    }

    /// Write any pending journal now and wait for it.
    pub fn flush(&self) {
        let (tx, rx) = channel();
        if self.tx.send(Msg::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(30));
        }
    }

    /// Write an auto-save now (if there are unsaved changes) and wait for the result.
    pub fn auto_save_now(&self) -> Result<Option<PathBuf>, String> {
        let (tx, rx) = channel();
        self.tx.send(Msg::AutoSaveNow(tx)).map_err(|_| "auto-save worker stopped".to_string())?;
        match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(Ok(p)) => Ok(Some(p)),
            Ok(Err(e)) if e.is_empty() => Ok(None),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("auto-save timed out".into()),
        }
    }

    pub fn drain_events(&mut self) -> Vec<WorkerEvent> {
        let ev: Vec<_> = self.events.try_iter().collect();
        for e in &ev {
            match e {
                WorkerEvent::Journaled { revision, unix, serialize_ms, write_ms, bytes } => {
                    self.status.last_journal_unix = Some(*unix);
                    self.status.journaled_revision = *revision;
                    self.status.journals_written += 1;
                    (self.status.last_serialize_ms, self.status.last_write_ms, self.status.last_bytes) = (*serialize_ms, *write_ms, *bytes);
                }
                WorkerEvent::AutoSaved { path, unix, serialize_ms, write_ms, bytes, .. } => {
                    self.status.last_auto_save = Some(path.to_string_lossy().into_owned());
                    self.status.last_auto_save_unix = Some(*unix);
                    self.status.auto_saves_written += 1;
                    (self.status.last_serialize_ms, self.status.last_write_ms, self.status.last_bytes) = (*serialize_ms, *write_ms, *bytes);
                }
                WorkerEvent::SavedProject { .. } => {}
                WorkerEvent::Error(m) => self.status.last_error = Some(m.clone()),
            }
        }
        ev
    }

    /// Stop the worker. A session that still has a journal (closed with unsaved changes) keeps its
    /// directory — marked as a clean exit — so the changes are offered next time; otherwise the
    /// directory is removed.
    pub fn close(mut self) {
        self.flush();
        self.stop_worker();
        let snap = self.session_dir.join(SNAPSHOT);
        self.lock.take();
        if snap.is_file() {
            if let Some(mut m) = fs::read(self.session_dir.join(META)).ok().and_then(|b| serde_json::from_slice::<JournalMeta>(&b).ok()) {
                m.clean_exit = true;
                let _ = filmcraft_format::atomic_write(&self.session_dir.join(META), &serde_json::to_vec_pretty(&m).unwrap_or_default());
            }
        } else {
            let _ = fs::remove_dir_all(&self.session_dir);
        }
    }

    /// Stop the worker and release the lock *without* cleaning up — what a crash leaves behind.
    #[doc(hidden)]
    pub fn simulate_crash(mut self) {
        self.flush();
        self.stop_worker();
        self.lock.take();
    }

    fn stop_worker(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    /// Display form of a unix time in local time.
    pub fn local_time(&self, unix: i64) -> String {
        names::display_time(unix, (self.local_offset)(unix))
    }

    /// Check each candidate's project file again (it may have been saved since the scan); cheap
    /// unless a file changed ([`RecoveryCandidate::check_project_file`]).
    pub fn refresh_candidates(&mut self) {
        let now = unix_now();
        for c in &mut self.candidates {
            c.check_project_file(now);
        }
    }

    pub fn candidates_json(&self) -> Value {
        Value::Array(
            self.candidates
                .iter()
                .map(|c| {
                    let mut v = serde_json::to_value(c).unwrap_or_default();
                    v["savedAt"] = json!(self.local_time(c.meta.saved_unix));
                    v["projectModifiedAt"] = json!(c.project_modified_unix.map(|u| self.local_time(u)));
                    v["primaryAction"] = json!(c.primary_action());
                    v
                })
                .collect(),
        )
    }
}

impl Drop for Persistence {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

/// How the recovery journal backs off while the disk is full: the first failure is reported and
/// retried after 2 s, each one after it waits twice as long (up to a minute) and is not reported
/// again, so a full disk neither re-serializes the project on every change nor repeats its error.
/// Any other error, a write that succeeds and a cleared journal end the back-off. An explicit flush
/// (quit, save) still tries at once.
#[derive(Debug, Default)]
struct SpaceRetry {
    /// No journal write before this.
    deadline: Option<Instant>,
    delay: Duration,
}

impl SpaceRetry {
    const FIRST: Duration = Duration::from_secs(2);
    const MAX: Duration = Duration::from_secs(60);

    /// Note a failed journal write at `now`; whether to report it.
    fn report(&mut self, kind: io::ErrorKind, now: Instant) -> bool {
        if kind != io::ErrorKind::StorageFull {
            *self = Self::default();
            return true;
        }
        let first = self.deadline.is_none();
        self.delay = if first { Self::FIRST } else { self.delay.saturating_mul(2).min(Self::MAX) };
        self.deadline = Some(now.checked_add(self.delay).unwrap_or(now));
        first
    }
}

struct Worker {
    /// [`Persistence::saved`].
    session_saved: Arc<Mutex<Option<FileStamp>>>,
    /// The project file as this worker last saved it: the session may send more changes before it
    /// hears of that save.
    wrote: Option<(String, FileStamp)>,
    /// The user was told that the project file changed on disk and is not auto-saved over.
    changed_told: bool,
    data_dir: PathBuf,
    session_dir: PathBuf,
    local_offset: fn(i64) -> i32,
    debounce: Duration,
    prefs: AutoSavePrefs,
    events: Sender<WorkerEvent>,
    /// Newest unsaved state (None = clean).
    latest: Option<Snapshot>,
    /// Revision currently in the journal (0 = none) / last auto-saved revision.
    journaled: u64,
    autosaved: u64,
    first_pending: Option<Instant>,
    last_change: Instant,
    next_autosave: Instant,
    meta: JournalMeta,
    /// The back-off of the journal while the disk is full.
    space_retry: SpaceRetry,
}

impl Worker {
    fn autosave_interval(&self) -> Duration {
        Duration::from_secs(self.prefs.interval_minutes as u64 * 60)
    }

    fn journal_due(&self) -> Option<Instant> {
        let s = self.latest.as_ref()?;
        if !self.prefs.recovery_journal || s.revision == self.journaled {
            return None;
        }
        let max = self.first_pending.unwrap_or(self.last_change) + Duration::from_secs(self.prefs.recovery_interval_seconds as u64);
        let due = (self.last_change + self.debounce).min(max);
        // a full disk is tried again only when its back-off is over
        Some(self.space_retry.deadline.map_or(due, |retry| due.max(retry)))
    }

    fn run(mut self, rx: Receiver<Msg>) {
        loop {
            let due = [self.journal_due(), self.prefs.enabled.then_some(self.next_autosave)].into_iter().flatten().min();
            let msg = match due {
                Some(d) => match rx.recv_timeout(d.saturating_duration_since(Instant::now())) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => return,
                },
            };
            match msg {
                Some(Msg::Dirty(s)) => {
                    let now = Instant::now();
                    self.first_pending.get_or_insert(now);
                    self.last_change = now;
                    self.latest = Some(s);
                }
                Some(Msg::Clean) => {
                    // saved (or another project): a file changed after this is news again
                    self.changed_told = false;
                    self.latest = None;
                    self.first_pending = None;
                    self.clear_journal();
                }
                Some(Msg::Prefs(p)) => {
                    let was = self.autosave_interval();
                    let journal_was = self.prefs.recovery_journal;
                    self.prefs = p;
                    if self.autosave_interval() != was {
                        self.next_autosave = Instant::now() + self.autosave_interval();
                    }
                    if journal_was && !self.prefs.recovery_journal {
                        self.clear_journal();
                    }
                }
                Some(Msg::AutoSaveNow(reply)) => {
                    let r = if self.latest.is_some() { self.auto_save() } else { Err(String::new()) };
                    let _ = reply.send(r);
                }
                Some(Msg::Flush(ack)) => {
                    if self.journal_due().is_some() {
                        self.write_journal();
                    }
                    let _ = ack.send(());
                }
                Some(Msg::Stop) => return,
                None => {}
            }
            let now = Instant::now();
            if self.journal_due().is_some_and(|d| d <= now) {
                self.write_journal();
            }
            if self.prefs.enabled && self.next_autosave <= now {
                if self.latest.as_ref().is_some_and(|s| s.revision != self.autosaved) {
                    let _ = self.auto_save();
                }
                self.next_autosave = now + self.autosave_interval();
            }
        }
    }

    fn error(&self, e: String) {
        log::warn!("auto-save: {e}");
        let _ = self.events.send(WorkerEvent::Error(e));
    }

    /// The bytes of a project file, or why they are not written (too large to be opened again).
    fn storable(bytes: &[u8]) -> io::Result<()> {
        filmcraft_format::check_project_size(bytes.len()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    fn write_journal(&mut self) {
        let Some(s) = &self.latest else { return };
        let t0 = Instant::now();
        // Recovery installs the snapshot with `meta.project_path` as its document: stored paths
        // are relative to the project's own file (#3067).
        let stored = crate::doc_path::project_for_document(&s.project, s.path.as_deref(), |p| s.media.follow(p));
        let bytes = filmcraft_format::encode(&stored, false);
        let serialize_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = Instant::now();
        let unix = unix_now();
        let mut meta = self.meta.clone();
        meta.saved_unix = unix;
        meta.revision = s.revision;
        meta.project_name = s.project.name.clone();
        meta.project_path = s.path.clone();
        meta.based_on = s.based_on.clone();
        meta.bytes = bytes.len();
        // Snapshot first, then the meta that makes it a candidate.
        let r = Self::storable(&bytes)
            .and_then(|()| filmcraft_format::atomic_write(&self.session_dir.join(SNAPSHOT), &bytes))
            .and_then(|_| filmcraft_format::atomic_write(&self.session_dir.join(META), &serde_json::to_vec_pretty(&meta).unwrap_or_default()));
        let write_ms = t1.elapsed().as_secs_f64() * 1000.0;
        match r {
            Ok(()) => {
                self.space_retry = SpaceRetry::default();
                self.journaled = s.revision;
                self.first_pending = None;
                let _ = self.events.send(WorkerEvent::Journaled { revision: s.revision, unix, serialize_ms, write_ms, bytes: bytes.len() });
            }
            Err(e) => {
                // Try again at the next interval rather than spinning; on a full disk, later and
                // later, saying so once.
                self.first_pending = Some(Instant::now());
                self.last_change = Instant::now();
                if self.space_retry.report(e.kind(), self.last_change) {
                    self.error(format!("recovery journal: {e}"));
                }
            }
        }
    }

    fn clear_journal(&mut self) {
        let _ = fs::remove_file(self.session_dir.join(META));
        let _ = fs::remove_file(self.session_dir.join(SNAPSHOT));
        self.space_retry = SpaceRetry::default();
        self.journaled = 0;
    }

    /// "Auto Save also saves the current project": write the project file at `path`, unless it no
    /// longer holds what the unsaved changes build on (`based_on`). Then someone else saved it, and
    /// only the user can say what to keep: they are told once, and the auto-save copies go on.
    fn save_project_file(&mut self, path: &str, s: &Snapshot) {
        let stored = crate::doc_path::project_for_document(&s.project, Some(path), |x| s.media.follow(x));
        let bytes = filmcraft_format::encode(&stored, false);
        let _turn = save_turn(path);
        let changed = |known: &FileStamp| changed_since(&crate::FsServices, path, known);
        let own = self.wrote.as_ref().filter(|(at, _)| at == path);
        if s.based_on.as_ref().is_some_and(changed) && own.is_none_or(|(_, stamp)| changed(stamp)) {
            // the session itself saved since it sent these changes: its save is the newer one
            let saved = self.session_saved.lock().unwrap_or_else(PoisonError::into_inner).clone();
            if saved.is_some_and(|saved| !changed(&saved)) {
                return;
            }
            if !std::mem::replace(&mut self.changed_told, true) {
                self.error(format!(
                    "{path} was changed on disk by another session or program, so Auto Save does not save over it. Your changes stay in the auto-save copies; save the project to choose which version to keep"
                ));
            }
            return;
        }
        // the first save over an older project keeps the original, as File ▸ Save does
        let schema = filmcraft_format::schema_for(&stored);
        let kept = || -> io::Result<()> {
            if s.loaded_schema < schema {
                crate::commands::keep_older_original(&crate::FsServices, path, s.loaded_schema, schema).map_err(|e| io::Error::other(e.to_string()))?;
            }
            Ok(())
        };
        match Self::storable(&bytes).and_then(|()| kept()).and_then(|()| filmcraft_format::atomic_write(Path::new(path), &bytes)) {
            Ok(()) => {
                self.changed_told = false;
                // later journals of this state build on the file just written
                let based_on = FileStamp::of_bytes(&bytes);
                if let Some(l) = self.latest.as_mut().filter(|l| l.path.as_deref() == Some(path)) {
                    l.based_on = Some(based_on.clone());
                }
                self.wrote = Some((path.to_string(), based_on.clone()));
                // (sent before the turn ends: the session's next save must hear of it)
                let _ = self.events.send(WorkerEvent::SavedProject { path: path.to_string(), revision: s.revision, based_on, schema, epoch: s.epoch });
            }
            Err(e) => self.error(format!("saving {path}: {e}")),
        }
    }

    fn auto_save(&mut self) -> Result<PathBuf, String> {
        let Some(s) = &self.latest else { return Err("nothing to save".into()) };
        // (owned: saving the project below updates `self.latest`)
        let s = s.clone();
        let (project, media, revision, project_path) = (&s.project, &s.media, s.revision, &s.path);
        let scratch =
            crate::project_tools::trusted_scratch(project.settings.scratch.auto_save.as_deref(), project_path.as_deref(), &self.prefs.scratch_folders);
        let (dir, name) = match (project_path, scratch) {
            // Project Settings ▸ Scratch Disks ▸ Project Auto Save
            (Some(p), Some(scratch)) => {
                let p = Path::new(p);
                (scratch, p.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| project.name.clone()))
            }
            (Some(p), None) => {
                let p = Path::new(p);
                (names::auto_save_dir(p), p.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| project.name.clone()))
            }
            (None, _) => (self.data_dir.join(names::AUTO_SAVE_DIR), project.name.clone()),
        };
        let unix = unix_now();
        let t0 = Instant::now();
        // Stored paths are relative to the file holding them: the timestamped copy in the
        // auto-save folder, and the project file when Auto Save also saves the project (#3067).
        let dst = dir.join(names::auto_save_name(&name, unix, (self.local_offset)(unix)));
        let stored = crate::doc_path::project_for_document(project, dst.to_str(), |p| media.follow(p));
        let bytes = filmcraft_format::encode(&stored, false);
        let serialize_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = Instant::now();
        let r = Self::storable(&bytes)
            .and_then(|()| names::write_auto_save(&dir, &name, unix, (self.local_offset)(unix), &bytes, self.prefs.max_versions as usize));
        let write_ms = t1.elapsed().as_secs_f64() * 1000.0;
        match r {
            Ok(path) => {
                self.autosaved = revision;
                let _ = self.events.send(WorkerEvent::AutoSaved { path: path.clone(), revision, unix, serialize_ms, write_ms, bytes: bytes.len() });
                if self.prefs.save_current_project
                    && let Some(p) = project_path
                {
                    self.save_project_file(p, &s);
                }
                Ok(path)
            }
            Err(e) => {
                let m = format!("auto-save to {}: {e}", dir.display());
                self.error(m.clone());
                Err(m)
            }
        }
    }
}

#[cfg(test)]
mod space_retry_tests {
    use super::*;

    /// Ported from upstream FilmCraft 9376cf85f: a full disk is reported once and retried later and
    /// later (2 s, then twice as long, up to a minute); another error is reported and ends it.
    #[test]
    fn full_volume_retries_slow_down_without_hiding_a_different_error() {
        let mut retry = SpaceRetry::default();
        let now = Instant::now();
        assert!(retry.report(io::ErrorKind::StorageFull, now), "the first full disk is reported");
        let first = retry.deadline.unwrap();
        assert_eq!(first - now, SpaceRetry::FIRST);
        assert!(!retry.report(io::ErrorKind::StorageFull, first), "the next ones are not");
        assert!(retry.deadline.unwrap() - first > first - now, "each wait is longer");
        for _ in 0..20 {
            retry.report(io::ErrorKind::StorageFull, now);
        }
        assert_eq!(retry.deadline.unwrap() - now, SpaceRetry::MAX, "up to a minute");
        assert!(retry.report(io::ErrorKind::PermissionDenied, now), "another error is reported");
        assert!(retry.deadline.is_none(), "and ends the back-off");
        assert!(retry.report(io::ErrorKind::StorageFull, now), "a full disk after it is reported again");
    }

    /// While the disk is full, a change does not bring the journal's next write forward: it waits
    /// for the back-off, so the project isn't serialized again on every edit.
    #[test]
    fn a_change_waits_for_the_full_disk_back_off() {
        let (events, _rx) = channel();
        let now = Instant::now();
        let mut w = Worker {
            session_saved: Arc::default(),
            wrote: None,
            changed_told: false,
            data_dir: PathBuf::new(),
            session_dir: PathBuf::new(),
            local_offset: |_| 0,
            debounce: Duration::from_millis(500),
            prefs: AutoSavePrefs { recovery_journal: true, ..Default::default() },
            events,
            latest: Some(Snapshot {
                project: Arc::new(Project::new("full disk")),
                media: Arc::new(crate::MediaPool::default()),
                revision: 2,
                path: None,
                based_on: None,
                loaded_schema: filmcraft_format::SCHEMA_VERSION,
                epoch: 0,
            }),
            journaled: 1,
            autosaved: 0,
            first_pending: Some(now),
            last_change: now,
            next_autosave: now,
            meta: JournalMeta::default(),
            space_retry: SpaceRetry::default(),
        };
        let due = w.journal_due().unwrap();
        assert!(due <= now + Duration::from_millis(500), "without a full disk the debounce decides");
        for _ in 0..4 {
            w.space_retry.report(io::ErrorKind::StorageFull, now);
        }
        let backed_off = w.journal_due().unwrap();
        assert_eq!(backed_off, w.space_retry.deadline.unwrap(), "the back-off decides");
        assert!(backed_off > due);
        w.space_retry = SpaceRetry::default();
        assert_eq!(w.journal_due(), Some(due), "a write that succeeds ends it");
    }
}
