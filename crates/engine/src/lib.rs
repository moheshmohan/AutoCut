//! The FilmCraft engine façade.
//!
//! Every user-visible action is a command with a stable id (`sequence.addEdit`,
//! `timeline.trim`, `markers.markIn`…) and JSON parameters, dispatched through
//! [`Session::execute`]. The egui UI, the CLI, the control channel and the MCP server all use this
//! one entry point; that is what makes the UI swappable and the whole app agent-drivable.
//!
//! The project is an `Arc<Project>` edited copy-on-write; undo keeps whole-project snapshots (cheap
//! thanks to structural sharing of untouched items).

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod aaf_omf;
pub mod adjustment_clip;
pub mod aim360;
pub mod animation_preflight;
pub mod audio_continuity;
pub mod audio_generate;
pub mod auto_color;
pub mod auto_duck;
pub mod autocut;
pub mod autosave;
pub mod beat_pulse;
mod cache_files;
pub mod captions;
pub mod carry_check;
pub mod catalog_edit;
pub mod chapter_bar;
pub mod choreograph;
pub mod clip_ops;
pub mod color;
pub mod commands;
pub mod composition_import;
pub mod contact_sheet;
pub mod copy_lint;
pub mod craft_check;
pub mod cutout;
pub mod deal;
pub mod delivery;
pub mod demo;
pub mod denoise;
pub mod depth;
pub mod dereverb;
pub mod doc_path;
pub mod dub;
pub mod dub_audio;
pub mod dub_lines;
pub mod effectcraft;
pub mod elements;
pub mod embed;
pub mod essential_sound;
pub mod explainer;
pub mod explainer_shots;
mod export_bin;
mod export_outputs;
pub mod export_tools;
pub mod faces;
pub mod fact_ledger;
pub mod feedback;
mod file_job;
pub mod fingerprint;
pub mod follow_reid;
pub mod generate;
pub mod generate_caps;
pub mod generate_comfy;
pub mod generate_run;
pub mod generate_scene;
pub mod graphic_templates;
pub mod graphics;
pub mod graphics_counter;
pub mod gyro_sync;
pub mod insta360;
pub mod instagram;
pub mod interchange;
pub mod interpolate;
pub mod keep_speakers;
pub mod ken_burns;
pub mod keyboard;
mod keyframe_delete;
mod keyframe_ease;
mod keyframe_move;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod loopback_http;
pub mod loudness;
pub mod marker_color_commands;
mod marker_edit;
mod marker_export;
mod marker_find;
pub mod masks;
pub mod media_browser;
pub mod media_date;
pub mod media_frame;
pub mod media_pool;
pub mod media_watch;
pub mod mix_analysis;
pub mod mixer;
pub mod ml_script;
pub mod moments;
pub mod motion_check;
pub mod motion_energy;
pub mod motion_graphics;
pub mod motion_strips;
pub mod motion_track;
pub mod multicam;
pub mod music;
pub mod music_neural;
pub mod music_preview;
pub mod nadir;
pub mod narration;
pub mod object_mask;
mod output_safety;
mod palette;
pub mod panels;
pub mod paste_media;
pub mod perf;
pub mod photo_locations;
pub mod photos;
pub mod photos_readback;
pub mod pillars;
pub mod presets;
pub mod previews;
pub mod privacy_check;
mod project_import;
pub mod project_manager;
pub mod project_panel;
pub mod project_tools;
pub mod pronunciation;
pub mod provenance;
pub mod provenance_restore;
pub mod provenance_scan;
pub mod proxies;
pub mod publish;
pub mod raw_settings;
pub mod recipes;
pub mod redact;
pub mod redact_cache;
pub mod redact_targets;
pub mod reframe;
pub mod relink;
pub mod remix;
pub mod remove_object;
pub mod render_cache;
mod replace_project;
pub mod review;
pub mod review_finish;
pub mod safe_zones;
pub mod same_moments;
pub mod scene_check;
pub mod scene_detect;
pub mod scene_models;
pub mod scenes;
pub mod scopes;
pub mod script_commands;
pub mod separate_voices;
pub mod sequence_extras;
pub mod sequence_tools;
pub mod settings;
pub mod shortcut_presets;
pub mod shortcuts;
pub mod sky;
pub mod slip;
pub mod soundfonts;
mod source_check;
pub mod source_monitor;
pub mod speech_pauses;
pub mod speech_understand;
pub mod speed_ramp;
pub mod split_edit;
pub mod stabilize;
pub mod still_migration;
pub mod style_measure;
pub mod sync;
pub mod taste;
pub mod taste_history;
pub mod text_fx;
pub mod transcript;
pub mod transcript_cache;
pub mod transcript_search;
pub mod transition_tools;
pub mod trim;
pub mod upscale;
pub mod video_template_frames;
pub mod video_template_share;
pub mod video_templates;
pub mod voice_clone;
pub mod voice_fx;
pub mod voice_lab;
pub mod voice_styles;
pub mod voiceover;
pub mod vr360;
pub mod vr_moves;
pub mod waited;
mod watched;
pub mod youtube;

use std::sync::Arc;

use filmcraft_edit::EditCtx;
use filmcraft_project::{ClipId, ItemId, Project, Sequence, Track, TrackId, TrackItem, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use commands::{CommandSpec, command_specs, find as find_command};
pub use filmcraft_export as export;
pub use filmcraft_project as project;
pub use filmcraft_render as render;
pub use filmcraft_time as time;
pub use media_pool::MediaPool;

/// The OS temp folder; `/tmp` on wasm32, where `std::env::temp_dir()` panics ("no filesystem on
/// this platform"). Use this instead of `std::env::temp_dir()` in any code the web build runs.
pub fn temp_dir() -> std::path::PathBuf {
    if cfg!(target_arch = "wasm32") { std::path::PathBuf::from("/tmp") } else { std::env::temp_dir() }
}

/// A folder under [`temp_dir`] that only this user can enter, created fresh the first time it is asked
/// for and the same for the rest of the process (a new one if the cached folder was removed). Use it, not a fixed name in the shared temp folder:
/// another local user can pre-create that name and plant links in it. An error when no folder could
/// be created (a missing `TMPDIR`): callers must not fall back to creating the path themselves, which
/// would make it with the default mode. On wasm32 the virtual filesystem has no owner, so the path is
/// returned as is.
pub fn private_temp_dir() -> std::io::Result<std::path::PathBuf> {
    use std::hash::{BuildHasher, Hasher};
    // The folder and, on unix, the (device, inode) it was created with.
    static DIR: std::sync::Mutex<Option<(std::path::PathBuf, Option<(u64, u64)>)>> = std::sync::Mutex::new(None);
    // Where a folder's identity cannot be read (non-unix) this is `None`, and the check below is only "still a real folder".
    fn identity(p: &std::path::Path) -> Option<(u64, u64)> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            std::fs::symlink_metadata(p).ok().map(|m| (m.dev(), m.ino()))
        }
        #[cfg(not(unix))]
        {
            let _ = p;
            None
        }
    }
    let mut cached = DIR.lock().unwrap_or_else(|e| e.into_inner());
    // A folder removed or swapped since (a temp cleaner, then another user's folder or link at the
    // same name) is replaced by a new private one, not recreated by a caller with the default mode.
    // shortcut: this is a check at reuse; a swap between the check and the write needs directory-handle I/O.
    if let Some((d, _)) =
        cached.as_ref().filter(|(d, id)| cfg!(target_arch = "wasm32") || (std::fs::symlink_metadata(d).is_ok_and(|m| m.is_dir()) && identity(d) == *id))
    {
        return Ok(d.clone());
    }
    let mut last = None;
    for _ in 0..16 {
        let nonce = std::collections::hash_map::RandomState::new().build_hasher().finish();
        let path = temp_dir().join(format!("FilmCraft-{nonce:016x}"));
        if cfg!(target_arch = "wasm32") {
            *cached = Some((path.clone(), None));
            return Ok(path);
        }
        // Owner-only on Unix. Elsewhere there's no mode to set, and a `mut` would be unused.
        #[cfg(unix)]
        let dir = {
            let mut dir = std::fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
            dir
        };
        #[cfg(not(unix))]
        let dir = std::fs::DirBuilder::new();
        // `create` fails when the name exists, so a folder someone else made is never accepted
        match dir.create(&path) {
            Ok(()) => {
                *cached = Some((path.clone(), identity(&path)));
                return Ok(path);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no private temp folder")))
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("unknown command `{0}`")]
    UnknownCommand(String),
    #[error("command `{0}` is not available right now: {1}")]
    Disabled(String, String),
    #[error("invalid parameters for `{cmd}`: {msg}")]
    BadParams { cmd: String, msg: String },
    #[error("no active sequence")]
    NoSequence,
    #[error("edit failed: {0}")]
    Edit(#[from] filmcraft_edit::EditError),
    #[error("media: {0}")]
    Media(#[from] filmcraft_media::MediaError),
    /// A save was refused: the project file no longer holds what this session opened or last saved
    /// there (another session, the command line tool or another program wrote it). Nothing was
    /// written; the save commands' `overwrite: true` saves anyway. The message starts with
    /// [`PROJECT_FILE_CHANGED`], for callers that only see the text.
    #[error(
        "projectFileChanged: {path} was changed on disk after this session opened or last saved it. Nothing was saved. To replace it, save again with `overwrite: true` (filmcraft-cli: --overwrite); to keep both, use file.saveCopy or file.saveAs with another path"
    )]
    ProjectFileChanged { path: String },
    /// A project with unsaved changes would be replaced and the copy of them could not be written
    /// (`replace_project`): the project stays, and `force: true` replaces it anyway.
    #[error("{0}; save the project first, or pass {{\"force\": true}} to discard its unsaved changes")]
    UnsavedChanges(String),
    #[error("{0}")]
    Other(String),
}

/// How the message of [`EngineError::ProjectFileChanged`] starts.
pub const PROJECT_FILE_CHANGED: &str = "projectFileChanged";

pub type Result<T> = std::result::Result<T, EngineError>;

/// Host services (file access, clipboard…) injected by the frontend.
pub trait Services: Send + Sync {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>>;
    /// Read a whole file, refusing one over `max` bytes. Hosts that can read natively override
    /// this so an oversize file is refused before its bytes fill memory.
    fn read_file_bounded(&self, path: &str, max: u64) -> std::io::Result<Vec<u8>> {
        let bytes = self.read_file(path)?;
        if bytes.len() as u64 > max {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{path}: {} bytes is over the {max} byte limit", bytes.len())));
        }
        Ok(bytes)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()>;
    /// [`Services::write_file`] with the contents written by `fill` as they are made, for files
    /// too large to build in memory first (an MCC with a packet on every frame). The default
    /// collects them and calls `write_file` (hosts without a filesystem keep the file in memory
    /// anyway); `fill` failing writes nothing.
    fn write_file_with(&self, path: &str, fill: &mut dyn FnMut(&mut dyn std::io::Write) -> std::io::Result<()>) -> std::io::Result<()> {
        let mut data = Vec::new();
        fill(&mut data)?;
        self.write_file(path, &data)
    }
    /// Publish a complete new file only when the final path is unoccupied. Publication must
    /// reject a concurrent collision; a prior existence check alone is insufficient.
    /// Return `ErrorKind::AlreadyExists` for an occupied final path so the importer can retry
    /// with a numbered name; return other errors without publishing a partial file.
    /// Hosts without this operation fail closed.
    fn write_file_new(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "exclusive file creation is unavailable on this host"))
    }
    /// Publish `data`, a copy of the file `original`, as a new file, with the original's permissions
    /// where the host has them. `ErrorKind::AlreadyExists` for an occupied path, as
    /// [`Services::write_file_new`]; a host without that looks first and then writes.
    fn write_file_copy(&self, path: &str, data: &[u8], _original: &str) -> std::io::Result<()> {
        match self.write_file_new(path, data) {
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
                if self.file_size(path).is_ok() {
                    return Err(std::io::ErrorKind::AlreadyExists.into());
                }
                self.write_file(path, data)
            }
            written => written,
        }
    }
    /// Size of a file in bytes (an error when it is missing). Hosts should override this: the
    /// default reads the whole file.
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        self.read_file(path).map(|b| b.len() as u64)
    }
    /// Up to `len` bytes of a file starting at `offset` (fewer at the end of the file).
    fn read_range(&self, path: &str, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
        let b = self.read_file(path)?;
        let a = (offset as usize).min(b.len());
        Ok(b[a..(a + len).min(b.len())].to_vec())
    }
    /// A random-access reader for a media file, so containers are opened without reading the
    /// whole file (web: `Blob` range reads). `None`: the host has none; media are read whole.
    fn reader(&self, _path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        None
    }
    /// File names in a directory (image sequence detection). `None`: the host cannot list
    /// directories; sequences are then found by probing consecutive frame numbers.
    fn list_dir(&self, _dir: &str) -> Option<std::io::Result<Vec<String>>> {
        None
    }
    /// A loader the media pool keeps for reading files later (image sequence frames on demand).
    /// `None`: the frames are read when the sequence is opened.
    fn file_loader(&self) -> Option<filmcraft_media::sequence::FrameLoader> {
        None
    }
    /// Exports are encoded in memory and handed to [`Services::write_file`] (hosts without a
    /// filesystem, e.g. the web: the file is then offered as a download). Otherwise they stream
    /// to the output path.
    fn export_in_memory(&self) -> bool {
        false
    }
    /// Entries of a directory with their kind, size and date (the Media Browser). The default
    /// derives them from [`Services::list_dir`] (every name a file).
    fn list_entries(&self, dir: &str) -> Option<std::io::Result<Vec<media_browser::DirEntry>>> {
        self.list_dir(dir).map(|r| r.map(|names| names.into_iter().map(|name| media_browser::DirEntry { name, ..Default::default() }).collect()))
    }
    /// Drives and network locations (Media Browser ▸ Local Drives / Network).
    fn volumes(&self) -> Vec<media_browser::Volume> {
        Vec::new()
    }
    /// The user's home directory (where the Media Browser starts).
    fn home_dir(&self) -> Option<String> {
        None
    }
}

