//! `.fcproj` project files.
//!
//! A project file is UTF-8 JSON with an explicit schema version:
//!
//! ```json
//! { "format": "filmcraft.project", "schema_version": 2, "generator": "FilmCraft 0.1.0", "project": { … } }
//! ```
//!
//! - **Versioning.** [`SCHEMA_VERSION`] is the newest version this build writes; [`schema_for`]
//!   picks a project's version (optional steps are left out when it doesn't need them). Older files
//!   are upgraded on load by a chain of single-step migrations ([`MIGRATIONS`]: v1→v2, v2→v3, …) operating on the
//!   JSON document, so every historical shape only needs one small function. Newer files are refused
//!   with [`FormatError::TooNew`] instead of being half-read (and later overwritten with data loss).
//! - **Atomic saves.** [`atomic_write`] writes a temp file in the destination directory, fsyncs it,
//!   renames it over the target and fsyncs the directory: a crash or power cut during a save leaves
//!   either the old file or the new one, never a torn mix.
//! - **Auto-save naming/rotation** lives in [`autosave`] (`<name>-YYYY-MM-DD_HH-MM-SS.fcproj` in an
//!   `Auto-Save` folder next to the project, oldest pruned beyond the version limit).
//!
//! Schema history:
//! - **v1** (M0–M11): the bare serialized `Project` object with a `"version": 1` field.
//! - **v2** (M11.1): the envelope above; `Project.version` dropped (the envelope carries it).
//! - **v3** (M10.2): graphic clips (`ItemKind::Graphic`, text/shape layers). The shape of older
//!   data is unchanged (no-op step); the bump makes builds without graphics refuse such files
//!   cleanly instead of failing to parse them.
//! - **v4** (M7.4): Essential Sound (clip audio types and settings, `EffectInstance::essential`).
//!   No-op step; older builds would otherwise drop these fields silently when saving.
//! - **v5** (M8.8): colour management (sequence working space, Interpret Footage colour space,
//!   project LUT library). No-op step, for the same reason.
//! - **v6** (M11.7/M11.9): media identity fingerprints and ingest settings. No-op step.
//! - **v7** (M5.5): effect masks (keyframable Bézier mask paths on effect instances). No-op step.
//! - **v8** (M12): multi-camera source sequences, multi-camera clips and merged clips. No-op step;
//!   older builds would drop the camera data when saving.
//! - **v12** (M10.7): graphics templates, rolls / crawls, responsive design (pins, intro / outro),
//!   per-character text styles (`TrackItem::graphic`, `EffectInstance::layer`) and source graphics
//!   (`Project::source_graphics`). No-op step; older builds would drop these fields when saving.
//! - **v13**: all container audio streams, and per-timeline-clip stream selection. Old single-stream
//!   `audio` objects read as stream zero; older builds must refuse new multi-stream projects.
//! - **v14** (M7.9): narrations (`Project::narrations`, Text to Speech). No-op step; older builds
//!   would drop them when saving.
//! - **v15**: project notes (`Project::notes`, Window ▸ Project Notes). No-op step; older builds
//!   would drop them when saving.
//! - **v16**: motion tracks (`Project::motion_tracks`, `track.*`: tracked objects and what follows
//!   them). No-op step; older builds would drop them when saving.
//! - **v17**: the taste profile (`Project::taste`, `autocut.taste`: how the project's videos are
//!   made). No-op step; older builds would drop it when saving.
//! - **v18** (PX5.1): keyframe eases beyond Premiere's set: the `Spring`, `Steps`, `Wiggle` and
//!   `Custom` interpolations and a keyframe's `ease` (spring, steps, wiggle, curve, perceptual).
//!   No-op step: older keyframes have no `ease` and load unchanged; older builds would fail to
//!   read the new interpolations and drop the `ease` numbers when saving.
//! - **v19**: camera raw Source Settings (`Interpretation::raw`: white balance, exposure,
//!   highlights, demosaic quality, output colour space of DNG / CinemaDNG footage; upstream
//!   FilmCraft's v18, #1078). Optional no-op step: only projects with camera raw settings are
//!   written as v19 ([`schema_for`]); older builds refuse those rather than drop the settings.
//! - **v20**: Lined Script Project items (`ItemKind::Script`: lines, linked takes and marks). No-op
//!   step; older builds must refuse scripts rather than fail to parse them or drop them on save. A
//!   project without Script items is written below it ([`schema_for`]), so older builds keep
//!   opening it.
//! - **v21**: marker and label properties (upstream FilmCraft's v16/v17, #1435): marker authors,
//!   web addresses and exact `#RRGGBB` marker colours, exact clip and item label colours, and the
//!   project's saved custom swatches with their names. Optional no-op step: only projects that use
//!   one of them are written as v21 ([`schema_for`]); older builds refuse those rather than drop
//!   the properties when saving.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod atomic;
pub mod autosave;

use filmcraft_project::{Project, ProjectView};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use atomic::{SaveTurn, atomic_write, atomic_write_new, atomic_write_new_copy, atomic_write_new_with, atomic_write_with};

/// The `format` tag written in every envelope.
pub const FORMAT_ID: &str = "filmcraft.project";

/// Largest project file this build will read (256 MiB, matching the rest of the family). A
/// `.fcproj` is JSON and is read whole, so a larger file would commit several times its size in
/// memory before any validation (audit: FilmCraft F1).
pub const MAX_PROJECT_BYTES: u64 = 256 << 20;

/// A migration upgrades a whole document from schema `n` to `n + 1`.
pub type Migration = fn(Value) -> Result<Value, String>;

/// `MIGRATIONS[i]` upgrades schema `i + 1` to `i + 2`. Append one function per schema bump; never
/// edit a shipped one.
pub const MIGRATIONS: &[Migration] = &[
    v1_to_v2, v2_to_v3, v3_to_v4, v4_to_v5, v5_to_v6, v6_to_v7, v7_to_v8, v8_to_v9, v9_to_v10, v10_to_v11, v11_to_v12, v12_to_v13, v13_to_v14, v14_to_v15,
    v15_to_v16, v16_to_v17, v17_to_v18, v18_to_v19, v19_to_v20, v20_to_v21,
];

/// The newest schema version this build reads, and writes when the project needs it.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32 + 1;

/// The schema that first stores camera raw Source Settings (`Interpretation::raw`).
pub const RAW_SCHEMA: u32 = 19;

/// The schema that first stores Lined Script Project items (`ItemKind::Script`).
pub const SCRIPT_SCHEMA: u32 = 20;

/// The schema that first stores marker authors, URLs and exact colours, exact label colours and
/// the project's saved custom swatches.
pub const MARKER_SCHEMA: u32 = 21;