/// Native filesystem services.
pub struct FsServices;
impl Services for FsServices {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        filmcraft_media::reader::read_regular_file(std::path::Path::new(path))
    }
    fn read_file_bounded(&self, path: &str, max: u64) -> std::io::Result<Vec<u8>> {
        filmcraft_media::reader::read_regular_file_bounded(std::path::Path::new(path), max)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        // Atomic + durable: temp file in the same directory, fsync, rename, fsync the directory.
        filmcraft_format::atomic_write(std::path::Path::new(path), data)
    }
    fn write_file_with(&self, path: &str, fill: &mut dyn FnMut(&mut dyn std::io::Write) -> std::io::Result<()>) -> std::io::Result<()> {
        // streamed into the same atomic temp file, so a failure leaves the old file in place
        filmcraft_format::atomic_write_with(std::path::Path::new(path), |file| {
            let mut out = std::io::BufWriter::new(file);
            fill(&mut out)?;
            std::io::Write::flush(&mut out)
        })
    }
    fn write_file_copy(&self, path: &str, data: &[u8], original: &str) -> std::io::Result<()> {
        filmcraft_format::atomic_write_new_copy(std::path::Path::new(path), data, std::path::Path::new(original))
    }
    fn write_file_new(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        let path = std::path::Path::new(path);
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| std::path::Path::new("."));
        std::fs::create_dir_all(dir).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                std::io::Error::new(std::io::ErrorKind::NotADirectory, format!("{} is not a directory: {error}", dir.display()))
            } else {
                error
            }
        })?;
        match std::fs::symlink_metadata(path) {
            Ok(_) => return Err(std::io::ErrorKind::AlreadyExists.into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        filmcraft_format::atomic_write_new(path, data)
    }
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        let m = std::fs::metadata(path)?;
        if m.is_file() { Ok(m.len()) } else { Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("{path} is not a file"))) }
    }
    fn list_dir(&self, dir: &str) -> Option<std::io::Result<Vec<String>>> {
        let dir = if dir.is_empty() { "." } else { dir };
        Some(std::fs::read_dir(dir).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect()))
    }
    fn file_loader(&self) -> Option<filmcraft_media::sequence::FrameLoader> {
        Some(std::sync::Arc::new(|p: &str| filmcraft_media::reader::read_regular_file(std::path::Path::new(p))))
    }
    /// Media are read in place from the open file: a clip costs its index, not its size.
    #[cfg(any(unix, windows))]
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        Some(filmcraft_media::reader::FileReader::open(std::path::Path::new(path)).map(|r| std::sync::Arc::new(r) as filmcraft_media::SharedReader))
    }
    fn list_entries(&self, dir: &str) -> Option<std::io::Result<Vec<media_browser::DirEntry>>> {
        Some(media_browser::std_list_entries(dir))
    }
    fn volumes(&self) -> Vec<media_browser::Volume> {
        media_browser::std_volumes()
    }
    fn home_dir(&self) -> Option<String> {
        media_browser::std_home_dir()
    }
    fn read_range(&self, path: &str, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(path)?;
        f.seek(SeekFrom::Start(offset))?;
        let mut out = Vec::with_capacity(len);
        f.take(len as u64).read_to_end(&mut out)?;
        Ok(out)
    }
}

/// A point in the undo history (its top step), from [`Session::undo_mark`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UndoMark(Option<usize>);

/// Undo history of whole-project snapshots.
#[derive(Clone, Default)]
pub struct History {
    pub undo: Vec<(String, Arc<Project>)>,
    pub redo: Vec<(String, Arc<Project>)>,
    /// Labels of all applied states, oldest first (History panel).
    pub limit: usize,
    /// Key of the last [`Session::edit_merged`] step: a continuous gesture (a fader drag) with the
    /// same key folds into that one undo step.
    pub merge_key: Option<String>,
    /// When undo steps were made, undone and redone, oldest first (the last
    /// [`History::LOG_MAX`]; `history.list` `log`, the feedback bundle).
    pub log: Vec<HistoryEvent>,
    /// Set while [`Session::one_undo_step`] runs: how many undo steps there were before it. The
    /// first edit after them adds a step, and every later one folds into it.
    one_step_from: Option<usize>,
}

/// One entry of [`History::log`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HistoryEvent {
    /// Milliseconds since the Unix epoch.
    pub unix_ms: u64,
    /// `edit`, `group` (several edits made one step), `undo` or `redo`.
    pub action: &'static str,
    pub label: String,
}

impl History {
    /// Most entries [`History::log`] keeps.
    pub const LOG_MAX: usize = 500;
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    /// Record an undo-history event now.
    pub fn record(&mut self, action: &'static str, label: &str) {
        let unix_ms = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)).unwrap_or(0);
        self.log.push(HistoryEvent { unix_ms, action, label: label.chars().take(200).collect() });
        if self.log.len() > Self::LOG_MAX {
            let extra = self.log.len() - Self::LOG_MAX;
            self.log.drain(..extra);
        }
    }
    /// The History panel's Delete Redoable Actions: removes every step that Redo would bring
    /// back. The project and the undo steps stay as they are. Returns how many steps were removed.
    pub fn delete_redoable(&mut self) -> usize {
        let n = self.redo.len();
        self.redo.clear();
        n
    }
    /// The History panel's Clear History: removes every undo and redo step. The project stays as
    /// it is. Returns how many steps were removed.
    pub fn clear(&mut self) -> usize {
        let n = self.undo.len() + self.redo.len();
        self.undo.clear();
        self.redo.clear();
        self.merge_key = None;
        n
    }
}

/// Source patching / track targeting (the track header "V1/A1" source buttons + target toggles).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Targeting {
    /// Timeline tracks targeted for navigation / paste / match frame.
    pub targeted: Vec<TrackId>,
    /// Destination track for the source's video (source patch), None = unpatched.
    pub video_dest: Option<TrackId>,
    pub audio_dest: Option<TrackId>,
}

/// A gap on one track of the active sequence (see [`EditorState::gap_selection`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GapSelection {
    pub track: TrackId,
    pub range: TimeRange,
}

/// An effect of a clip (`effects.select`): its id and which of the clip's effects with that id it
/// is (0 = the first). Not its index, which applying an effect shifts (standard effects go first).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectSel {
    pub clip: ClipId,
    pub effect: String,
    pub instance: usize,
}

impl EffectSel {
    /// The selection of `effects[index]` of `clip`.
    pub fn of(clip: ClipId, effects: &[filmcraft_project::EffectInstance], index: usize) -> Option<Self> {
        let id = &effects.get(index)?.effect;
        let instance = effects.iter().take(index).filter(|e| &e.effect == id).count();
        Some(Self { clip, effect: id.clone(), instance })
    }

    /// Where the selected effect is in the clip's `effects`.
    pub fn index(&self, effects: &[filmcraft_project::EffectInstance]) -> Option<usize> {
        effects.iter().enumerate().filter(|(_, e)| e.effect == self.effect).nth(self.instance).map(|(i, _)| i)
    }
}

/// Editing state that commands depend on (not project data, but headless-relevant).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditorState {
    pub active_sequence: Option<ItemId>,
    /// Playhead per sequence.
    pub playheads: std::collections::BTreeMap<ItemId, Tick>,
    /// Item loaded in the Source monitor and its playhead (media time).
    pub source_item: Option<ItemId>,
    pub source_playhead: Tick,
    /// Clips opened in the Source monitor, most recent first: the Source panel's list of recent
    /// clips (#313). Kept up to date after every command; items gone from the project drop out.
    #[serde(default)]
    pub source_history: Vec<ItemId>,
    /// Selected timeline items.
    pub selection: Vec<ClipId>,
    /// Selected project panel items.
    pub project_selection: Vec<ItemId>,
    pub targeting: std::collections::BTreeMap<ItemId, Targeting>,
    pub snapping: bool,
    pub linked_selection: bool,
    /// The Timeline's "Insert and overwrite sequences as nests or individual clips" toggle, turned
    /// off: a sequence edits in as its clips instead of one nested clip.
    #[serde(default)]
    pub sequences_as_clips: bool,
    /// Lined Script tab identities, independent of document edits.
    #[serde(default)]
    pub script_tabs: filmcraft_project::ScriptTabsView,
    /// Open sequences (timeline tabs), in tab order.
    pub open_sequences: Vec<ItemId>,
    /// How each sequence is shown in the Timeline panel (zoom, scroll, track heights): every
    /// sequence keeps its own. The frontend writes the active sequence's view here as it changes
    /// and takes a sequence's view from here when it becomes the active one.
    #[serde(default)]
    pub timeline_views: std::collections::BTreeMap<ItemId, filmcraft_project::SequenceView>,
    /// Timeline clipboard (serialized track items with their relative track index).
    #[serde(skip)]
    pub clipboard: Vec<(TrackKind, usize, filmcraft_project::TrackItem)>,
    /// Goes up with every copy or cut that replaces the clipboard, so a window can tell that one
    /// came while it was open (Paste Attributes).
    #[serde(skip)]
    pub clipboard_copies: u64,
    /// The Paste Attributes parameters kept for the clips on the clipboard ("Don't show until
    /// next copy"): the next pastes from the menu use them without asking. Copying or cutting
    /// forgets them (upstream FilmCraft 6ed8e4daa).
    #[serde(skip)]
    pub attribute_choice: Option<serde_json::Value>,
    pub default_video_transition: String,
    pub default_audio_transition: String,
    /// Selected edit points (trim mode).
    #[serde(default)]
    pub edit_points: Vec<trim::EditPoint>,
    /// Trim Monitor Out/In shift counters for the selected edit point.
    #[serde(default)]
    pub trim_shift: trim::TrimShift,
    /// Selected captions (caption tracks / Captions panel).
    #[serde(default)]
    pub caption_selection: Vec<ClipId>,
    /// Selected transitions (clicked in the Timeline): Effect Controls shows one, Delete removes
    /// them. Selecting clips clears it and selecting transitions clears the clip selection.
    #[serde(default)]
    pub transition_selection: Vec<filmcraft_project::TransitionId>,
    /// The selected gap (#648, #668): empty time on one track, clicked in the Timeline, from the
    /// end of a clip (or the sequence start) up to the next clip. Delete, Backspace and Ripple
    /// Delete close it. Selecting clips, transitions or edit points clears it, and so does an edit
    /// that changes the gap.
    #[serde(default)]
    pub gap_selection: Option<GapSelection>,
    /// Selected layers (indices among the graphic layers, 0 = back) of the selected graphic clip.
    #[serde(default)]
    pub graphic_layers: Vec<usize>,
    /// The mask being edited on the Program monitor (Effect Controls selection).
    #[serde(default)]
    pub selected_mask: Option<masks::MaskSel>,
    /// The effect selected in Effect Controls (its header or one of its properties): Motion and
    /// Transform show their handles on the Program monitor. Selecting a mask clears it, and
    /// selecting an effect clears the mask selection.
    #[serde(default)]
    pub selected_effect: Option<EffectSel>,
    /// Multi-Camera Audio Follows Video: switching a multi-camera clip's angle switches its linked
    /// audio clips too.
    #[serde(default)]
    pub multicam_audio_follows_video: bool,
    /// Multi-Camera view settings: grid layout and page, selection order, preview monitor,
    /// playback quality, transmit.
    #[serde(default)]
    pub multicam_view: multicam::MulticamView,
    /// Audio Clip Mixer automation mode per audio track (track id → mode; missing = Read):
    /// Latch / Touch / Write record the clip Volume and Panner moves as clip keyframes.
    #[serde(default)]
    pub clip_mixer_modes: std::collections::BTreeMap<u64, filmcraft_project::AutomationMode>,
    /// Sequence ▸ Selection Follows Playhead: moving the playhead selects the clips under it on
    /// targeted tracks.
    #[serde(default)]
    pub selection_follows_playhead: bool,
    /// Sequence ▸ Show Through Edits: the timeline marks cuts between continuous pieces of a clip.
    #[serde(default)]
    pub show_through_edits: bool,
    /// Timeline Display Settings ▸ Show Duplicate Frame Markers: a stripe along the bottom of a
    /// clip under the media frames another clip also shows.
    #[serde(default)]
    pub show_duplicate_frame_markers: bool,
    /// Markers ▸ Ripple Sequence Markers: ripple edits move (and delete) sequence markers too.
    #[serde(default)]
    pub ripple_sequence_markers: bool,
    /// Markers ▸ Copy Paste Includes Sequence Markers.
    #[serde(default)]
    pub copy_paste_sequence_markers: bool,
    /// Marker colours hidden in the Markers panel (Show All Marker Colors clears this).
    #[serde(default)]
    pub hidden_marker_colors: Vec<filmcraft_project::Label>,
    /// Exact custom marker colours hidden in the Markers panel (Show All Marker Colors clears
    /// this too).
    #[serde(default)]
    pub hidden_custom_marker_colors: Vec<filmcraft_project::HexColor>,
    /// Sequence markers copied with the clipboard clips (start relative to the copied range).
    #[serde(skip)]
    pub clipboard_markers: Vec<filmcraft_project::Marker>,
    /// Transitions copied with the clipboard clips (#3450): those whose every clip is copied, with
    /// their track kind and relative track index (start relative to the copied range, `from`/`to`
    /// still the copied clips' original ids).
    #[serde(skip)]
    pub clipboard_transitions: Vec<(TrackKind, usize, filmcraft_project::Transition)>,
    /// Captions copied from the Timeline, with their caption track's index (starts relative to the
    /// copied range). Copying clips empties it and copying captions empties `clipboard`, so Paste
    /// places whichever was copied last.
    #[serde(skip)]
    pub caption_clipboard: Vec<(usize, filmcraft_project::Caption)>,
    /// The last Edit ▸ Find… (Find Next continues it).
    #[serde(default)]
    pub find: Option<project_tools::FindState>,
    /// View ▸ Platform Safe Zones (`view.safeZones`): the platform whose interface the Program
    /// monitor outlines over a vertical picture.
    #[serde(default)]
    pub safe_zones: Option<safe_zones::Platform>,
}

/// Events for frontends (drained each frame).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Event {
    ProjectChanged {
        revision: u64,
    },
    Toast {
        message: String,
        error: bool,
    },
    OpenSequence(ItemId),
    OpenSource(ItemId),
    /// Show this item in the Source monitor without moving keyboard focus to it
    /// (`source.open {focus: false}`, a Script mark cue).
    CueSource(ItemId),
    /// Show this item in the Project panel (Reveal in Project).
    RevealInProject(ItemId),
}