/// Schema steps that only some projects need: (version, does this project need it?). A project
/// that needs none of them is written at the version below them, so builds from before the step
/// keep opening the projects that hold nothing they would refuse. Optional steps are no-op
/// migrations at the end of the table: a project that needs any later step is written at that
/// later version.
const OPTIONAL_STEPS: &[(u32, fn(&Project) -> bool)] =
    &[(RAW_SCHEMA, has_raw_settings), (SCRIPT_SCHEMA, has_script_items), (MARKER_SCHEMA, has_marker_properties)];

/// A file at `found` reads straight into the model when every step after it is optional (and so
/// a no-op).
fn reads_directly(found: u32) -> bool {
    let mut version = SCHEMA_VERSION;
    while version > found && version > OLDEST_SCHEMA && OPTIONAL_STEPS.iter().any(|(step, _)| *step == version) {
        version -= 1;
    }
    found == version
}

fn has_raw_settings(project: &Project) -> bool {
    project.items.values().any(|item| item.as_media().is_some_and(|media| media.interpret.raw.is_some()))
}

fn has_script_items(project: &Project) -> bool {
    project.items.values().any(|item| matches!(item.kind, filmcraft_project::ItemKind::Script(_)))
}

/// Whether anything in `project` uses the v21 marker and label properties: a saved custom swatch
/// or its name, a marker with an author, URL or exact colour (sequence, clip or media markers), or
/// an item or clip with an exact label colour.
fn has_marker_properties(project: &Project) -> bool {
    use filmcraft_project::{ItemKind, Marker};
    let extra = |m: &Marker| m.custom_color.is_some() || !m.author.is_empty() || !m.url.is_empty();
    !project.custom_colors.is_empty()
        || !project.custom_color_names.is_empty()
        || project.items.values().any(|item| {
            item.custom_label_color.is_some()
                || match &item.kind {
                    ItemKind::Media(media) => media.markers.iter().any(extra),
                    ItemKind::Sequence(seq) => {
                        seq.markers.iter().any(extra)
                            || seq.all_tracks().flat_map(|track| &track.items).any(|clip| clip.custom_label_color.is_some() || clip.markers.iter().any(extra))
                    }
                    _ => false,
                }
        })
}

/// The schema `project` is written in: [`SCHEMA_VERSION`], or the version below the optional
/// steps it doesn't need ([`RAW_SCHEMA`] only for projects with camera raw settings,
/// [`SCRIPT_SCHEMA`] only for projects with Script items, [`MARKER_SCHEMA`] only for projects
/// with marker or label properties).
pub fn schema_for(project: &Project) -> u32 {
    let mut version = SCHEMA_VERSION;
    while version > OLDEST_SCHEMA
        && let Some((_, needed)) = OPTIONAL_STEPS.iter().find(|(step, _)| *step == version)
        && !needed(project)
    {
        version -= 1;
    }
    version
}

/// Oldest schema this build can still upgrade.
pub const OLDEST_SCHEMA: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    #[error("not a FilmCraft project: {0}")]
    NotAProject(String),
    #[error(
        "this project was saved by a newer version of FilmCraft (project schema v{found}); this build reads up to v{supported}. Update FilmCraft to open it."
    )]
    TooNew { found: u32, supported: u32 },
    #[error("project schema v{found} is too old for this build (oldest supported: v{oldest})")]
    TooOld { found: u32, oldest: u32 },
    #[error("upgrading project from schema v{from} to v{}: {msg}", from + 1)]
    Migration { from: u32, msg: String },
    #[error("project file is damaged: {0}")]
    Corrupt(String),
}

/// A project read from disk.
#[derive(Debug)]
pub struct Loaded {
    pub project: Project,
    /// Schema version found in the file (before migration).
    pub schema_version: u32,
    /// The `generator` string of the writer, if recorded.
    pub generator: Option<String>,
    /// What was open when the file was saved (sequence tabs and how each was shown), when the
    /// file records it and it can be read.
    pub view: Option<ProjectView>,
}

impl Loaded {
    /// True when the file was written in an older schema than this build writes for its project
    /// ([`schema_for`]) and was upgraded on load.
    pub fn migrated(&self) -> bool {
        self.schema_version < schema_for(&self.project)
    }
}

/// Writer identification stored in the envelope.
pub fn generator() -> String {
    format!("FilmCraft {}", env!("CARGO_PKG_VERSION"))
}

#[derive(Serialize)]
struct EnvelopeOut<'a> {
    format: &'static str,
    schema_version: u32,
    generator: String,
    project: &'a Project,
    #[serde(skip_serializing_if = "Option::is_none")]
    view: Option<&'a ProjectView>,
}

#[derive(Deserialize)]
struct EnvelopeIn {
    #[serde(default)]
    generator: Option<String>,
    project: Project,
    /// Kept as JSON until the project itself has loaded: a view that cannot be read is dropped,
    /// it never stops a project from opening.
    #[serde(default)]
    view: Option<Value>,
}

impl EnvelopeIn {
    fn loaded(self, schema_version: u32) -> Loaded {
        let view = self.view.and_then(|v| serde_json::from_value(v).ok());
        Loaded { project: self.project, schema_version, generator: self.generator, view }
    }
}

/// Just enough of a document to know which schema it is.
#[derive(Deserialize)]
struct Probe {
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    schema_version: Option<u32>,
    /// Bare (pre-envelope) project: its `version` field.
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    items: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    root: Option<serde::de::IgnoredAny>,
}

/// Serialize a project in the current schema. `pretty` = indented (human-diffable; used for the
/// project file itself), compact otherwise (recovery snapshots).
pub fn encode(project: &Project, pretty: bool) -> Vec<u8> {
    encode_with_view(project, None, pretty)
}

/// [`encode`], with what is open in the editor (`view`) stored beside the project. The view is
/// outside the schema's promises: builds that do not know it ignore it, and it is dropped rather
/// than migrated when it cannot be read.
pub fn encode_with_view(project: &Project, view: Option<&ProjectView>, pretty: bool) -> Vec<u8> {
    let env = EnvelopeOut { format: FORMAT_ID, schema_version: schema_for(project), generator: generator(), project, view };
    let r = if pretty { serde_json::to_vec_pretty(&env) } else { serde_json::to_vec(&env) };
    // Serializing plain data (string keys, finite numbers or null) cannot fail.
    r.unwrap_or_default()
}

/// Detect the schema version of a parsed document.
pub fn detect_version(doc: &Value) -> Result<u32, FormatError> {
    let probe: Probe = serde_json::from_value(doc.clone()).map_err(|e| FormatError::NotAProject(e.to_string()))?;
    probe_version(&probe)
}

/// The schema version the project file `bytes` says it is in. `None` when it does not say.
pub fn version_of(bytes: &[u8]) -> Option<u32> {
    serde_json::from_slice::<Probe>(bytes).ok().and_then(|p| probe_version(&p).ok())
}