pub struct Session {
    pub project: Arc<Project>,
    /// Changes only when a different document is installed, never on an ordinary edit.
    pub(crate) document_epoch: u64,
    /// Identity of the installed project: replaced whenever a different project is installed
    /// (new, demo, open, recover, close), never on an ordinary edit. Frontends compare it with
    /// `Arc::ptr_eq` to drop per-document state (Script selections, edits and clipboards).
    pub project_instance: Arc<()>,
    pub history: History,
    pub revision: u64,
    pub saved_revision: u64,
    pub path: Option<String>,
    pub state: EditorState,
    pub media: Arc<MediaPool>,
    pub services: Arc<dyn Services>,
    pub events: Vec<Event>,
    /// Commands executed (for macros/debugging): (id, params).
    pub journal: Vec<(String, Value)>,
    /// Background jobs (exports, render previews…).
    pub jobs: Vec<Job>,
    /// Export job → the offline items it drew the slate for, filled when the export finishes
    /// (#1054; `offlineMedia` in `file.exportMedia` and queue results).
    pub export_offline: std::collections::HashMap<u64, Arc<std::sync::Mutex<Vec<media_pool::OfflineMedia>>>>,
    /// What the caption file an export wrote beside its media could not hold, by export job
    /// (`captionWarnings`): only the exports that lost something.
    pub export_captions: std::collections::HashMap<u64, Vec<String>>,
    /// Export jobs started outside the queue → the files they write, while they run (AV548).
    pub(crate) export_writes: Vec<(u64, export_outputs::Outputs)>,
    /// User preferences (`prefs.*` commands) and where they persist (None = not persisted).
    pub prefs: autosave::Preferences,
    pub prefs_path: Option<std::path::PathBuf>,
    /// Auto-save ring + crash-recovery journal (native frontends start it; None = off).
    pub persistence: Option<autosave::Persistence>,
    /// Folders that hold versions of replaced projects, newest last: the only places besides the
    /// open project's own where `file.listAutoSaves` looks.
    pub(crate) snapshot_dirs: Vec<std::path::PathBuf>,
    /// Schema version of the file at `path` as found on disk (older = upgraded on load; the first
    /// save over it keeps a backup of the original). [`filmcraft_format::OLDEST_SCHEMA`] after a
    /// crash recovery, which doesn't read that file.
    pub loaded_schema: u32,
    /// The project file as this session last read or wrote it: (path, fingerprint). The recovery
    /// journal records it, so a later launch can tell whether the file was saved again (by
    /// FilmCraft or another program) after the snapshot before offering to recover over it.
    pub based_on: Option<(String, autosave::FileStamp)>,
    /// Render preview files + render-bar segments (shared with the frontend's frame workers).
    pub previews: Arc<previews::PreviewStore>,
    /// Audio Track Mixer automation pass in progress.
    pub mixrec: mixer::Recorder,
    /// Multi-camera live switching pass in progress.
    pub mcrec: multicam::Recorder,
    /// Voice-over recording: the input device and the take in progress.
    pub voiceover: voiceover::VoiceOver,
    /// The last `tts.preview` result, for the host to play (Text to Speech ▸ Preview).
    pub tts_preview: Option<Arc<filmcraft_tts::Audio>>,
    /// Synthesized narrations (`tts.render` fills it from a background job).
    pub tts_cache: narration::SynthCache,
    /// Synthesized narrations on disk, across sessions (`<data dir>/narration-cache`); None = off.
    /// Native frontends turn it on ([`Session::use_narration_cache`]).
    pub tts_disk: Option<filmcraft_tts::cache::DiskCache>,
    /// Dynamic (J/K/L) trimming and trim-mode loop playback in progress.
    pub trim_play: trim::TrimPlayback,
    /// Keyboard shortcuts (active bindings, presets; `shortcuts.*` commands).
    pub shortcuts: shortcuts::Shortcuts,
    /// Missing / offline media found by the last scan (Link Media dialog).
    pub offline: relink::OfflineState,
    /// Proxy / ingest / project-manager jobs whose results still have to be applied to the project.
    pub media_jobs: Vec<proxies::PendingJob>,
    /// Mask tracking jobs whose keyframes are still being written.
    pub mask_jobs: Vec<masks::PendingTrack>,
    /// Scene Edit Detection jobs whose results are applied when they finish.
    pub scene_jobs: Vec<scene_detect::PendingScene>,
    /// Scene Edit Detection job → the cuts it found (`sceneCuts` in `jobs.list`).
    pub(crate) scene_cuts: std::collections::BTreeMap<u64, serde_json::Value>,
    /// Auto Reframe analyses whose keyframes are written when they finish (`sequence.autoReframe`,
    /// `clip.autoReframe`), and what the finished ones made.
    pub reframes: reframe::Reframes,
    /// 360° analyses (`clip.stabilize360`, `clip.follow360`) whose keyframes are written when they
    /// finish, and what the finished ones made.
    pub vr360: vr360::Vr360Jobs,
    /// Upscale and Restore jobs (`media.upscale`) whose copies are attached when they finish.
    pub upscales: upscale::Upscales,
    /// Remove Room Echo jobs (`audio.dereverb`) whose copies are attached when they finish.
    pub dereverbs: dereverb::Dereverbs,
    /// Keep / Remove Speakers analyses (`audio.keepSpeakers`) written into clips when they finish.
    pub keep_speakers: keep_speakers::KeepJobs,
    /// Files whose sound is processed in the background (`audio.enhanceFile`), and what was answered.
    pub voice_files: file_job::FileJobs,
    /// Separate Voices jobs (`audio.separateVoices`): what the finished ones wrote.
    pub separations: separate_voices::Separations,
    /// Smooth Slow Motion jobs (`media.interpolate`) whose copies are attached when they finish.
    pub interpolations: interpolate::Interpolations,
    /// Remove Object jobs (`clip.removeObject`) whose copies are attached when they finish.
    pub removals: remove_object::Removals,
    /// People cut out of clips (`clip.cutOut` and its effects): a stand-in cutter for tests.
    pub cutouts: cutout::Cutouts,
    /// Speech understanding jobs (`media.understandSpeech`) whose transcripts and analyses are
    /// stored when they finish, and what the finished ones found.
    pub speech_jobs: speech_understand::Understandings,
    /// Motion tracking jobs (`track.create`, `track.refine`, `track.blurObject`…) whose tracks are
    /// saved when they finish, and what the finished ones made.
    pub motion_tracks: motion_track::MotionTracks,
    /// Automatic privacy blur jobs (`clip.autoRedact`, `sequence.autoRedact`) whose masks are
    /// written when they finish, what the finished ones made, and the host's vision check.
    pub redacts: redact::Redacts,
    /// Scene index jobs (`media.analyzeScenes`) whose indexes are stored when they finish, what
    /// the finished ones made, the scene models and the scene cache.
    pub scenes: scenes::Scenes,
    /// Neural music generations whose WAV is placed when their job finishes (`music.generateNeural`).
    pub neural_music: music_neural::NeuralMusic,
    /// Generations by local tools whose files are imported and placed when their job finishes
    /// (`generate.*`).
    pub generation: generate::Generation,
    /// Dub packs (`dub.*`): the host's translator, test hooks, finished jobs' outcomes.
    pub dub: dub::Dubs,
    /// Motion graphics renders by RAEA whose results are imported and placed when their job
    /// finishes (`motion.render`), and what the finished ones made.
    pub motion_renders: motion_graphics::MotionRenders,
    /// Motion filmstrip jobs (`sequence.motionStrips`) and what the finished ones made.
    pub motion_strips: motion_strips::StripJobs,
    /// Waits for review comments (`review.inbox` with `job: true`) and what the finished ones
    /// answered.
    pub review: review::ReviewJobs,
    /// The SoundFont generated music plays on, loaded once (`music.useSoundfont`, `soundfont`).
    pub soundfonts: soundfonts::SoundFonts,
    /// The latest `music.preview`, for the host to play and `audio.generate` to place.
    pub music_preview: music_preview::MusicPreview,
    /// Effect presets (built-in + the user's, persisted in the data directory).
    pub presets: presets::PresetLibrary,
    /// User-saved caption track styles, persisted in the data directory.
    pub caption_style_presets: captions::CaptionStyleLibrary,
    /// Caption style copied for use on another track in this session.
    pub caption_style_clipboard: Option<filmcraft_project::CaptionStyle>,
    /// Export presets (built-in + the user's, persisted in the data directory) and favourites.
    pub export_presets: export_tools::ExportPresetLibrary,
    /// The export queue (session state, not saved with the project).
    pub export_queue: export_tools::ExportQueue,
    /// Exports run a batch at a time by [`Session::pump_jobs`] (hosts without threads: web).
    pub stepped: Vec<SteppedJob>,
    /// Speech recogniser for `transcript.generate` (None = the Whisper model named by the command,
    /// feature `whisper`). Hosts and tests install one here.
    pub transcriber: Option<Arc<dyn filmcraft_speech::Transcriber>>,
    /// What hears a Malayalam narration for its strict check (`tts.create` … `check`; None = the
    /// Malayalam speech model, `filmcraft_speech::models::MALAYALAM_MODEL`, when downloaded).
    /// Hosts and tests install one here.
    pub narration_hearer: Option<Arc<dyn filmcraft_tts::heard::Hearer>>,
    /// The strict check's second opinion on Malayalam narration (None = IndicWhisper,
    /// `filmcraft_speech::models::INDICWHISPER_ML`, when downloaded). Hosts and tests install one.
    pub narration_second: Option<Arc<dyn filmcraft_tts::heard::Hearer>>,
    /// The strict check's voice gate (None = the speaker model against the cloned voice's
    /// sample, when downloaded). Hosts and tests install one.
    pub narration_voice: Option<Arc<dyn filmcraft_tts::heard::VoiceMatch>>,
    /// Uploads to Google Photos for `photos.upload` (None = not available: the command is
    /// disabled). Hosts install filmcraft-gphotos' uploader here; tests a fake.
    pub photos: Option<Arc<dyn photos::PhotosUploader>>,
    /// Insta360 footage (`insta360.*`): the host's finder and Insta360 Studio driver (None = not
    /// available: the commands are disabled; hosts install filmcraft-insta360's, tests a fake).
    pub insta360: Option<Arc<dyn insta360::Insta360Host>>,
    /// Its running downloads and what the finished ones fetched.
    pub insta360_jobs: insta360::Jobs,
    /// Where provenance looks for what the project lost and what it can ask (`provenance.*`):
    /// FrameAtlas's catalogue (None: not connected), the picker's download cache.
    pub provenance: provenance_scan::ProvenanceState,
    /// Upload job → its new media item, filled when the job finishes (`upload` in `jobs.list`).
    pub photo_uploads: std::collections::HashMap<u64, photos::UploadOutcome>,
    /// Places from Google Photos (`photos.locations`): the host's locator (None = not
    /// available: the command is disabled; hosts install filmcraft-automation's, tests a fake)
    /// and what its jobs answered (`locations` in `jobs.list`).
    pub photo_locations: photo_locations::LocationsState,
    /// `photos.fetch` job → what it downloaded (`fetch` in `jobs.list`).
    pub(crate) photo_fetches: std::collections::BTreeMap<u64, photos_readback::FetchOutcome>,
    /// Voice lab job → what it found (`voice` in `jobs.list`).
    pub(crate) voice_tests: std::collections::BTreeMap<u64, Arc<std::sync::Mutex<Option<serde_json::Value>>>>,
    /// YouTube (`youtube.*`): the host's publisher (None = not available: the commands are
    /// disabled; hosts install filmcraft-youtube's, tests a fake) and what its jobs answered.
    pub youtube: youtube::YouTubeState,
    /// Instagram (`instagram.*`): the host's publisher (None = not available: the commands are
    /// disabled; hosts install filmcraft-instagram's, tests a fake) and what its jobs answered.
    pub instagram: instagram::InstagramState,
    /// Destinations (`publish.*`): the fixed-copy jobs' answers (`publish` in `jobs.list`).
    pub publish: publish::PublishState,
    /// AutoCut showcases (`autocut.*`): the host that runs their jobs (None = not available),
    /// the command port the jobs edit through, and what they made.
    pub autocut: autocut::AutoCut,
    /// Sharing video templates (`template.install {url}`): the host's fetcher (None: links are not installed).
    pub sharing: video_template_share::Sharing,
    /// Recipes (`recipe.*`): the host's AutoCut planner for intent steps, the runs' outcomes, the recording.
    pub recipes: recipes::Recipes,
    /// The Events panel log: failed commands, job results, auto-save errors, messages.
    pub log: panels::EventLog,
    /// Media Browser navigation (directory, back / forward history, selected files).
    pub browser: media_browser::BrowserState,
    /// Nesting depth of [`Session::execute`] (commands that run other commands).
    exec_depth: u32,
    /// Why the last command that was to make a graphic clip made none (`graphics.newText` on a
    /// track that is not free): until a clip is made or the selection changes, commands that
    /// style a graphic take only the `clip` they are given — never the clip under the playhead.
    pub(crate) lost_graphic: Option<String>,
    /// Each media file's size and modification time when last seen (Settings ▸ Media ▸
    /// Automatically refresh growing files, [`media_watch`]).
    pub media_stamps: std::collections::HashMap<String, media_watch::Stamp>,
    /// The stamps being taken on a worker thread ([`Session::start_media_scan`]).
    pub media_scan: Option<media_watch::MediaScan>,
    /// Choices `autocut.deal` dealt (kind → id) since the last fingerprint recorded in the taste
    /// history (`autocut.fingerprint {record: true}` records them with the video and clears them).
    pub taste_deals: std::collections::BTreeMap<String, String>,
}

/// An export advanced a batch at a time on the host's thread ([`Session::pump_jobs`]).
pub struct SteppedJob {
    pub job: u64,
    pub exporter: filmcraft_export::Exporter,
    pub provider: media_pool::PoolProvider,
    pub progress: Arc<filmcraft_export::Progress>,
    pub result: Arc<std::sync::Mutex<Option<std::result::Result<filmcraft_export::Report, String>>>>,
}

/// A background job with shared progress.
#[derive(Clone)]
pub struct Job {
    pub id: u64,
    pub label: String,
    pub progress: Arc<filmcraft_export::Progress>,
    pub result: Arc<std::sync::Mutex<Option<std::result::Result<filmcraft_export::Report, String>>>>,
}

#[cfg(test)]
#[path = "../build/configuration.rs"]
mod build_configuration_tests;

impl Job {
    pub fn to_json(&self) -> Value {
        use std::sync::atomic::Ordering;
        let res = self.result.lock().unwrap_or_else(|e| e.into_inner()).clone();
        serde_json::json!({
            "id": self.id,
            "label": self.label,
            "progress": self.progress.fraction(),
            // seconds left at the job's recent speed; null until it can tell
            "etaSeconds": self.progress.eta().map(|d| d.as_secs_f64()),
            "done": self.progress.done.load(Ordering::Relaxed),
            "total": self.progress.total.load(Ordering::Relaxed),
            "status": self.progress.status.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            "finished": res.is_some(),
            "cancelRequested": self.progress.cancel.load(Ordering::Relaxed),
            "result": match res { Some(Ok(r)) => serde_json::to_value(r).unwrap_or_default(), Some(Err(e)) => serde_json::json!({"error": e}), None => Value::Null },
        })
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new(Arc::new(FsServices))
    }
}

impl Session {
    /// Changes only when a different document is installed (open, new, revert…), never on an
    /// ordinary edit: a dialog bound to the open project closes when it changes.
    pub fn document_epoch(&self) -> u64 {
        self.document_epoch
    }