fn probe_version(p: &Probe) -> Result<u32, FormatError> {
    if let Some(v) = p.schema_version {
        if let Some(f) = &p.format
            && f != FORMAT_ID
        {
            return Err(FormatError::NotAProject(format!("format is `{f}`, expected `{FORMAT_ID}`")));
        }
        return Ok(v);
    }
    // Before the envelope (v1) a file was the bare Project object with `version`.
    // Its `version` was 1, or 2 on builds that briefly bumped it when caption tracks were added
    // (same shape; the new field loads with its default). Anything higher is from the future.
    if p.items.is_some() && p.root.is_some() {
        return Ok(match p.version.unwrap_or(1) {
            0..=2 => 1,
            v => v,
        });
    }
    Err(FormatError::NotAProject("no `schema_version` and not a legacy project".into()))
}

/// Refuse to write `len` bytes when they are over `limit`: such a file would save, then fail to open.
pub fn check_size_within(len: usize, limit: u64) -> Result<(), String> {
    if len as u64 > limit {
        return Err(format!("the project is {len} bytes, over the {limit} byte limit for a project file, so it could not be opened again"));
    }
    Ok(())
}

/// [`check_size_within`] for [`MAX_PROJECT_BYTES`], the limit [`decode`] enforces.
pub fn check_project_size(len: usize) -> Result<(), String> {
    check_size_within(len, MAX_PROJECT_BYTES)
}

/// Read a project file (any supported schema).
pub fn decode(bytes: &[u8]) -> Result<Loaded, FormatError> {
    if bytes.len() as u64 > MAX_PROJECT_BYTES {
        return Err(FormatError::Corrupt(format!("project file is {} bytes, over the {MAX_PROJECT_BYTES} byte limit", bytes.len())));
    }
    let probe: Probe = serde_json::from_slice(bytes)
        .map_err(|e| if e.is_syntax() || e.is_eof() { FormatError::Corrupt(e.to_string()) } else { FormatError::NotAProject(e.to_string()) })?;
    let found = probe_version(&probe)?;
    check_supported(found)?;
    if reads_directly(found) {
        // Fast path: deserialize straight into the model.
        let env: EnvelopeIn = serde_json::from_slice(bytes).map_err(|e| FormatError::Corrupt(e.to_string()))?;
        return validate_loaded(env.loaded(found));
    }
    let doc: Value = serde_json::from_slice(bytes).map_err(|e| FormatError::Corrupt(e.to_string()))?;
    let doc = migrate_with(MIGRATIONS, doc, found)?;
    let env: EnvelopeIn = serde_json::from_value(doc).map_err(|e| FormatError::Corrupt(format!("after upgrading from schema v{found}: {e}")))?;
    validate_loaded(env.loaded(found))
}

/// Refuse only values that would overflow or exhaust memory later (`Sequence::check_bounds`);
/// structural rules such as overlaps are left to the editor, so projects that open today still open.
fn validate_loaded(mut loaded: Loaded) -> Result<Loaded, FormatError> {
    // Embedded LUT text is rendered on the hot path. Drop oversize entries at load time so a
    // hostile project cannot retain an unrenderable multi-megabyte source or repeatedly offer it
    // to renderers. Clips that refer to one simply have no LUT, like a deleted library entry.
    let max_lut = filmcraft_project::MAX_LUT_TEXT_BYTES;
    loaded.project.luts.retain(|lut| {
        let keep = lut.text.len() <= max_lut;
        if !keep {
            log::warn!("LUT `{}`: {} bytes, dropping entry above {max_lut} byte limit", lut.name, lut.text.len());
        }
        keep
    });
    // Out-of-range audio stream data is repaired, not refused: failing the load would lose the
    // whole project over one bad index. A media item keeps its first `MAX_AUDIO_STREAMS` streams; a
    // clip pointing past that plays stream 0.
    let max = filmcraft_media::MAX_AUDIO_STREAMS;
    for item in loaded.project.items.values_mut() {
        let name = item.name.clone();
        match &mut item.kind {
            filmcraft_project::ItemKind::Media(m) => {
                if let Some(video) = &m.info.video
                    && (video.width, video.height) != (0, 0)
                {
                    filmcraft_project::validate_frame_size(video.width, video.height).map_err(|e| FormatError::Corrupt(format!("media `{name}`: {e}")))?;
                }
                if m.info.audio_streams.len() > max {
                    log::warn!("media `{name}`: {} audio streams, keeping the first {max}", m.info.audio_streams.len());
                    m.info.audio_streams.truncate(max);
                }
            }
            filmcraft_project::ItemKind::Sequence(sequence) => {
                let sequence = std::sync::Arc::make_mut(sequence);
                // Hard Limiters saved before Link Channels always shared one gain, as the switch's
                // default does. Store it, on clips and on every mixer strip, so it has a control to
                // edit (upstream FilmCraft #6209; no schema step: the file stays readable by
                // earlier builds, which ignore the field).
                let tracks = sequence.audio_tracks.iter_mut().chain(&mut sequence.submix_tracks);
                let effects = tracks.flat_map(|track| track.effects.iter_mut().chain(track.items.iter_mut().flat_map(|clip| &mut clip.effects)));
                for fx in effects.chain(&mut sequence.master_effects) {
                    if fx.effect == "hard_limiter" && !fx.params.contains_key("link") {
                        fx.params.insert("link".into(), filmcraft_project::Param::new(filmcraft_project::ParamValue::Bool(true)));
                    }
                }
                for clip in sequence.audio_tracks.iter_mut().flat_map(|t| t.items.iter_mut()) {
                    if clip.audio_stream >= max {
                        log::warn!("sequence `{name}`: clip `{}` uses audio stream {}, reset to 0", clip.name, clip.audio_stream);
                        clip.audio_stream = 0;
                    }
                }
            }
            _ => {}
        }
    }
    // motion tracks: non-finite or unsorted samples dropped, counts capped (never refused)
    for track in loaded.project.motion_tracks.values_mut() {
        std::sync::Arc::make_mut(track).sanitize();
    }
    for item in loaded.project.sequences() {
        if let filmcraft_project::ItemKind::Sequence(sequence) = &item.kind {
            sequence.check_bounds().map_err(|e| FormatError::Corrupt(format!("sequence `{}`: {e}", item.name)))?;
        }
    }
    for item in loaded.project.items.values() {
        if let filmcraft_project::ItemKind::Script(doc) = &item.kind {
            doc.validate().map_err(|e| FormatError::Corrupt(format!("script `{}`: {e}", item.name)))?;
        }
    }
    // A missing linked clip must not make an otherwise sound project impossible to open.
    let valid_take_sources: std::collections::HashSet<_> = loaded
        .project
        .items
        .keys()
        .copied()
        .filter(|source| {
            loaded.project.item(*source).is_some_and(|linked| match &linked.kind {
                filmcraft_project::ItemKind::Media(_) => true,
                filmcraft_project::ItemKind::Subclip { .. } => loaded.project.resolve_media(*source).is_some(),
                filmcraft_project::ItemKind::Sequence(sequence) => sequence.multicam.is_some(),
                _ => false,
            })
        })
        .collect();
    for item in loaded.project.items.values_mut() {
        let name = item.name.clone();
        if let Some(doc) = item.as_script_mut() {
            for take in doc.slates.iter_mut().flat_map(|slate| &mut slate.takes) {
                if take.source.is_some_and(|source| !valid_take_sources.contains(&source)) {
                    log::warn!("script `{name}`: take {} lost its source, unlinked", take.id.0);
                    take.source = None;
                }
            }
        }
    }
    // Every new id is `next_id`, read from the file as is. One that lags behind the ids in it (an
    // older build, a hand edit) would hand out an id in use, and the new item replace the old (#2809).
    let project = &mut loaded.project;
    let max = project.max_id();
    let past = max.checked_add(1).ok_or_else(|| FormatError::Corrupt(format!("project ID space exhausted (id {max} in use)")))?;
    if project.next_id < past {
        log::warn!("next id {} is not past the largest id in the project, raised to {past}", project.next_id);
        project.next_id = past;
    }
    if project.next_id > Project::MAX_NEXT_ID {
        return Err(FormatError::Corrupt(format!("project ID space exhausted (next id {})", project.next_id)));
    }
    Ok(loaded)
}