    pub fn new(services: Arc<dyn Services>) -> Self {
        Self {
            project: Arc::new(Project::new("Untitled")),
            document_epoch: 0,
            project_instance: Arc::new(()),
            history: History { limit: 200, ..Default::default() },
            revision: 1,
            saved_revision: 1,
            path: None,
            state: EditorState {
                snapping: true,
                linked_selection: true,
                default_video_transition: "cross_dissolve".into(),
                default_audio_transition: "constant_power".into(),
                ..Default::default()
            },
            media: Arc::new(MediaPool::default()),
            services,
            events: Vec::new(),
            journal: Vec::new(),
            jobs: Vec::new(),
            export_offline: Default::default(),
            export_captions: Default::default(),
            export_writes: Vec::new(),
            prefs: Default::default(),
            prefs_path: None,
            persistence: None,
            snapshot_dirs: Vec::new(),
            loaded_schema: filmcraft_format::SCHEMA_VERSION,
            based_on: None,
            previews: Arc::new(previews::PreviewStore::temp()),
            mixrec: Default::default(),
            mcrec: Default::default(),
            voiceover: Default::default(),
            tts_preview: None,
            tts_cache: Default::default(),
            tts_disk: None,
            trim_play: Default::default(),
            shortcuts: shortcuts::Shortcuts::new(),
            offline: Default::default(),
            media_jobs: Vec::new(),
            mask_jobs: Vec::new(),
            scene_jobs: Vec::new(),
            scene_cuts: Default::default(),
            reframes: Default::default(),
            vr360: Default::default(),
            upscales: Default::default(),
            dereverbs: Default::default(),
            keep_speakers: Default::default(),
            voice_files: Default::default(),
            separations: Default::default(),
            interpolations: Default::default(),
            removals: Default::default(),
            cutouts: Default::default(),
            speech_jobs: Default::default(),
            motion_tracks: Default::default(),
            redacts: Default::default(),
            scenes: Default::default(),
            neural_music: Default::default(),
            generation: Default::default(),
            dub: Default::default(),
            motion_renders: Default::default(),
            motion_strips: Default::default(),
            review: Default::default(),
            soundfonts: Default::default(),
            music_preview: Default::default(),
            presets: Default::default(),
            caption_style_presets: Default::default(),
            caption_style_clipboard: None,
            export_presets: Default::default(),
            export_queue: Default::default(),
            stepped: Vec::new(),
            transcriber: None,
            narration_hearer: None,
            narration_second: None,
            narration_voice: None,
            photos: None,
            insta360: None,
            insta360_jobs: Default::default(),
            provenance: Default::default(),
            photo_uploads: Default::default(),
            photo_locations: Default::default(),
            photo_fetches: Default::default(),
            voice_tests: Default::default(),
            youtube: Default::default(),
            instagram: Default::default(),
            publish: Default::default(),
            autocut: Default::default(),
            sharing: Default::default(),
            recipes: Default::default(),
            log: Default::default(),
            browser: Default::default(),
            exec_depth: 0,
            lost_graphic: None,
            media_stamps: Default::default(),
            media_scan: None,
            taste_deals: Default::default(),
        }
    }

    /// Advance stepped jobs ([`SteppedJob`]) for up to `budget` (at least one step). Returns
    /// whether jobs remain. A job whose media is still loading waits for the next call.
    pub fn pump_jobs(&mut self, budget: std::time::Duration) -> bool {
        export_tools::pump_queue(self, false);
        let t0 = web_time::Instant::now();
        while let Some(j) = self.stepped.first_mut() {
            match j.exporter.step(&j.provider, &j.progress) {
                Ok(filmcraft_export::Step::Progress) => {}
                Ok(filmcraft_export::Step::Pending) => return true,
                Ok(filmcraft_export::Step::Done(mut r)) => {
                    r.warnings.extend(j.provider.undecoded());
                    *j.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(r));
                    self.stepped.remove(0);
                }
                Err(e) => {
                    let e = e.to_string();
                    *j.progress.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
                    j.progress.finished.store(true, std::sync::atomic::Ordering::Relaxed);
                    *j.result.lock().unwrap_or_else(|x| x.into_inner()) = Some(Err(e));
                    self.stepped.remove(0);
                }
            }
            if t0.elapsed() >= budget {
                break;
            }
        }
        !self.stepped.is_empty() || self.export_queue.is_active()
    }

    /// Start auto-save and the crash-recovery journal (native frontends). Loads preferences from
    /// the data directory and finds unsaved changes left by sessions that died
    /// ([`Session::recovery_candidates`]).
    pub fn start_autosave(&mut self, cfg: autosave::AutosaveConfig) -> std::io::Result<()> {
        let prefs_path = cfg.data_dir.join("preferences.json");
        self.prefs = autosave::Preferences::load(&prefs_path);
        self.prefs.apply_hardware_decoding();
        self.media.set_use_proxies(self.prefs.media.enable_proxies);
        self.shortcuts.set_dir(&cfg.data_dir);
        self.presets.set_dir(&cfg.data_dir);
        self.caption_style_presets.set_dir(&cfg.data_dir);
        self.export_presets.set_dir(&cfg.data_dir);
        self.use_narration_cache(&cfg.data_dir);
        self.use_redaction_cache(&cfg.data_dir);
        self.use_scene_cache(&cfg.data_dir);
        self.prefs_path = Some(prefs_path);
        self.apply_media_cache();
        self.persistence = Some(autosave::Persistence::start(&cfg, self.prefs.auto_save.clone())?);
        self.sync_persistence();
        Ok(())
    }

    /// Keep synthesized narrations in `<data_dir>/narration-cache` (2 GB, least recently used
    /// out first), so `tts.create` / `tts.render` read a script once across sessions.
    pub fn use_narration_cache(&mut self, data_dir: &std::path::Path) {
        self.tts_disk = Some(filmcraft_tts::cache::DiskCache::in_data_dir(data_dir));
    }

    /// Keep what `clip.autoRedact` finds in `<data_dir>/redact-cache` (512 MB, least recently
    /// used out first), so redacting the same footage again decodes and asks almost nothing
    /// ([`redact_cache`]).
    pub fn use_redaction_cache(&mut self, data_dir: &std::path::Path) {
        self.redacts.cache = Some(Arc::new(redact_cache::RedactCache::in_data_dir(data_dir)));
    }

    /// Keep scene indexes in `<data_dir>/scene-cache` (by file content, settings and models), so
    /// `media.analyzeScenes` indexes the same footage once ([`scenes`]).
    pub fn use_scene_cache(&mut self, data_dir: &std::path::Path) {
        self.scenes.cache = Some(Arc::new(scenes::cache_in(data_dir)));
    }

    /// Clean shutdown: flush and stop the worker. Unsaved changes stay in the journal (offered on
    /// the next launch); otherwise the session's journal directory is removed.
    pub fn shutdown(&mut self) {
        self.sync_persistence();
        if let Some(p) = self.persistence.take() {
            p.close();
        }
    }

    pub fn recovery_candidates(&self) -> &[autosave::RecoveryCandidate] {
        self.persistence.as_ref().map(|p| p.candidates.as_slice()).unwrap_or(&[])
    }

    /// Tell the worker about the current project state if it changed (cheap: an `Arc` clone and a
    /// channel send; serialization happens on the worker). Called after every command.
    pub fn sync_persistence(&mut self) {
        let dirty = self.is_dirty();
        let Some(p) = self.persistence.as_mut() else { return };
        // (a fingerprint of another file than the current one is no base)
        let based_on = self.based_on.as_ref().filter(|(at, _)| self.path.as_deref() == Some(at.as_str())).map(|(_, stamp)| stamp.clone());
        let cur = autosave::Sent { revision: self.revision, saved_revision: self.saved_revision, path: self.path.clone(), based_on };
        if p.last_sent.as_ref() == Some(&cur) {
            return;
        }
        if dirty {
            p.send_dirty(autosave::Snapshot {
                project: self.project.clone(),
                media: self.media.clone(),
                revision: self.revision,
                path: self.path.clone(),
                based_on: cur.based_on.clone(),
                loaded_schema: self.loaded_schema,
                epoch: self.document_epoch,
            });
        } else {
            p.send_clean();
        }
        p.last_sent = Some(cur);
    }

    /// Apply worker notifications (call regularly, e.g. once per UI frame). Also applies the
    /// results of finished proxy / ingest jobs, and runs the commands showcase jobs sent over the
    /// command port ([`Session::pump_port`]).
    pub fn poll_persistence(&mut self) {
        // what background jobs (AutoCut showcases) asked the session to run
        self.pump_port(std::time::Duration::from_millis(8));
        proxies::poll(self);
        masks::poll(self);
        scene_detect::poll(self);
        reframe::poll(self);
        vr360::poll(self);
        insta360::poll(self);
        upscale::poll(self);
        dereverb::poll(self);
        keep_speakers::poll(self);
        voice_fx::poll(self);
        separate_voices::poll(self);
        interpolate::poll(self);
        remove_object::poll(self);
        speech_understand::poll(self);
        motion_track::poll(self);
        redact::poll(self);
        scenes::poll(self);
        music_neural::poll(self);
        generate::poll(self);
        motion_graphics::poll(self);
        provenance_restore::poll(self);
        photo_locations::poll(self);
        export_tools::pump_queue(self, false);
        panels::log_jobs(self);
        if self.persistence.is_none() {
            return;
        }
        self.apply_worker_events();
        self.sync_persistence();
    }

    /// What the auto-save worker did since the last call: a project file it saved is this
    /// session's own save.
    pub(crate) fn apply_worker_events(&mut self) {
        let Some(p) = self.persistence.as_mut() else { return };
        for ev in p.drain_events() {
            match ev {
                autosave::WorkerEvent::SavedProject { path, revision, based_on, schema, epoch }
                    if epoch == self.document_epoch && self.path.as_deref() == Some(path.as_str()) =>
                {
                    self.loaded_schema = schema;
                    if revision > self.saved_revision && revision <= self.revision {
                        self.saved_revision = revision;
                        self.based_on = Some((path, based_on));
                    }
                }
                autosave::WorkerEvent::Error(m) => {
                    self.log.push(panels::Level::Error, "autosave", m.clone());
                    self.events.push(Event::Toast { message: m, error: true });
                }
                _ => {}
            }
        }
    }

    /// Whether the project's own file no longer holds what this session last read or wrote there.
    /// A missing file is no change (nothing would be lost), nor is a file only its times changed
    /// of. False when the session never read or wrote it (nothing to compare with).
    fn project_file_changed(&self) -> bool {
        let Some(path) = self.path.as_deref() else { return false };
        self.based_on.as_ref().is_some_and(|(at, stamp)| at == path && autosave::changed_since(&*self.services, path, stamp))
    }

    /// Replace preferences (persisting them and updating the worker).
    pub fn set_prefs(&mut self, p: autosave::Preferences) -> std::io::Result<()> {
        let cache_changed = self.prefs.media_cache != p.media_cache;
        // the decoder switch is process-wide: set only when this setting changed, so another
        // preference changing never undoes it
        let decoding_changed = self.prefs.playback.hardware_decoding != p.playback.hardware_decoding;
        self.prefs = p;
        if decoding_changed {
            self.prefs.apply_hardware_decoding();
        }
        if cache_changed {
            self.apply_media_cache();
        }
        if self.media.use_proxies() != self.prefs.media.enable_proxies {
            self.media.set_use_proxies(self.prefs.media.enable_proxies);
            self.bump_view();
        }
        if let Some(w) = &self.persistence {
            w.set_prefs(self.prefs.auto_save.clone());
        }
        match &self.prefs_path {
            Some(path) => self.prefs.save(path),
            None => Ok(()),
        }
    }

    /// Keep render previews next to the saved project (moves an unsaved project's previews).
    pub fn previews_follow_path(&mut self) {
        if let Some(p) = &self.path
            && !cfg!(target_arch = "wasm32")
        {
            self.previews.move_to(project_tools::previews_dir(self).unwrap_or_else(|| previews::dir_for_project(p)));
        }
    }

    /// A change of what the project *looks like* that isn't an edit (proxies toggled): bumps the
    /// revision so frame caches refresh, without marking a clean project as modified.
    pub fn bump_view(&mut self) {
        let clean = !self.is_dirty();
        self.bump();
        if clean {
            self.saved_revision = self.revision;
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved_revision
    }

    /// Import the files a launch was asked to open (`filmcraft clip.mp4`). Opening a file just to look at
    /// it is not an edit: a fresh project (the demo or an empty one, with no file of its own) that was
    /// clean stays clean, so closing the window right away does not ask to save. A project opened from a
    /// file, or one with unsaved changes, stays modified: the import is not on disk.
    pub fn import_startup_media(&mut self, paths: &[String]) -> Result<Value> {
        let clean = !self.is_dirty() && self.path.is_none();
        let r = self.execute("file.import", serde_json::json!({ "paths": paths }))?;
        if clean {
            self.saved_revision = self.revision;
            // the import told the auto-save worker the project changed: tell it the project is clean again
            self.sync_persistence();
        }
        Ok(r)
    }

    /// Run a command by id.
    pub fn execute(&mut self, id: &str, params: Value) -> Result<Value> {
        let spec = commands::find(id).ok_or_else(|| EngineError::UnknownCommand(id.to_string()))?;
        // headless sessions (CLI, MCP, control channel) have no UI frame loop calling
        // `poll_persistence`: apply background mask tracking before each command (#3302)
        if self.exec_depth == 0 && !self.mask_jobs.is_empty() {
            masks::poll(self);
        }
        let journal = spec.journal && !commands::reports_only(id, &params);
        if self.exec_depth == 0 && journal && self.trim_play.active() {
            self.settle_trim_playback(id);
        }
        if let Err(why) = self.enabled_for(spec, &params) {
            let e = EngineError::Disabled(id.to_string(), why);
            if self.exec_depth == 0 {
                self.log.push(panels::Level::Warning, id, e.to_string());
            }
            return Err(e);
        }
        // a graphic that was not made stops standing in for the selection once the selection
        // changes
        let lost_with = self.lost_graphic.is_some().then(|| self.state.selection.clone());
        self.exec_depth += 1;
        // Last-resort guard: a panic in a command (a bug that escaped the never-crash rules)
        // becomes an error for the caller (UI, CLI, control channel, MCP) instead of taking the
        // session and its unsaved project down. The panic hook has logged where it happened.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (spec.run)(self, &params)))
            .unwrap_or_else(|_| Err(EngineError::Other(format!("internal error in `{id}` (see the crash log); the command did not complete"))));
        self.exec_depth -= 1;
        // the steps the command made are folded or taken back by now: the history keeps its limit
        self.trim_history_outside_commands();
        if r.is_ok()
            && let Some(before) = lost_with
            && before != self.state.selection
        {
            self.lost_graphic = None;
        }
        if self.exec_depth == 0 {
            source_monitor::track_history(self);
        }
        // source graphics: an edited instance updates the shared layers and the other instances
        if r.is_ok() && journal && id.starts_with("graphics.") && !self.project.source_graphics.is_empty() {
            graphic_templates::sync_source_graphics(self);
        }
        if self.exec_depth == 0
            && let Err(e) = &r
        {
            self.log.push(panels::Level::Error, id, e.to_string());
        }
        // auto-ducked tracks follow clip changes, inside the undo step of the change
        if r.is_ok() && spec.journal && self.exec_depth == 0 && id != "track.setAutoDuck" {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| auto_duck::refresh(self)));
        }
        self.sync_persistence();
        // playback reads the newest snapshot (mixer moves, mutes… are heard while playing)
        self.previews.live.publish_project(self.project.clone());
        if r.is_ok() && journal {
            // "Save this edit as a recipe": the user's own edits, not those commands run inside
            if self.exec_depth == 0 && self.recipes.recording.is_some() {
                recipes::observe(self, id, &params);
            }
            self.journal.push((id.to_string(), params));
            if self.journal.len() > 10_000 {
                self.journal.drain(..1000);
            }
        }
        r
    }

    /// Another command arrives while trim-mode playback runs: a dynamic trim is committed first
    /// (so e.g. Undo undoes it as one step); loop playback stops unless it is a trim command.
    fn settle_trim_playback(&mut self, id: &str) {
        const LIVE: [&str; 5] = ["trim.shuttle", "trim.tick", "trim.shuttleStop", "trim.cancelDynamic", "trim.playAround"];
        if LIVE.contains(&id) {
            return;
        }
        if self.trim_play.dynamic.is_some() {
            trim::commit(self);
        }
        if !id.starts_with("trim.") {
            self.trim_play.around = None;
        }
    }

    /// Enablement of `spec` for one call. `enabled()` reads the selection, which is right for the
    /// menus and for a call without targets. A caller that names its targets in `params`, under a
    /// key the command documents (`clips` / `clip`: timeline clips, `items` / `item`: project
    /// items), is asked the same question about those targets instead: the check runs again with
    /// them standing in for the selection, so every other condition (an open sequence, a filled
    /// clipboard, the kind of item…) still applies. The selections are put back before returning.
    fn enabled_for(&mut self, spec: &CommandSpec, params: &Value) -> std::result::Result<(), String> {
        let by_selection = (spec.enabled)(self);
        if by_selection.is_ok() {
            return by_selection;
        }
        let clips = commands::named_clips(self, spec, params);
        let items = commands::named_items(self, spec, params);
        // clips were named but none is one of the active sequence: say which and why, rather
        // than "no clips selected" to a caller that did not mean the selection (#591)
        let missing = if clips.is_none() { commands::named_clips_missing(self, spec, params) } else { None };
        if clips.is_none() && items.is_none() {
            return by_selection.map_err(|why| missing.unwrap_or(why));
        }
        let mut clips = clips.unwrap_or_else(|| self.state.selection.clone());
        let mut items = items.unwrap_or_else(|| self.state.project_selection.clone());
        std::mem::swap(&mut self.state.selection, &mut clips);
        std::mem::swap(&mut self.state.project_selection, &mut items);
        let by_params = (spec.enabled)(self);
        self.state.selection = clips;
        self.state.project_selection = items;
        by_params.map_err(|why| missing.unwrap_or(why))
    }

    /// Whether the command can run on the current selection (what the menus show).
    pub fn is_enabled(&self, id: &str) -> bool {
        commands::find(id).is_some_and(|c| (c.enabled)(self).is_ok())
    }

    /// What is open, to store beside the project when it is saved.
    pub fn project_view(&self) -> filmcraft_project::ProjectView {
        let is_seq = |id: &ItemId| self.project.sequence(*id).is_some();
        filmcraft_project::ProjectView {
            script_tabs: self.state.script_tabs.clone().checked(&self.project),
            open_sequences: self.state.open_sequences.iter().copied().filter(is_seq).collect(),
            active_sequence: self.state.active_sequence.filter(is_seq),
            sequences: self.state.timeline_views.iter().filter(|(id, _)| is_seq(id)).map(|(id, v)| (*id, *v)).collect(),
            playheads: self.state.playheads.iter().filter(|(id, _)| is_seq(id)).map(|(id, t)| (*id, *t)).collect(),
        }
    }

    /// Open what was open when the project was saved. Nothing in `view` is trusted: ids that are
    /// not sequences of this project are dropped (also a second mention of the same sequence),
    /// and numbers are brought into range (a playhead also lands on a frame of its sequence). A
    /// view without any open sequence leaves the project on its first sequence: a project saved
    /// by a session that never showed one (a script, the CLI) should not open on an empty Timeline.
    /// Lined Script's tabs come back whatever the Timeline preference "Restore open sequences
    /// when opening projects" says; the sequences only when it is on.
    pub fn restore_project_view(&mut self, view: filmcraft_project::ProjectView) {
        self.state.script_tabs = view.script_tabs.checked(&self.project);
        if !self.prefs.timeline.restore_open_sequences {
            return;
        }
        let mut open: Vec<ItemId> = Vec::new();
        for id in view.open_sequences {
            if self.project.sequence(id).is_some() && !open.contains(&id) {
                open.push(id);
            }
        }
        if !open.is_empty() {
            self.state.active_sequence = view.active_sequence.filter(|id| open.contains(id)).or(open.first().copied());
            self.state.open_sequences = open;
        }
        self.state.timeline_views =
            view.sequences.into_iter().filter(|(id, _)| self.project.sequence(*id).is_some()).filter_map(|(id, v)| Some((id, v.checked()?))).collect();
        for (id, t) in view.playheads {
            if let Some(seq) = self.project.sequence(id) {
                let t = t.clamp(Tick::ZERO, filmcraft_project::ProjectView::MAX_PLAYHEAD);
                self.state.playheads.insert(id, seq.settings.frame_rate.snap(t));
            }
        }
    }

    /// Every edit passes through here: one that would put a sequence inside itself (directly or
    /// through another nested sequence) is refused, whichever command asked for it. A project that
    /// was opened with such a sequence already in it can still be edited (and repaired).
    fn refuse_self_nesting(&self, edited: &Project) -> Result<()> {
        match edited.nest_cycle() {
            Some(id) if self.project.nest_cycle().is_none() => {
                let name = edited.item(id).map(|i| i.name.as_str()).unwrap_or_default();
                Err(EngineError::Other(format!("a sequence cannot be nested inside itself (\u{201c}{name}\u{201d})")))
            }
            _ => Ok(()),
        }
    }

    /// Apply an undoable project edit. The closure gets a mutable copy; on error nothing changes.
    pub fn edit<R>(&mut self, label: &str, f: impl FnOnce(&mut Project, &mut EditorState) -> Result<R>) -> Result<R> {
        let mut p = (*self.project).clone();
        let mut st = self.state.clone();
        let r = f(&mut p, &mut st)?;
        self.refuse_self_nesting(&p)?;
        let old = std::mem::replace(&mut self.project, Arc::new(p));
        // in `one_undo_step`, only the project from before its first edit is kept
        if self.history.one_step_from.is_none_or(|n| self.history.undo.len() <= n) {
            self.history.undo.push((label.to_string(), old));
            self.trim_history_outside_commands();
            self.history.record("edit", label);
        }
        self.history.redo.clear();
        self.history.merge_key = None;
        self.state = st;
        self.drop_stale_gap();
        self.bump();
        Ok(r)
    }

    /// Like [`Session::edit`], but consecutive calls with the same `key` (and no other edit in
    /// between) share one undo step: dragging a control is one undoable change.
    pub fn edit_merged<R>(&mut self, label: &str, key: &str, f: impl FnOnce(&mut Project, &mut EditorState) -> Result<R>) -> Result<R> {
        let merge = self.history.merge_key.as_deref() == Some(key) && self.history.undo.last().is_some_and(|u| u.0 == label);
        if !merge {
            let r = self.edit(label, f)?;
            self.history.merge_key = Some(key.to_string());
            return Ok(r);
        }
        let mut p = (*self.project).clone();
        let mut st = self.state.clone();
        let r = f(&mut p, &mut st)?;
        self.refuse_self_nesting(&p)?;
        self.project = Arc::new(p);
        self.state = st;
        self.drop_stale_gap();
        self.bump();
        Ok(r)
    }

    /// Run several undoable edits as one undo step labelled `label`. If `f` fails, every edit it made
    /// is rolled back and the history is as before.
    pub fn edit_group<R>(&mut self, label: &str, f: impl FnOnce(&mut Session) -> Result<R>) -> Result<R> {
        let was_clean = !self.is_dirty();
        let (project, state, undo, redo, limit) =
            (self.project.clone(), self.state.clone(), self.history.undo.len(), self.history.redo.clone(), self.history.limit);
        // keep every step the group makes, however many, so the first one can be found afterwards
        self.history.limit = usize::MAX;
        // a panic inside the group must not leave the history unlimited: restore, then let it go on
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        self.history.limit = limit;
        let first = self.history.undo.get(undo).map(|e| e.1.clone());
        let rolled_back = |s: &mut Session| {
            s.history.undo.truncate(undo);
            s.history.redo = redo.clone();
            s.history.merge_key = None;
            s.project = project.clone();
            s.state = state.clone();
            s.bump();
            if was_clean {
                s.saved_revision = s.revision;
            }
        };
        match (r, first) {
            (Ok(Ok(v)), Some(first)) => {
                self.history.undo.truncate(undo);
                self.history.undo.push((label.to_string(), first));
                self.trim_history_outside_commands();
                self.history.merge_key = None;
                self.history.record("group", label);
                Ok(v)
            }
            (Ok(Ok(v)), None) => Ok(v),
            (Ok(Err(e)), _) => {
                rolled_back(self);
                Err(e)
            }
            (Err(panic), _) => {
                rolled_back(self);
                std::panic::resume_unwind(panic)
            }
        }
    }

    /// Drop the oldest undo steps past [`History::limit`], unless a command is running. Inside a
    /// command the steps stay until it ends ([`Session::execute`] trims then): a command that folds
    /// its edits into one step (`clip_ops::collapse_history`, `edit_group`) finds them where it
    /// left them, and one that takes them back drops nothing, even at a full history. Dropping one
    /// step per edit there folded nothing, so Undo took back only the command's last edit.
    pub(crate) fn trim_history_outside_commands(&mut self) {
        if self.exec_depth == 0 {
            let excess = self.history.undo.len().saturating_sub(self.history.limit);
            if excess > 0 {
                self.history.undo.drain(..excess);
            }
        }
    }

    /// Run any number of undoable edits as one undo step labelled `label`, for work that can make
    /// thousands of them (an import of hundreds of files, with their provenance records). Unlike
    /// [`Session::edit_group`] it keeps one copy of the project, not one per edit, and takes
    /// nothing back when part of `f` fails. `f` must not undo or revert its own edits: the steps
    /// between them don't exist.
    pub(crate) fn one_undo_step<R>(&mut self, label: &str, f: impl FnOnce(&mut Session) -> R) -> R {
        let (undo, limit, outer) = (self.history.undo.len(), self.history.limit, self.history.one_step_from);
        // a full history must not drop a step, and so move the new one, while `f` runs
        self.history.limit = usize::MAX;
        self.history.one_step_from = outer.or(Some(undo));
        // a panic must not leave the history in this mode: restore, then let it go on
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        self.history.limit = limit;
        self.history.one_step_from = outer;
        // (an outer `one_undo_step` names the step it holds itself)
        if outer.is_none()
            && let Some(step) = self.history.undo.get_mut(undo)
        {
            step.0 = label.to_string();
            self.history.record("group", label);
        }
        // past the limit, the oldest steps go when the outermost command ends
        self.trim_history_outside_commands();
        r.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    /// Where the undo history stands now, for [`Session::revert_to`].
    pub fn undo_mark(&self) -> UndoMark {
        UndoMark(self.history.undo.last().map(|u| Arc::as_ptr(&u.1) as usize))
    }

    /// Take back every edit made since `mark` (a gesture cancelled with Escape, #580), merged or
    /// not: the project returns to how it was at `mark`, and neither undo nor redo keeps them.
    /// Nothing happens when `mark` has left the history. Returns how many steps were taken back.
    pub fn revert_to(&mut self, mark: UndoMark) -> usize {
        if let UndoMark(Some(p)) = mark
            && !self.history.undo.iter().any(|u| Arc::as_ptr(&u.1) as usize == p)
        {
            return 0;
        }
        let mut earliest = None;
        let mut n = 0;
        while self.undo_mark() != mark {
            let Some((_, prev)) = self.history.undo.pop() else { break };
            earliest = Some(prev);
            n += 1;
        }
        if let Some(prev) = earliest {
            self.project = prev;
            self.history.merge_key = None;
            self.fix_state();
            self.bump();
        }
        n
    }

    /// Edit the active sequence with the edit-algebra context.
    pub fn edit_sequence<R>(&mut self, label: &str, f: impl FnOnce(&mut Sequence, &mut EditCtx, &mut EditorState) -> Result<R>) -> Result<R> {
        self.edit_sequence_as(label, None, f)
    }

    /// [`Session::edit_sequence`] that shares one undo step with the previous edit of the same
    /// `merge` key, like [`Session::edit_merged`] (a drag is one undoable change).
    pub fn edit_sequence_as<R>(
        &mut self,
        label: &str,
        merge: Option<&str>,
        f: impl FnOnce(&mut Sequence, &mut EditCtx, &mut EditorState) -> Result<R>,
    ) -> Result<R> {
        let seq_id = self.state.active_sequence.ok_or(EngineError::NoSequence)?;
        let media = self.media.clone();
        let body = move |p: &mut Project, st: &mut EditorState| {
            let project_snapshot = std::sync::Arc::new(p.clone());
            let snap = project_snapshot.clone();
            let durations = move |id: ItemId| -> Option<Tick> { media_duration(&project_snapshot, &media, id) };
            let starts = move |id: ItemId| media_start(&snap, id);
            let min = p.sequence(seq_id).map(|s| s.settings.frame_rate.frame_duration()).unwrap_or(Tick(1));
            let mut next = p.next_id;
            let r = {
                let seq = p.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
                let mut ctx = EditCtx { next_id: &mut next, media_duration: &durations, media_start: &starts, min_duration: min };
                f(seq, &mut ctx, st)?
            };
            p.next_id = next;
            if let Some(s) = p.sequence(seq_id) {
                s.check().map_err(EngineError::Other)?;
            }
            Ok(r)
        };
        match merge {
            Some(key) => self.edit_merged(label, key, body),
            None => self.edit(label, body),
        }
    }

    pub fn undo(&mut self) -> Option<String> {
        let (label, prev) = self.history.undo.pop()?;
        self.history.merge_key = None;
        self.history.record("undo", &label);
        let cur = std::mem::replace(&mut self.project, prev);
        self.fix_media_after_history_change(&cur);
        self.history.redo.push((label.clone(), cur));
        self.fix_state();
        self.bump();
        Some(label)
    }

    pub fn redo(&mut self) -> Option<String> {
        let (label, next) = self.history.redo.pop()?;
        self.history.merge_key = None;
        self.history.record("redo", &label);
        let cur = std::mem::replace(&mut self.project, next);
        self.fix_media_after_history_change(&cur);
        self.history.undo.push((label.clone(), cur));
        self.fix_state();
        self.bump();
        Some(label)
    }

    /// Undo and redo can take media items away (an import undone) or bring them back. Forget the
    /// opened sources of items that are gone, since a later import can reuse their ids, and
    /// rescan missing media so File ▸ Link Media… lists what the project holds now (upstream
    /// #4281). AutoCut's history keeps no command origin, so this runs whenever the set of media
    /// items changed.
    fn fix_media_after_history_change(&mut self, previous: &Project) {
        let gone: Vec<ItemId> =
            previous.items.iter().filter(|(id, it)| it.as_media().is_some() && !self.project.items.contains_key(id)).map(|(id, _)| *id).collect();
        let came = self.project.items.iter().any(|(id, it)| it.as_media().is_some() && !previous.items.contains_key(id));
        if gone.is_empty() && !came {
            return;
        }
        for id in gone {
            self.media.remove(id);
        }
        relink::refresh(self);
    }

    /// Drop dangling references after undo/redo/delete.
    pub fn fix_state(&mut self) {
        let p = self.project.clone();
        if let Some(m) = self.state.selected_mask {
            let ok =
                self.active_sequence().and_then(|q| q.find_item(m.clip)).and_then(|(_, it)| it.effects.get(m.effect)).is_some_and(|e| m.mask < e.masks.len());
            if !ok {
                self.state.selected_mask = None;
            }
        }
        if let Some(e) = &self.state.selected_effect
            && self.active_sequence().and_then(|q| q.find_item(e.clip)).and_then(|(_, it)| e.index(&it.effects)).is_none()
        {
            self.state.selected_effect = None;
        }
        if let Some(s) = self.state.active_sequence
            && p.sequence(s).is_none()
        {
            self.state.active_sequence = p.sequences().next().map(|i| i.id);
        }
        self.state.open_sequences.retain(|s| p.sequence(*s).is_some());
        self.state.timeline_views.retain(|s, _| p.sequence(*s).is_some());
        if let Some(s) = self.state.source_item
            && p.item(s).is_none()
        {
            self.state.source_item = None;
        }
        source_monitor::track_history(self);
        if let Some(seq) = self.state.active_sequence.and_then(|s| p.sequence(s)) {
            self.state.selection.retain(|c| seq.find_item(*c).is_some());
            self.state.caption_selection.retain(|c| seq.find_caption(*c).is_some());
        } else {
            self.state.selection.clear();
            self.state.caption_selection.clear();
        }
        self.state.project_selection.retain(|i| p.item(*i).is_some());
        self.drop_stale_gap();
    }

    /// Forget the selected gap when it is no longer a gap of the active sequence (a clip moved
    /// into it or next to it, its track went, another sequence became the active one).
    fn drop_stale_gap(&mut self) {
        if let Some(g) = self.state.gap_selection
            && !self.active_sequence().and_then(|q| q.track(g.track)).is_some_and(|tr| filmcraft_edit::through::track_gaps(tr).contains(&g.range))
        {
            self.state.gap_selection = None;
        }
    }

    fn bump(&mut self) {
        self.revision += 1;
        self.events.push(Event::ProjectChanged { revision: self.revision });
    }

    pub fn toast(&mut self, msg: impl Into<String>) {
        let message = msg.into();
        self.log.push(panels::Level::Info, "app", message.clone());
        self.events.push(Event::Toast { message, error: false });
    }

    /// An error message for the user (a toast, and an Events panel entry from `source`).
    pub fn error_toast(&mut self, source: &str, msg: impl Into<String>) {
        let message = msg.into();
        self.log.push(panels::Level::Error, source, message.clone());
        self.events.push(Event::Toast { message, error: true });
    }

    pub fn drain_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    // ---- accessors ----

    pub fn active_sequence(&self) -> Option<&Sequence> {
        self.state.active_sequence.and_then(|s| self.project.sequence(s))
    }

    /// The id for a new job: one past every job's id, so ids grow as jobs start. A job holding
    /// the last id (`u64::MAX`) gives the smallest id no job has instead of wrapping to one in use.
    pub fn next_job_id(&self) -> u64 {
        match self.jobs.iter().map(|job| job.id).max() {
            None => 1,
            Some(last) => last.checked_add(1).unwrap_or_else(|| (1..=u64::MAX).find(|id| self.jobs.iter().all(|job| job.id != *id)).unwrap_or(0)),
        }
    }

    pub fn playhead(&self) -> Tick {
        self.state.active_sequence.and_then(|s| self.state.playheads.get(&s).copied()).unwrap_or_default()
    }

    pub fn set_playhead(&mut self, t: Tick) {
        if let Some(s) = self.state.active_sequence {
            let rate = self.active_sequence().map(|s| s.settings.frame_rate).unwrap_or_default();
            self.state.playheads.insert(s, rate.snap(t.max(Tick::ZERO)));
            if self.state.selection_follows_playhead {
                sequence_tools::select_under_playhead(self);
            }
        }
    }

    pub fn sequence_rate(&self) -> FrameRate {
        self.active_sequence().map(|s| s.settings.frame_rate).unwrap_or_default()
    }

    pub fn targeting(&self) -> Targeting {
        let Some(sid) = self.state.active_sequence else { return Targeting::default() };
        if let Some(t) = self.state.targeting.get(&sid) {
            return t.clone();
        }
        // Default: V1/A1 patched and all tracks targeted.
        let seq = self.active_sequence();
        Targeting {
            targeted: seq.map(|s| s.all_tracks().map(|t| t.id).collect()).unwrap_or_default(),
            video_dest: seq.and_then(|s| s.video_tracks.first().map(|t| t.id)),
            audio_dest: seq.and_then(|s| s.audio_tracks.first().map(|t| t.id)),
        }
    }

    /// The clip under the playhead on a targeted track: the topmost video track's first, then audio.
    pub fn targeted_clip_at_playhead(&self) -> Option<(&Track, &TrackItem)> {
        let seq = self.active_sequence()?;
        let t = self.playhead();
        let targeted = self.targeting().targeted;
        seq.video_tracks.iter().rev().chain(&seq.audio_tracks).filter(|tr| targeted.contains(&tr.id)).find_map(|tr| tr.item_at(t).map(|clip| (tr, clip)))
    }

    /// The media source for an item (creating it on first use).
    pub fn source(&self, item: ItemId) -> Option<filmcraft_media::SharedSource> {
        self.media.source_for(&self.project, item, &*self.services)
    }

    /// Render the active sequence at the playhead in its working colour space (HDR values kept;
    /// for scopes and analysis).
    pub fn render_program_working(&self, scale: f32) -> Option<filmcraft_render::Image> {
        let seq = self.renderable_sequence(scale).ok()?;
        let provider = self.media.provider(self.project.clone(), self.services.clone());
        let opts = filmcraft_render::RenderOptions { scale, working_output: true, ..Default::default() };
        Some(filmcraft_render::render_sequence(&self.project, seq, self.playhead(), opts, &provider))
    }

    /// Render the active sequence at the playhead (CPU reference path).
    pub fn render_program(&self, scale: f32) -> Option<filmcraft_render::Image> {
        self.render_program_at(scale, self.playhead())
    }

    /// Render the active sequence at `t` (snapped to its frame, as the playhead would be) without
    /// moving the playhead (CPU reference path). `None` when there is no sequence or the frame
    /// cannot be rendered at `scale`; [`Session::try_render_program_at`] says why.
    pub fn render_program_at(&self, scale: f32, t: Tick) -> Option<filmcraft_render::Image> {
        self.try_render_program_at(scale, t).ok()
    }

    /// [`Session::render_program_at`], with the reason when nothing can be rendered.
    pub fn try_render_program_at(&self, scale: f32, t: Tick) -> Result<filmcraft_render::Image> {
        self.render_program_with(scale, t, &self.media.provider(self.project.clone(), self.services.clone()))
    }

    /// [`Session::try_render_program_at`], also naming the offline items the frame drew the slate
    /// for (#1054).
    pub fn try_render_program_with_offline_at(&self, scale: f32, t: Tick) -> Result<(filmcraft_render::Image, Vec<media_pool::OfflineMedia>)> {
        let provider = self.media.provider(self.project.clone(), self.services.clone()).recording();
        let img = self.render_program_with(scale, t, &provider)?;
        Ok((img, provider.offline_used()))
    }

    fn render_program_with(&self, scale: f32, t: Tick, provider: &dyn filmcraft_render::SourceProvider) -> Result<filmcraft_render::Image> {
        let seq = self.renderable_sequence(scale)?;
        let t = self.sequence_rate().snap(t.max(Tick::ZERO));
        let opts = filmcraft_render::RenderOptions { scale, captions: true, ..Default::default() };
        Ok(filmcraft_render::render_sequence(&self.project, seq, t, opts, provider))
    }

    /// The active sequence, if a frame of it at `scale` is within the image size limits.
    fn renderable_sequence(&self, scale: f32) -> Result<ItemId> {
        let id = self.state.active_sequence.ok_or(EngineError::NoSequence)?;
        let seq = self.project.sequence(id).ok_or(EngineError::NoSequence)?;
        if !scale.is_finite() || scale <= 0.0 {
            return Err(EngineError::Other(format!("render scale {scale} must be finite and positive")));
        }
        let (w, h) = filmcraft_render::output_size(seq, scale);
        let size = u32::try_from(w).ok().zip(u32::try_from(h).ok());
        let Some((w, h)) = size else { return Err(EngineError::Other("the requested render frame exceeds the image size limits".into())) };
        filmcraft_project::validate_frame_size(w, h).map_err(|e| EngineError::Other(format!("cannot render a {w}x{h} frame: {e}")))?;
        Ok(id)
    }
}