fn check_supported(found: u32) -> Result<(), FormatError> {
    if found > SCHEMA_VERSION {
        return Err(FormatError::TooNew { found, supported: SCHEMA_VERSION });
    }
    if found < OLDEST_SCHEMA {
        return Err(FormatError::TooOld { found, oldest: OLDEST_SCHEMA });
    }
    Ok(())
}

/// Run `table` from schema `from` up to `table.len() + 1`, stamping `schema_version` after each step.
pub fn migrate_with(table: &[Migration], mut doc: Value, from: u32) -> Result<Value, FormatError> {
    let target = table.len() as u32 + 1;
    if from > target {
        return Err(FormatError::TooNew { found: from, supported: target });
    }
    if from == 0 {
        return Err(FormatError::TooOld { found: 0, oldest: 1 });
    }
    for v in from..target {
        let step = table[(v - 1) as usize];
        doc = step(doc).map_err(|msg| FormatError::Migration { from: v, msg })?;
        match doc.as_object_mut() {
            Some(o) => {
                o.insert("schema_version".into(), Value::from(v + 1));
            }
            None => return Err(FormatError::Migration { from: v, msg: "migration produced a non-object document".into() }),
        }
    }
    Ok(doc)
}

/// v1 → v2: wrap the bare project in the envelope and drop the per-project `version` field.
fn v1_to_v2(doc: Value) -> Result<Value, String> {
    let Value::Object(mut project) = doc else { return Err("expected a JSON object".into()) };
    project.remove("version");
    Ok(serde_json::json!({
        "format": FORMAT_ID,
        "schema_version": 2,
        "generator": "FilmCraft (schema v1)",
        "project": Value::Object(project),
    }))
}