/// The earliest media time clips of an item may show: a subclip that restricts trims starts at its
/// In point, everything else at 0.
pub fn media_start(p: &Project, id: ItemId) -> Tick {
    match p.item(id).map(|i| &i.kind) {
        Some(filmcraft_project::ItemKind::Subclip { range, restrict_trims: true, .. }) => range.start,
        _ => Tick::ZERO,
    }
}

/// Media duration of an item (None for stills/adjustment layers = unlimited handles).
pub fn media_duration(p: &Project, _pool: &MediaPool, id: ItemId) -> Option<Tick> {
    // a subclip's limit is its parent's: follow the chain, bounded (a damaged project file can make
    // it cyclic or arbitrarily deep)
    let mut id = id;
    for _ in 0..=MAX_SUBCLIP_CHAIN {
        let it = p.item(id)?;
        return match &it.kind {
            filmcraft_project::ItemKind::Media(m) => match m.info.kind {
                filmcraft_media::MediaKind::Still | filmcraft_media::MediaKind::Synthetic => None,
                _ => Some(m.info.duration),
            },
            filmcraft_project::ItemKind::Sequence(s) => Some(s.duration()),
            // a subclip that restricts trims ends at its Out point; otherwise its parent's media is the limit
            filmcraft_project::ItemKind::Subclip { range, restrict_trims: true, .. } => Some(range.end()),
            filmcraft_project::ItemKind::Subclip { parent, .. } => {
                id = *parent;
                continue;
            }
            filmcraft_project::ItemKind::AdjustmentLayer { .. } | filmcraft_project::ItemKind::Graphic { .. } | filmcraft_project::ItemKind::Script(_) => None,
        };
    }
    None
}