/// v2 → v3: graphic clips added; existing data needs no change.
fn v2_to_v3(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v3 → v4: Essential Sound fields added; existing data needs no change.
fn v3_to_v4(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v4 → v5: colour-management fields added; existing data needs no change.
fn v4_to_v5(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v5 → v6: media identity and ingest settings added; existing data needs no change.
fn v5_to_v6(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v6 → v7: effect masks (Bézier mask paths as keyframable parameters); existing data needs no change.
fn v6_to_v7(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v7 → v8: multi-camera source sequences / clips and merged clips added; existing data needs no
/// change.
fn v7_to_v8(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v8 → v9: per-media-item transcripts (`project.transcripts`) added; existing data needs no change.
fn v8_to_v9(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v9 → v10: clip time interpolation, Hold Filters, Field Options and audio source channels; the
/// Modify ▸ Audio Channels map; subclips' Restrict Trims flag. Existing data needs no change.
fn v9_to_v10(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v10 → v11: search bins (`project.search_bins`), Flash Cue markers, Project Settings safe areas,
/// capture format and scratch disks. Existing data needs no change.
fn v10_to_v11(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v11 → v12: graphics templates, rolls / crawls, responsive design and per-character text styles
/// on graphic clips, and source graphics. Existing data needs no change.
fn v11_to_v12(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v12 → v13: container audio streams and per-clip stream selection. `MediaInfo` reads the old
/// `audio` field as stream zero; `TrackItem::audio_stream` defaults to zero.
fn v12_to_v13(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v13 → v14: narrations (Text to Speech). Existing data needs no change.
fn v13_to_v14(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v14 → v15: project notes. Existing data needs no change.
fn v14_to_v15(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v15 → v16: motion tracks. Existing data needs no change.
fn v15_to_v16(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v16 → v17: the taste profile. Existing data needs no change.
fn v16_to_v17(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v17 → v18: spring, steps, wiggle and custom-curve keyframes and the perceptual option.
/// Existing keyframes need no change (no `ease`: their segments are as before).
fn v17_to_v18(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v18 → v19: camera raw Source Settings on media items (`Interpretation::raw`, absent = as the
/// file says). Existing data needs no change (optional, [`RAW_SCHEMA`]).
fn v18_to_v19(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v19 → v20: Lined Script Project items. Existing data needs no change.
fn v19_to_v20(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

/// v20 → v21: marker authors, URLs and exact colours, exact label colours and the saved custom
/// swatches. Existing colours stay presets and the new fields default empty (optional,
/// [`MARKER_SCHEMA`]).
fn v20_to_v21(doc: Value) -> Result<Value, String> {
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upstream FilmCraft #6783: a project over the read limit saved, and then never opened again.
    #[test]
    fn size_check_refuses_only_over_the_limit() {
        assert!(check_size_within(10, 10).is_ok());
        let e = check_size_within(11, 10).unwrap_err();
        assert!(e.contains("11 bytes") && e.contains("10 byte limit"), "{e}");
        assert!(check_project_size(0).is_ok());
        let limit = usize::try_from(MAX_PROJECT_BYTES).unwrap();
        assert!(check_project_size(limit).is_ok() && check_project_size(limit + 1).is_err(), "the limit `decode` has");
    }

    #[test]
    fn schema_version_matches_table() {
        assert_eq!(SCHEMA_VERSION, 21);
    }

    /// Upstream FilmCraft b3a658abb (#6209): Link Channels is per clip, and a Hard Limiter saved
    /// before it opens linked, as it always sounded. The field needs no schema step: the project is
    /// written at the same schema as without it.
    #[test]
    fn limiter_link_is_per_clip_and_legacy_clips_open_linked() {
        use filmcraft_project::{ParamValue, SequenceSettings, TrackKind};
        use filmcraft_time::{FrameRate, Tick, TimeRange};

        let mut p = Project::new("Limiter");
        let rate = FrameRate::FPS_25;
        let source = p.new_sequence("Source", SequenceSettings::default(), 1, 1, None);
        let seq = p.new_sequence("Mix", SequenceSettings::default(), 1, 1, None);
        for i in 0..3 {
            let mut clip = p.make_track_item(source, TrackKind::Audio, rate.tick_of(i * 25), TimeRange::new(Tick::ZERO, rate.tick_of(25)), rate).unwrap();
            let mut fx = filmcraft_project::find_effect("hard_limiter").unwrap().instance();
            if i == 0 {
                fx.params.remove("link");
            } else if i == 1 {
                fx.param_mut("link").unwrap().value = ParamValue::Bool(false);
            }
            clip.effects.push(fx);
            p.sequence_mut(seq).unwrap().audio_tracks[0].items.push(clip);
        }
        let schema = schema_for(&p);
        let loaded = decode(&encode(&p, false)).unwrap();
        let clips = &loaded.project.sequence(seq).unwrap().audio_tracks[0].items;
        for (i, clip) in clips.iter().enumerate() {
            assert_eq!(clip.effect("hard_limiter").unwrap().param("link").unwrap().value, ParamValue::Bool(i != 1));
        }
        assert_eq!(schema_for(&loaded.project), schema, "storing the switch needs no schema step");
    }

    /// Upstream FilmCraft e2a08950d (#6209): a Hard Limiter saved before Link Channels on any
    /// mixer strip (an audio track, a submix, the Mix) opens with the switch on and editable, and
    /// the edit is saved.
    #[test]
    fn legacy_limiter_link_is_editable_on_every_mixer_strip_after_reopen() {
        use filmcraft_project::{ParamValue, SequenceSettings, Track, TrackId, TrackKind};

        let mut p = Project::new("Limiter inserts");
        let seq = p.new_sequence("Mix", SequenceSettings::default(), 1, 1, None);
        let submix = Track::new(TrackId(p.alloc_id()), TrackKind::Audio, "Submix".into());
        let mix = p.sequence_mut(seq).unwrap();
        mix.submix_tracks.push(submix);
        let mut legacy = filmcraft_project::find_effect("hard_limiter").unwrap().instance();
        legacy.params.remove("link");
        for id in mix.strip_ids() {
            mix.with_strip_mut(id, |track| track.effects.push(legacy.clone())).unwrap();
        }

        let mut reopened = decode(&encode(&p, false)).unwrap().project;
        let mix = reopened.sequence_mut(seq).unwrap();
        for id in mix.strip_ids() {
            mix.with_strip_mut(id, |track| {
                let link = track.effects[0].param_mut("link").expect("editable Link Channels");
                assert_eq!(link.value, ParamValue::Bool(true));
                link.value = ParamValue::Bool(false);
            })
            .unwrap();
        }
        let saved = decode(&encode(&reopened, false)).unwrap();
        let mix = saved.project.sequence(seq).unwrap();
        for id in mix.strip_ids() {
            assert_eq!(mix.strip(id).unwrap().effects[0].param("link").unwrap().value, ParamValue::Bool(false));
        }
    }

    #[test]
    fn damaged_sequence_settings_are_rejected_before_rendering() {
        let mut p = Project::new("Invalid sequence");
        let id = p.new_sequence("Bad", filmcraft_project::SequenceSettings::default(), 1, 1, None);
        for (width, height, sample_rate) in [(0, 90, 48000), (160, 0, 48000), (160, 90, 0), (65536, 90, 48000), (32768, 16384, 48000)] {
            let settings = &mut p.sequence_mut(id).unwrap().settings;
            (settings.width, settings.height, settings.sample_rate) = (width, height, sample_rate);
            assert!(matches!(decode(&encode(&p, false)), Err(FormatError::Corrupt(_))));
        }
    }

    /// #210 review: load-time validation refuses only overflowing values. A project that breaks a
    /// structural rule an older build may have written (overlapping or zero-length clips) still
    /// opens, as it did before; and 16K sequences are not "too large".
    #[test]
    fn structural_rule_breaks_still_open() {
        use filmcraft_project::{ItemKind, SequenceSettings, TrackKind};
        use filmcraft_time::{FrameRate, Tick, TimeRange};
        let mut p = Project::new("Legacy");
        let rate = FrameRate::FPS_24;
        let layer = p.add_item(
            "Layer",
            filmcraft_project::Label::Iris,
            ItemKind::AdjustmentLayer { width: 1920, height: 1080, rate, duration: rate.tick_of(48) },
            None,
        );
        let settings = SequenceSettings { width: 15360, height: 8640, ..Default::default() };
        let seq = p.new_sequence("Sequence 01", settings, 1, 1, None);
        let range = TimeRange::new(Tick::ZERO, rate.tick_of(48));
        let a = p.make_track_item(layer, TrackKind::Video, Tick::ZERO, range, rate).unwrap();
        let b = p.make_track_item(layer, TrackKind::Video, rate.tick_of(24), range, rate).unwrap();
        let mut c = p.make_track_item(layer, TrackKind::Video, rate.tick_of(200), range, rate).unwrap();
        c.duration = Tick::ZERO;
        p.sequence_mut(seq).unwrap().video_tracks[0].items = vec![a, b, c];
        assert!(p.sequence(seq).unwrap().check().is_err(), "the sequence breaks the editor's invariants");
        let loaded = decode(&encode(&p, false)).unwrap_or_else(|e| panic!("a project that opened before is refused: {e}"));
        assert_eq!(loaded.project.sequence(seq).unwrap().video_tracks[0].items.len(), 3);
    }

    /// Effects that act like the reference only on new instances (upstream FilmCraft 351ca1073 and
    /// the series after it): open → save → reopen keeps each instance as it was. One from a project
    /// saved before the change (no hidden flag) comes back without the flag and with its keyframes,
    /// so it renders as before; a new instance keeps the flag. No schema step is involved.
    #[test]
    fn hidden_reference_flags_survive_save_and_reopen() {
        use filmcraft_project::{Keyframe, ParamValue, SequenceSettings, TrackKind};
        use filmcraft_time::{FrameRate, Tick, TimeRange};
        // (effect, a keyframed parameter, the flag's name as files store it)
        const FLAGGED: &[(&str, &str, &str)] = &[
            ("vr_projection", "pan", "reference_sign"),
            ("rotate_3d", "rot_x", "reference_sign"),
            ("convolution_reverb", "mix", "reference_stereo"),
            ("convolution_reverb", "width", "convolution_room_decay"),
            ("fft_filter", "p1_gain", "fft_linear_hz"),
            ("dynamics_rack", "output", "held_level"),
            ("lens_distortion", "curvature", "reference_sign"),
            ("light_leaks", "intensity", "reference_light_leaks"),
        ];

        let mut p = Project::new("Reference flags");
        let rate = FrameRate::FPS_25;
        let source = p.new_sequence("Source", SequenceSettings::default(), 1, 1, None);
        let seq = p.new_sequence("Sequence 01", SequenceSettings::default(), 1, 1, None);
        let mut clip = p.make_track_item(source, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(50)), rate).unwrap();
        for (effect, param, flag) in FLAGGED {
            let mut new = filmcraft_project::find_effect(effect).unwrap().instance();
            new.param_mut(param).unwrap().keyframes =
                vec![Keyframe::new(Tick::ZERO, ParamValue::Float(0.0)), Keyframe::new(rate.tick_of(25), ParamValue::Float(30.0))];
            assert_eq!(new.param(flag).map(|p| &p.value), Some(&ParamValue::Bool(true)), "a new {effect} has no `{flag}`");
            let mut old = new.clone();
            old.params.remove(*flag);
            clip.effects.extend([old, new]);
        }
        // the clip's own effects (Motion's auto points are NaN, which never compares equal)
        let flagged = |fx: &[filmcraft_project::EffectInstance]| fx.iter().filter(|e| FLAGGED.iter().any(|f| f.0 == e.effect)).cloned().collect::<Vec<_>>();
        let effects = flagged(&clip.effects);
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(clip);

        let opened = decode(&encode(&p, true)).unwrap();
        assert!(!opened.migrated());
        let reopened = decode(&encode(&opened.project, true)).unwrap().project;
        let after = flagged(&reopened.sequence(seq).unwrap().video_tracks[0].items[0].effects);
        assert_eq!(after, effects);
        for (i, (effect, _, flag)) in FLAGGED.iter().enumerate() {
            let (old, new) = (&after[2 * i], &after[2 * i + 1]);
            assert!(old.param(flag).is_none(), "the saved {effect} keeps its earlier behaviour");
            assert_eq!(new.param(flag).map(|p| &p.value), Some(&ParamValue::Bool(true)), "the new {effect} keeps the reference behaviour");
        }
    }

    #[test]
    fn roundtrip_current() {
        let p = Project::new("Round Trip");
        for pretty in [true, false] {
            let b = encode(&p, pretty);
            let l = decode(&b).unwrap();
            assert_eq!(l.project, p);
            assert_eq!(l.schema_version, schema_for(&p));
            assert!(!l.migrated());
            assert_eq!(l.generator.as_deref(), Some(generator().as_str()));
        }
    }

    #[test]
    fn damaged_script_ids_are_rejected_and_missing_links_are_unbound_on_load() {
        use filmcraft_project::{ItemId, ItemKind, Label, ScriptColor, ScriptDocument, ScriptSlate, ScriptSlateId, ScriptTake, ScriptTakeId};
        use std::sync::Arc;
        let mut p = Project::new("script validation");
        let doc = ScriptDocument::from_text("one\ntwo").unwrap();
        let first = doc.lines[0].id;
        let second = doc.lines[1].id;
        let script = p.add_item("dialogue", Label::Blue, ItemKind::Script(Arc::new(doc)), None);
        assert!(decode(&encode(&p, false)).is_ok());
        let doc = p.item_mut(script).unwrap().as_script_mut().unwrap();
        doc.lines[1].id = first;
        assert!(matches!(decode(&encode(&p, false)), Err(FormatError::Corrupt(_))));
        let doc = p.item_mut(script).unwrap().as_script_mut().unwrap();
        doc.lines[1].id = second;
        doc.next_id = second.0;
        assert!(matches!(decode(&encode(&p, false)), Err(FormatError::Corrupt(_))));
        let doc = p.item_mut(script).unwrap().as_script_mut().unwrap();
        doc.next_id = 5;
        doc.slates.push(ScriptSlate {
            outline_color: ScriptColor::Rose,
            id: ScriptSlateId(3),
            name: "setup".into(),
            thumbnail_line: None,
            thumbnail_x: None,
            takes: vec![ScriptTake {
                id: ScriptTakeId(4),
                source: Some(ItemId(999)),
                source_name: "gone".into(),
                start_line: first,
                end_line: second,
                thumbnail_time: None,
                color: ScriptColor::Blue,
                line_colors: vec![],
                offscreen_lines: vec![],
                marks: vec![],
                source_identity: None,
            }],
        });
        // Both load repairs must apply together: stale project IDs and missing Script sources.
        p.next_id = script.0;
        let repaired = decode(&encode(&p, false)).unwrap();
        assert!(repaired.project.next_id > script.0);
        assert_eq!(repaired.project.item(script).unwrap().as_script().unwrap().slates[0].outline_color, ScriptColor::Rose);
        let take = &repaired.project.item(script).unwrap().as_script().unwrap().slates[0].takes[0];
        assert_eq!(take.source, None);
        assert_eq!(take.source_name, "gone");
        p.item_mut(script).unwrap().as_script_mut().unwrap().slates[0].takes[0].source = None;
        assert!(decode(&encode(&p, false)).is_ok(), "unlinked take slots remain valid");
    }

    #[test]
    fn oversized_embedded_luts_are_dropped_on_load() {
        let mut p = Project::new("LUT limit");
        p.luts.push(filmcraft_project::ProjectLut {
            id: "huge".into(),
            name: "huge".into(),
            source_path: None,
            format: "cube".into(),
            text: "#".repeat(filmcraft_project::MAX_LUT_TEXT_BYTES + 1).into(),
        });
        let loaded = decode(&encode(&p, false)).unwrap();
        assert!(loaded.project.luts.is_empty());
    }

    /// What is open is stored beside the project. A file without it, or with one that cannot be
    /// read, opens all the same.
    #[test]
    fn the_view_is_kept_beside_the_project_and_never_stops_a_file_from_opening() {
        use filmcraft_project::{ItemId, SequenceSettings, SequenceView};
        let mut p = Project::new("Tabs");
        let seq = p.new_sequence("Sequence 01", SequenceSettings::default(), 1, 1, None);
        let view = ProjectView {
            script_tabs: Default::default(),
            open_sequences: vec![seq],
            active_sequence: Some(seq),
            sequences: [(seq, SequenceView { pps: 80.0, scroll: 1.5, v_scroll: 0.0, a_scroll: 4.0, video_track_h: 60.0, audio_track_h: 56.0 })].into(),
            playheads: [(seq, filmcraft_time::Tick(3 * filmcraft_time::TICKS_PER_SECOND))].into(),
        };
        for pretty in [true, false] {
            let l = decode(&encode_with_view(&p, Some(&view), pretty)).unwrap();
            assert_eq!((l.view.as_ref(), &l.project), (Some(&view), &p));
            assert_eq!(decode(&encode(&p, pretty)).unwrap().view, None);
        }
        // the project is the same bytes with or without a view beside it
        let mut doc: Value = serde_json::from_slice(&encode_with_view(&p, Some(&view), false)).unwrap();
        assert_eq!(doc["project"], serde_json::from_slice::<Value>(&encode(&p, false)).unwrap()["project"]);
        // a view that is not one: dropped, the project loads
        for junk in [serde_json::json!(7), serde_json::json!({"open_sequences": {"a": 1}}), serde_json::json!({"sequences": [1]}), Value::Null] {
            doc["view"] = junk;
            let l = decode(&serde_json::to_vec(&doc).unwrap()).unwrap();
            assert_eq!((l.view, &l.project), (None, &p));
        }
        // unknown ids are not this crate's business (the editor checks them against the project)
        doc["view"] = serde_json::json!({"open_sequences": [424242]});
        assert_eq!(decode(&serde_json::to_vec(&doc).unwrap()).unwrap().view.unwrap().open_sequences, [ItemId(424242)]);
    }

    /// A clip with unresolved "auto" points (NaN) is written with `null` coordinates. Such a file
    /// used to be refused as damaged; it opens, and the points are still "auto".
    #[test]
    fn auto_points_written_as_null_open_again() {
        use filmcraft_project::{ItemKind, SequenceSettings, TrackKind};
        use filmcraft_time::{FrameRate, Tick, TimeRange};
        let mut p = Project::new("Imported");
        let layer = p.add_item(
            "Layer",
            filmcraft_project::Label::Iris,
            ItemKind::AdjustmentLayer { width: 3840, height: 2160, rate: FrameRate::FPS_24, duration: FrameRate::FPS_24.tick_of(48) },
            None,
        );
        let seq = p.new_sequence("Sequence 01", SequenceSettings::default(), 1, 1, None);
        let ti = p.make_track_item(layer, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(48)), FrameRate::FPS_24).unwrap();
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(ti);
        for pretty in [true, false] {
            let bytes = encode(&p, pretty);
            let text = String::from_utf8(bytes.clone()).unwrap();
            assert!(text.replace([' ', '\n'], "").contains(r#"{"Vec2":{"x":null,"y":null}}"#), "the file holds NaN points as null");
            let l = decode(&bytes).unwrap_or_else(|e| panic!("a file with `null` points is refused: {e}"));
            let motion = l.project.sequence(seq).unwrap().video_tracks[0].items[0].effect("motion").unwrap().clone();
            let anchor = motion.params["anchor"].value.as_vec2().unwrap();
            assert!(anchor.x.is_nan() && anchor.y.is_nan(), "still auto");
            assert_eq!(motion.params["scale"].value.as_f64(), Some(100.0));
            assert_eq!(encode(&l.project, pretty), bytes, "and the file is written back the same");
            // a `null` where no "auto" exists is still a damaged file
            let broken = text.replacen("3840", "null", 1);
            assert!(matches!(decode(broken.as_bytes()), Err(FormatError::Corrupt(_))));
        }
    }

    #[test]
    fn envelope_has_explicit_schema_version() {
        let v: Value = serde_json::from_slice(&encode(&Project::new("x"), true)).unwrap();
        assert_eq!(v["schema_version"], schema_for(&Project::new("x")));
        assert_eq!(v["format"], FORMAT_ID);
        assert!(v["project"]["items"].is_object());
        assert!(v["project"].get("version").is_none());
    }

    /// A project without Script items is written at the schema below the Script step, so builds
    /// from before Lined Script (AutoCut 0.15.0 reads up to v18) keep opening it; one with a
    /// Script item is written at the Script schema, which those builds refuse cleanly.
    #[test]
    fn only_projects_with_scripts_need_the_script_schema() {
        use filmcraft_project::{ItemKind, Label, ScriptDocument};
        let mut p = Project::new("no script");
        assert!(OPTIONAL_STEPS.iter().any(|(step, _)| *step == SCRIPT_SCHEMA), "the Script step is optional");
        assert!(SCRIPT_SCHEMA < SCHEMA_VERSION && OPTIONAL_STEPS.iter().all(|(step, _)| *step <= SCHEMA_VERSION));
        assert_eq!(schema_for(&p), 18, "neither optional step is needed");
        let plain = encode(&p, false);
        let v: Value = serde_json::from_slice(&plain).unwrap();
        assert_eq!(v["schema_version"], 18);
        let l = decode(&plain).unwrap();
        assert_eq!((l.schema_version, l.migrated()), (18, false), "a v18 file without scripts is not an upgrade");
        assert_eq!(l.project, p);
        // a file from before the Script step still upgrades (and says so)
        let mut older = v.clone();
        older["schema_version"] = Value::from(17);
        assert!(decode(&serde_json::to_vec(&older).unwrap()).unwrap().migrated());
        let script = p.add_item("Script", Label::Blue, ItemKind::Script(std::sync::Arc::new(ScriptDocument::from_text("one").unwrap())), None);
        assert_eq!(schema_for(&p), SCRIPT_SCHEMA);
        let bytes = encode(&p, false);
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["schema_version"], SCRIPT_SCHEMA);
        let l = decode(&bytes).unwrap();
        assert!(!l.migrated());
        assert!(l.project.item(script).and_then(|i| i.as_script()).is_some());
        // a hand-stamped v18 file holding a script still reads, and is an upgrade
        let mut stamped = v;
        stamped["schema_version"] = Value::from(18);
        let l = decode(&serde_json::to_vec(&stamped).unwrap()).unwrap();
        assert!(l.migrated());
        assert_eq!(l.project, p);
        // what an older build sees: a version it refuses with a clear message, not a parse error
        let e = migrate_with(&MIGRATIONS[..17], serde_json::from_slice(&bytes).unwrap(), SCRIPT_SCHEMA).unwrap_err();
        assert!(matches!(e, FormatError::TooNew { found: 20, supported: 18 }));
        assert!(e.to_string().contains("newer version of FilmCraft"), "{e}");
        assert!(reads_directly(18) && reads_directly(19) && reads_directly(20) && reads_directly(21) && !reads_directly(17));
    }

    /// Camera raw Source Settings are an optional step too: only a project with them is written
    /// at [`RAW_SCHEMA`], and one with a script as well at the Script schema above it.
    #[test]
    fn only_projects_with_raw_settings_need_the_raw_schema() {
        use filmcraft_media::raw::RawSettings;
        use filmcraft_media::{DemoScene, Generator, MediaSource};
        use filmcraft_project::{ItemKind, Label, ScriptDocument};
        use filmcraft_project::{MediaClip, MediaRef};
        let mut p = Project::new("raw");
        let info = filmcraft_media::generators::GeneratorSource::demo(DemoScene::OceanSunset).info().clone();
        let clip = MediaClip {
            media: MediaRef::Generator(Generator::Demo(DemoScene::OceanSunset)),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            identity: None,
        };
        let media = p.add_item("clip", Label::Iris, ItemKind::Media(clip), None);
        assert_eq!(schema_for(&p), 18);
        p.item_mut(media).and_then(|i| i.as_media_mut()).unwrap().interpret.raw = Some(RawSettings { exposure: 0.5, ..Default::default() });
        assert_eq!(schema_for(&p), RAW_SCHEMA);
        let bytes = encode(&p, false);
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["schema_version"], RAW_SCHEMA);
        let l = decode(&bytes).unwrap();
        assert_eq!((l.schema_version, l.migrated()), (RAW_SCHEMA, false));
        assert_eq!(l.project, p);
        // the same project stamped v18 (an older build's view) reads and is an upgrade
        let mut stamped = v;
        stamped["schema_version"] = Value::from(18);
        let l = decode(&serde_json::to_vec(&stamped).unwrap()).unwrap();
        assert!(l.migrated());
        assert_eq!(l.project, p);
        let e = migrate_with(&MIGRATIONS[..17], serde_json::from_slice(&bytes).unwrap(), RAW_SCHEMA).unwrap_err();
        assert!(matches!(e, FormatError::TooNew { found: 19, supported: 18 }));
        p.add_item("Script", Label::Blue, ItemKind::Script(std::sync::Arc::new(ScriptDocument::from_text("one").unwrap())), None);
        assert_eq!(schema_for(&p), SCRIPT_SCHEMA);
    }

    /// Marker and label properties are an optional step: a plain project stays at v18, and each
    /// property alone (a swatch, a swatch name, a marker author, URL or exact colour, an exact
    /// item or clip label colour) moves it to [`MARKER_SCHEMA`], which older builds refuse
    /// instead of dropping the property when they save.
    #[test]
    fn only_projects_with_marker_properties_need_the_marker_schema() {
        use filmcraft_project::{HexColor, Label, Marker, MarkerId, MarkerKind, SequenceSettings};
        use filmcraft_time::Tick;
        let mut p = Project::new("markers");
        let seq = p.new_sequence("Sequence", SequenceSettings::default(), 1, 1, None);
        let marker = Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id: MarkerId(p.alloc_id()),
            start: Tick::ZERO,
            duration: Tick::ZERO,
            name: "plain".into(),
            comment: String::new(),
            kind: MarkerKind::Comment,
            color: Label::Rose,
        };
        if let Some(q) = p.sequence_mut(seq) {
            q.markers.push(marker.clone());
        }
        assert_eq!(schema_for(&p), 18, "preset markers need no step");
        let colour = HexColor::parse("#12ABCD").unwrap();
        let changes: [&dyn Fn(&mut Project); 6] = [
            &|p| p.custom_colors.push(colour),
            &|p| {
                p.custom_color_names.insert(colour, "Review".into());
            },
            &|p| p.sequence_mut(seq).unwrap().markers[0].author = "Editor".into(),
            &|p| p.sequence_mut(seq).unwrap().markers[0].url = "https://example.com".into(),
            &|p| p.sequence_mut(seq).unwrap().markers[0].custom_color = Some(colour),
            &|p| p.item_mut(seq).unwrap().custom_label_color = Some(colour),
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut q = p.clone();
            change(&mut q);
            assert_eq!(schema_for(&q), MARKER_SCHEMA, "change {i}");
            let bytes = encode(&q, false);
            let v: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(v["schema_version"], MARKER_SCHEMA);
            let l = decode(&bytes).unwrap();
            assert_eq!((l.schema_version, l.migrated()), (MARKER_SCHEMA, false));
            assert_eq!(l.project, q, "change {i} round-trips");
            // what an older build sees: a version it refuses, not a silent loss on save
            let e = migrate_with(&MIGRATIONS[..17], serde_json::from_slice(&bytes).unwrap(), MARKER_SCHEMA).unwrap_err();
            assert!(matches!(e, FormatError::TooNew { found: 21, supported: 18 }), "{e}");
        }
        // a plain v18 file reads straight into the model, with the new fields empty
        let plain = encode(&p, false);
        let l = decode(&plain).unwrap();
        assert_eq!((l.schema_version, l.migrated()), (18, false));
        assert_eq!(l.project, p);
        assert!(!String::from_utf8_lossy(&plain).contains("custom_color"), "plain projects keep their v18 shape");
    }

    #[test]
    fn refuses_newer() {
        let mut v: Value = serde_json::from_slice(&encode(&Project::new("x"), false)).unwrap();
        v["schema_version"] = Value::from(SCHEMA_VERSION + 1);
        let e = decode(&serde_json::to_vec(&v).unwrap()).unwrap_err();
        assert!(matches!(e, FormatError::TooNew { .. }));
        assert!(e.to_string().contains("newer version of FilmCraft"), "{e}");
    }

    #[test]
    fn rejects_foreign_and_damaged() {
        assert!(matches!(decode(br#"{"hello": 1}"#), Err(FormatError::NotAProject(_))));
        assert!(matches!(decode(br#"{"format":"other","schema_version":1}"#), Err(FormatError::NotAProject(_))));
        let b = encode(&Project::new("x"), false);
        assert!(matches!(decode(&b[..b.len() / 2]), Err(FormatError::Corrupt(_))));
    }

    #[test]
    fn chain_runs_each_step_in_order() {
        fn a(mut d: Value) -> Result<Value, String> {
            d["trail"] = Value::from(format!("{}a", d["trail"].as_str().unwrap_or("")));
            Ok(d)
        }
        fn b(mut d: Value) -> Result<Value, String> {
            d["trail"] = Value::from(format!("{}b", d["trail"].as_str().unwrap_or("")));
            Ok(d)
        }
        fn fail(_: Value) -> Result<Value, String> {
            Err("boom".into())
        }
        let table: &[Migration] = &[a, b, a];
        let out = migrate_with(table, serde_json::json!({}), 1).unwrap();
        assert_eq!(out["trail"], "aba");
        assert_eq!(out["schema_version"], 4);
        let out = migrate_with(table, serde_json::json!({}), 3).unwrap();
        assert_eq!(out["trail"], "a");
        let out = migrate_with(table, serde_json::json!({"x": 1}), 4).unwrap();
        assert_eq!(out, serde_json::json!({"x": 1}));
        assert!(matches!(migrate_with(table, serde_json::json!({}), 5), Err(FormatError::TooNew { found: 5, supported: 4 })));
        let e = migrate_with(&[a, fail], serde_json::json!({}), 1).unwrap_err();
        assert!(matches!(e, FormatError::Migration { from: 2, .. }), "{e}");
    }
}