/// Subclips of subclips followed before giving up (real projects nest one or two deep).
const MAX_SUBCLIP_CHAIN: usize = 16;

/// Tests that set or read the process-wide hardware-decoding switch
/// (`filmcraft_codecs::hw::set_hardware_decoding`: a setting changed, preferences loaded at
/// start-up) hold this, so tests running in parallel do not flip it under each other.
#[cfg(test)]
pub(crate) static HW_SWITCH: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod aaf_omf_tests;
#[cfg(test)]
mod adjustment_clip_tests;
#[cfg(test)]
mod animated_image_tests;
#[cfg(test)]
mod audio_effects_tests;
#[cfg(test)]
mod audio_generate_tests;
#[cfg(test)]
mod audio_placement_tests;
#[cfg(test)]
mod auto_duck_tests;
#[cfg(test)]
mod autocut_tests;
#[cfg(test)]
mod autosave_tests;
#[cfg(test)]
mod avi_import_tests;
#[cfg(test)]
mod clip_mismatch_tests;
#[cfg(test)]
mod clip_ops_tests;
#[cfg(test)]
mod color_tests;
#[cfg(test)]
mod dub_tests;
#[cfg(test)]
mod essential_sound_tests;
#[cfg(test)]
mod explicit_targets_tests;
#[cfg(test)]
mod export_bin_tests;
#[cfg(test)]
mod export_outputs_tests;
#[cfg(test)]
mod export_tests;
#[cfg(test)]
mod file_tests;
#[cfg(test)]
mod gap_selection_tests;
#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod home_paths_tests;
#[cfg(test)]
mod image_sequence_tests;
#[cfg(test)]
mod individual_selection_tests;
#[cfg(test)]
mod instagram_tests;
#[cfg(test)]
mod interchange_auto_points_tests;
#[cfg(test)]
mod keyboard_tests;
#[cfg(test)]
mod linked_speed_tests;
#[cfg(test)]
mod linked_trim_tests;
#[cfg(test)]
mod locked_clip_edits_tests;
#[cfg(test)]
mod long_still_tests;
#[cfg(test)]
mod loudness_tests;
#[cfg(test)]
mod marker_find_tests;
#[cfg(test)]
mod masks_tests;
#[cfg(test)]
mod media_browser_tests;
#[cfg(test)]
mod media_test_util;
#[cfg(test)]
mod media_watch_tests;
#[cfg(test)]
mod mix_analysis_tests;
#[cfg(test)]
mod mixer_tests;
#[cfg(test)]
mod multicam_tests;
#[cfg(test)]
mod music_tests;
#[cfg(test)]
mod narration_tests;
#[cfg(test)]
mod nest_editing_tests;
#[cfg(test)]
mod nest_fidelity_tests;
#[cfg(test)]
mod nesting_tests;
#[cfg(test)]
mod panels_tests;
#[cfg(test)]
mod par_tests;
#[cfg(test)]
mod paste_media_tests;
#[cfg(test)]
mod photo_locations_tests;
#[cfg(test)]
mod photos_tests;
#[cfg(test)]
mod place_items_tests;
#[cfg(test)]
mod presets_tests;
#[cfg(test)]
mod previews_tests;
#[cfg(test)]
mod project_manager_tests;
#[cfg(test)]
mod project_panel_tests;
#[cfg(test)]
mod proxies_tests;
#[cfg(test)]
mod publish_tests;
#[cfg(test)]
mod raw_settings_tests;
#[cfg(test)]
mod recipes_tests;
#[cfg(test)]
mod relink_tests;
#[cfg(test)]
mod remix_tests;
#[cfg(test)]
mod replace_project_tests;
#[cfg(test)]
mod ripple_delete_tests;
#[cfg(test)]
mod ripple_head_tests;
#[cfg(test)]
mod roll_linked_tests;
#[cfg(test)]
mod save_conflict_tests;
#[cfg(test)]
mod scopes_tests;
#[cfg(test)]
mod sequence_inspect_tests;
#[cfg(test)]
mod sequence_tabs_tests;
#[cfg(test)]
mod sequence_tools_tests;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod shortcuts_tests;
#[cfg(test)]
mod slip_tests;
#[cfg(test)]
mod soundfonts_tests;
#[cfg(test)]
mod split_edit_ripple_trim_tests;
#[cfg(test)]
mod still_migration_tests;
#[cfg(test)]
mod stored_paths_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod timeline_move_tests;
#[cfg(test)]
mod track_params_tests;
#[cfg(test)]
mod transcribe_options_tests;
#[cfg(test)]
mod transcript_cache_tests;
#[cfg(test)]
mod transcript_tests;
#[cfg(test)]
mod transition_tools_tests;
#[cfg(test)]
mod trim_tests;
#[cfg(test)]
mod unreadable_targets_tests;
#[cfg(test)]
mod vfx_tests;
#[cfg(test)]
mod video_template_frames_tests;
#[cfg(test)]
mod video_template_share_tests;
#[cfg(test)]
mod video_templates_tests;
#[cfg(test)]
mod voiceover_tests;
#[cfg(test)]
mod work_area_tests;
#[cfg(test)]
mod youtube_tests;

#[cfg(test)]
mod review_2026_tests;
#[cfg(test)]
mod source_placement_tests;

#[cfg(test)]
mod frame_export_tests;
#[cfg(test)]
mod wasm_clock_tests;

#[cfg(all(test, unix))]
mod private_temp_dir_tests {
    #[test]
    fn the_private_temp_dir_is_new_owner_only_and_stable() {
        use std::os::unix::fs::PermissionsExt;
        let d = super::private_temp_dir().unwrap();
        assert!(d.is_dir());
        assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(d, super::private_temp_dir().unwrap());
    }
}
