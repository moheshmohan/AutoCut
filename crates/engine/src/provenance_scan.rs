//! Provenance for what the project already holds: records inferred for items imported or made
//! before records existed, and the items a sequence would lose for good if their files went
//! (plan `provenance-and-backup-2026-12`, §3).
//!
//! | command | does |
//! |---|---|
//! | `provenance.scan` | infers records for `items` (default: every media item) from what the project and the disk already say, and reports per item what it found and how sure it is; `write: true` writes the findings that are `certain` or `likely` into the records, as one undo step |
//! | `provenance.atRisk` | the media `sequence` (default: the active one) uses, nests and subclips followed, that has no replayable recipe, no source pointer and no backup: what a cleanup would lose for good (`missing` says which are gone already), and the missing items that can be restored and how |
//!
//! What `provenance.scan` reads, and how sure each finding is:
//!
//! | source | finding | confidence |
//! |---|---|---|
//! | `file` | the file's size and fingerprint recorded at import ([`MediaIdentity`]) | certain |
//! | `googlePhotosCache` | a path in the picker's download cache, `…/google-photos/cache/<media item id>/<file>` | certain |
//! | `pickerSidecar` | the picker's `<file>.json` beside the file (`googlePhotosId`) | certain |
//! | `narration` | the item's entry in the project's narrations (Text to Speech): its settings and the voice's model | certain |
//! | `logNote` | a neural music Log Note (`<model> · seed <n> · <s> s · shift <n> · …`) and its Description: the request, not bit-exact | certain |
//! | `generatedFolder` | a file in a folder AutoCut makes (`Generated Audio`, `Generated`, `Narrations`) or named as it names what it makes (`Generated Image 3.png`): generated, recipe unknown; `Voice-over Recordings`: recorded | likely |
//! | `frameAtlas` | a FrameAtlas asset with the same file name and the same capture time or length (and size: certain); one only, else possible | likely |
//!
//! Only `certain` and `likely` findings are written; `possible` ones are reported. A record a
//! newer build wrote is left alone. FrameAtlas is asked through [`AssetCatalog`], over its loopback
//! MCP (decided 2026-11-22: AutoCut never opens FrameAtlas's database). AutoCut has no client for
//! that MCP yet, so without one installed ([`ProvenanceState::catalog`]) the report says FrameAtlas
//! is not connected and nothing is asked.
//!
//! **Hostile input.** Paths, sidecars, Log Notes, records and catalogue answers come from files
//! and other programs: ids are checked (letters, digits, `-` and `_`, at most 256), numbers are
//! range-checked, strings capped, lists and walks bounded. Nothing here panics.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use filmcraft_project::provenance::{self as pv, FrameAtlas, GooglePhotos, Origin, Provenance};
use filmcraft_project::{ItemId, ItemKind, MediaClip, MediaRef};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad};
use crate::{EngineError, Result, Session};

pub const SCAN: &str = "provenance.scan";
pub const AT_RISK: &str = "provenance.atRisk";

/// Most items one scan looks at.
pub const MAX_ITEMS: usize = 10_000;
/// Most FrameAtlas lookups one scan makes.
pub const MAX_LOOKUPS: usize = 2_000;
/// Most catalogue matches read from one answer.
pub const MAX_MATCHES: usize = 16;
/// The longest Google Photos media item id taken from a path or a catalogue.
pub const MAX_ID_CHARS: usize = 256;
/// The longest Log Note read.
const MAX_NOTE_CHARS: usize = 1024;
/// The longest prompt taken from a Description.
const MAX_PROMPT_CHARS: usize = 4096;
/// Most project items a sequence walk visits, and how deep nests go.
const MAX_WALK: usize = 20_000;
const MAX_NEST_DEPTH: usize = 64;
/// FrameAtlas lookups that fail in a row before a scan stops asking.
const MAX_LOOKUP_FAILURES: usize = 3;
/// Two capture times this close (seconds) are the same moment.
const SAME_MOMENT_SECONDS: i64 = 2;
/// Two lengths this close (seconds) are the same.
const SAME_LENGTH_SECONDS: f64 = 0.5;

/// What the report says when no FrameAtlas client is installed.
pub const NOT_CONNECTED: &str = "not connected: AutoCut has no client for FrameAtlas's loopback MCP yet, so the catalogue was not asked (Google Photos, narration and Log Note findings do not need it)";

/// Folders AutoCut writes what it makes into.
const GENERATED_FOLDERS: [&str; 3] = ["Generated Audio", "Generated", "Narrations"];
/// Folder voice-over takes are recorded into.
const RECORDED_FOLDER: &str = "Voice-over Recordings";
/// How AutoCut names what it makes (`<prefix> <n>.<ext>`).
const GENERATED_NAMES: [&str; 5] = ["Generated Image", "Generated Video", "Generated Sound", "Generated Music", "Rendered Scene"];

/// How sure a finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    /// Reported only: a weak match.
    Possible,
    /// Inferred from a name or a unique catalogue match: written.
    Likely,
    /// Stated by a file, a sidecar or the project itself: written.
    Certain,
}

impl Confidence {
    pub fn as_str(self) -> &'static str {
        match self {
            Confidence::Possible => "possible",
            Confidence::Likely => "likely",
            Confidence::Certain => "certain",
        }
    }

    /// Whether `provenance.scan {write: true}` writes it.
    pub fn written(self) -> bool {
        self >= Confidence::Likely
    }
}

/// What FrameAtlas's catalogue is asked about one file: by asset when the record names one, else
/// by name, capture time, length and size.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    /// RFC 3339.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captured: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
}

/// One catalogue asset as FrameAtlas answers it (hostile: [`AssetMatch::checked`] before use).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AssetMatch {
    pub asset_id: String,
    pub provider: Option<String>,
    pub source_id: Option<String>,
    pub library_media_id: Option<String>,
    pub file_name: Option<String>,
    /// RFC 3339.
    pub captured: Option<String>,
    pub duration_seconds: Option<f64>,
    pub bytes: Option<u64>,
    /// Where the catalogue last saw the file on this computer.
    pub local_path: Option<String>,
}

impl AssetMatch {
    /// The match with its strings capped and its numbers sane, or `None` when it names no asset.
    pub fn checked(mut self) -> Option<AssetMatch> {
        let cap = |s: Option<String>| s.map(|t| t.trim().chars().take(pv::MAX_TEXT_CHARS).collect::<String>()).filter(|t| !t.is_empty() && !t.contains('\0'));
        let id: String = self.asset_id.trim().chars().take(MAX_ID_CHARS).collect();
        if id.is_empty() || id.contains('\0') {
            return None;
        }
        self.asset_id = id;
        self.provider = cap(self.provider);
        self.source_id = cap(self.source_id);
        self.library_media_id = cap(self.library_media_id);
        self.file_name = cap(self.file_name);
        self.captured = cap(self.captured);
        self.local_path = cap(self.local_path).filter(|p| std::path::Path::new(p).is_absolute());
        self.duration_seconds = self.duration_seconds.filter(|d| d.is_finite() && *d >= 0.0);
        Some(self)
    }
}

/// FrameAtlas's catalogue as AutoCut reaches it: over FrameAtlas's loopback MCP (decided
/// 2026-11-22), never by opening its database. Hosts install one in [`ProvenanceState::catalog`];
/// tests a fake.
pub trait AssetCatalog: Send + Sync {
    /// The assets that could be the file `q` describes (at most a few; more are ignored).
    /// Blocking: one short local request.
    fn lookup(&self, q: &AssetQuery) -> std::result::Result<Vec<AssetMatch>, String>;
}

/// Where provenance looks for what the project lost, and what it can ask: hosts and tests set it.
#[derive(Default)]
pub struct ProvenanceState {
    /// FrameAtlas's catalogue (None: not connected; the reports say so).
    pub catalog: Option<Arc<dyn AssetCatalog>>,
    /// The Google Photos picker's download cache (None: `<data>/google-photos/cache`).
    pub cache_root: Option<PathBuf>,
    /// Folders `provenance.restore` searches when it is given no `roots` (None: the user's media
    /// folders: Movies, Videos, Pictures, Music, Downloads, Desktop).
    pub media_roots: Option<Vec<PathBuf>>,
    /// What makes a recipe's media again (None: [`crate::provenance_restore::SessionReplayer`]).
    pub replayer: Option<Arc<dyn crate::provenance_restore::Replayer>>,
    /// The project's backup album (AV290; None: that step is skipped).
    pub backup: Option<Arc<dyn crate::provenance_restore::BackupSource>>,
    /// The Google Photos picker agent, for picking a source again (None: not in this app).
    pub repicker: Option<Arc<dyn crate::provenance_restore::Repicker>>,
    /// Restore jobs not applied yet, the items each one skipped, and the reports of finished ones.
    pub restores: Vec<crate::provenance_restore::PendingRestore>,
    pub skipped: std::collections::HashMap<u64, Vec<Value>>,
    pub finished: std::collections::BTreeMap<u64, Value>,
}

impl ProvenanceState {
    /// The picker's download cache: the one set, else `<data>/google-photos/cache`.
    pub fn cache_root(&self) -> Option<PathBuf> {
        self.cache_root.clone().or_else(|| crate::autosave::default_data_dir().map(|d| d.join("google-photos").join("cache")))
    }
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: SCAN,
            label: "Scan Clip Provenance",
            menu: &[],
            shortcut: None,
            params: r#"{"items":[id]?,"write":bool=false}"#,
            enabled: always,
            run: scan,
            journal: true,
        },
        CommandSpec {
            id: AT_RISK,
            label: "Media at Risk",
            menu: &[],
            shortcut: None,
            params: r#"{"sequence":id?}"#,
            enabled: always,
            run: at_risk_cmd,
            journal: false,
        },
    ]
}

// ---- small readers ------------------------------------------------------------------------

/// A Google Photos media item id as the cache and the picker write it: letters, digits, `-` and
/// `_`, at most [`MAX_ID_CHARS`], not only `_`.
pub fn clean_id(id: &str) -> Option<String> {
    let id = id.trim();
    let ok = !id.is_empty()
        && id.chars().count() <= MAX_ID_CHARS
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && id.chars().any(|c| c != '_');
    ok.then(|| id.to_string())
}

/// The media item id of a path in the picker's download cache
/// (`…/google-photos/cache/<media item id>/<file>`), when it is one.
pub fn cache_path_id(path: &str) -> Option<String> {
    let norm = path.replace('\\', "/");
    let parts: Vec<&str> = norm.split('/').collect();
    let n = parts.len();
    if n < 4 {
        return None;
    }
    let (root, cache, id, file) = (parts.get(n - 4)?, parts.get(n - 3)?, parts.get(n - 2)?, parts.get(n - 1)?);
    if *root != "google-photos" || *cache != "cache" || file.is_empty() {
        return None;
    }
    clean_id(id)
}

/// The path's folder names and file name.
fn components(path: &str) -> Vec<String> {
    path.replace('\\', "/").split('/').filter(|c| !c.is_empty()).map(str::to_string).collect()
}

/// What AutoCut's own naming says of a file: made (in a generated folder or named as AutoCut
/// names what it makes), recorded (in the voice-over folder), or nothing.
pub fn generated_by_name(path: &str) -> Option<Origin> {
    let parts = components(path);
    let (file, folders) = parts.split_last()?;
    if folders.iter().any(|f| f == RECORDED_FOLDER) {
        return Some(Origin::Recorded);
    }
    if folders.iter().any(|f| GENERATED_FOLDERS.contains(&f.as_str())) {
        return Some(Origin::Generated);
    }
    let stem = file.rsplit_once('.').map_or(file.as_str(), |(s, _)| s);
    let numbered =
        |prefix: &str| stem.strip_prefix(prefix).and_then(|r| r.strip_prefix(' ')).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    GENERATED_NAMES.iter().any(|p| numbered(p)).then_some(Origin::Generated)
}

/// The recipe a neural music Log Note states (`music.generateNeural` writes
/// `<model> · seed <n> · <s> s · shift <n>[ · <bpm> BPM][ · <key>][ · <n>/4]`), with the item's
/// Description as the prompt. `None` unless the model is one AutoCut knows and the seed reads.
pub fn neural_music_recipe(note: &str, description: Option<&str>) -> Option<pv::Recipe> {
    if note.chars().count() > MAX_NOTE_CHARS {
        return None;
    }
    let mut parts = note.split(" · ").map(str::trim);
    let model = parts.next()?;
    let pkg = filmcraft_acestep::catalog::model(model)?;
    let mut params = serde_json::Map::new();
    let mut seed = None;
    for part in parts {
        if let Some(n) = part.strip_prefix("seed ") {
            seed = Some(n.trim().parse::<u64>().ok()?);
        } else if let Some(n) = part.strip_suffix(" BPM") {
            let bpm = n.trim().parse::<u32>().ok().filter(|b| (20..=400).contains(b))?;
            params.insert("bpm".into(), json!(bpm));
        } else if let Some(n) = part.strip_prefix("shift ") {
            let shift = n.trim().parse::<u32>().ok().filter(|s| (1..=3).contains(s))?;
            params.insert("shift".into(), json!(shift));
        } else if let Some(n) = part.strip_suffix(" s") {
            let secs = n.trim().parse::<f64>().ok().filter(|s| s.is_finite() && *s > 0.0 && *s <= 3600.0)?;
            params.insert("seconds".into(), json!(secs));
        } else if let Some(n) = part.strip_suffix("/4") {
            let t = n.trim().parse::<u32>().ok().filter(|t| matches!(t, 2 | 3 | 4 | 6))?;
            params.insert("timeSignature".into(), json!(t));
        } else if !part.is_empty() && part.chars().count() <= 32 && !params.contains_key("key") {
            params.insert("key".into(), json!(part));
        } else {
            return None;
        }
    }
    let seed = seed?;
    params.insert("seed".into(), json!(seed));
    params.insert("model".into(), json!(model));
    if let Some(d) = description.map(str::trim).filter(|d| !d.is_empty()) {
        params.insert("prompt".into(), json!(d.chars().take(MAX_PROMPT_CHARS).collect::<String>()));
    }
    let mut r = crate::provenance::recipe("music.generateNeural", Value::Object(params), Some(seed), false);
    // the build that wrote the note is not known: the note says what was asked, not with what
    r.app = None;
    r.model = Some(pv::ModelRef { id: model.to_string(), weights: Some(crate::provenance::catalog_pin(pkg.files.iter().map(|f| (f.name, f.sha256)))) });
    Some(r)
}

/// Unix seconds of an RFC 3339 time.
pub(crate) fn unix_of(t: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(t.trim()).ok().map(|d| d.timestamp())
}

/// Whether two RFC 3339 times are the same moment (within [`SAME_MOMENT_SECONDS`]).
pub(crate) fn same_moment(a: &str, b: &str) -> bool {
    matches!((unix_of(a), unix_of(b)), (Some(x), Some(y)) if x.abs_diff(y) <= SAME_MOMENT_SECONDS.unsigned_abs())
}

/// The media file's path (None for media made by a built-in generator).
pub(crate) fn file_path(m: &MediaClip) -> Option<&str> {
    match &m.media {
        MediaRef::File { path } => Some(path.as_str()),
        MediaRef::Generator(_) => None,
    }
}

/// The item's file is gone: made offline, or not found where the project says it is.
pub(crate) fn is_missing(s: &Session, m: &MediaClip) -> bool {
    match file_path(m) {
        None => false,
        Some(path) => m.offline || s.media.follow(path).ok().is_none_or(|file| s.services.file_size(&file).is_err()),
    }
}

/// The length a catalogue compares: a still has none.
fn duration_of(m: &MediaClip) -> Option<f64> {
    let still = matches!(m.info.kind, filmcraft_media::MediaKind::Still);
    let d = m.info.duration.seconds();
    (!still && d.is_finite() && d > 0.0).then_some(d)
}

/// When the item was captured: its record's, else its picker sidecar's or the file's own.
pub(crate) fn captured_of(rec: &Provenance, path: Option<&str>) -> Option<String> {
    rec.file
        .as_ref()
        .and_then(|f| f.captured.clone())
        .or_else(|| rec.google_photos.as_ref().and_then(|g| g.created.clone()))
        .or_else(|| rec.insta360.as_ref().and_then(|i| i.captured.clone()).filter(|c| unix_of(c).is_some()))
        .or_else(|| path.and_then(crate::media_date::file_capture_date).and_then(|(t, _)| crate::provenance::rfc3339(t)))
}

/// The record `it` carries, read: `Err` for one a newer build wrote (leave it alone), an issue
/// for one that did not read (it would be replaced).
pub(crate) fn record_of(it: &filmcraft_project::ProjectItem) -> std::result::Result<(Provenance, Vec<String>), String> {
    match pv::of_item(it) {
        Ok(Some(p)) => Ok((p.record, p.issues)),
        Ok(None) => Ok((Provenance::default(), Vec::new())),
        Err(e @ pv::ProvenanceError::Newer(_)) => Err(e.to_string()),
        Err(e) => Ok((Provenance::default(), vec![format!("the stored record does not read and is treated as none ({e})")])),
    }
}

/// `items`: a list of item ids (at most [`MAX_ITEMS`]), or every media item.
pub(crate) fn items_p(s: &Session, cmd: &str, p: &Value) -> Result<Vec<ItemId>> {
    match p.get("items") {
        None | Some(Value::Null) => {
            Ok(s.project.items.iter().filter(|(_, i)| matches!(i.kind, ItemKind::Media(_))).map(|(id, _)| *id).take(MAX_ITEMS).collect())
        }
        Some(v) => {
            let a = v.as_array().ok_or_else(|| bad(cmd, "`items` must be a list of item ids"))?;
            if a.len() > MAX_ITEMS {
                return Err(bad(cmd, format!("at most {MAX_ITEMS} items at once")));
            }
            let mut out = Vec::with_capacity(a.len());
            for x in a {
                let id = x.as_u64().map(ItemId).ok_or_else(|| bad(cmd, "`items` must be a list of item ids"))?;
                if s.project.item(id).is_none() {
                    return Err(bad(cmd, format!("no item {}", id.0)));
                }
                if !out.contains(&id) {
                    out.push(id);
                }
            }
            Ok(out)
        }
    }
}

/// A boolean parameter: absent is `default`, anything but a boolean is refused.
pub(crate) fn flag(cmd: &str, p: &Value, key: &str, default: bool) -> Result<bool> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_bool().ok_or_else(|| bad(cmd, format!("`{key}` must be true or false"))),
    }
}

// ---- provenance.scan ----------------------------------------------------------------------

/// One thing a scan found about an item.
struct Finding {
    source: &'static str,
    confidence: Confidence,
    detail: Value,
    record: Provenance,
}

impl Finding {
    fn json(&self) -> Value {
        json!({"source": self.source, "confidence": self.confidence.as_str(), "detail": self.detail, "written": self.confidence.written()})
    }
}

/// The FrameAtlas lookups of one scan: how many were made and how they went.
struct Lookups<'a> {
    catalog: Option<&'a dyn AssetCatalog>,
    made: usize,
    failures: usize,
    stopped: Option<String>,
}

impl Lookups<'_> {
    fn ask(&mut self, q: &AssetQuery) -> std::result::Result<Vec<AssetMatch>, String> {
        let Some(c) = self.catalog else { return Ok(Vec::new()) };
        if let Some(why) = &self.stopped {
            return Err(why.clone());
        }
        if self.made >= MAX_LOOKUPS {
            self.stopped = Some(format!("stopped asking FrameAtlas after {MAX_LOOKUPS} lookups"));
            return Err(self.stopped.clone().unwrap_or_default());
        }
        self.made += 1;
        match c.lookup(q) {
            Ok(v) => {
                self.failures = 0;
                Ok(v.into_iter().take(MAX_MATCHES).filter_map(AssetMatch::checked).collect())
            }
            Err(e) => {
                let e: String = e.chars().take(300).collect();
                self.failures += 1;
                if self.failures >= MAX_LOOKUP_FAILURES {
                    self.stopped = Some(format!("stopped asking FrameAtlas after {MAX_LOOKUP_FAILURES} failed lookups in a row ({e})"));
                }
                Err(e)
            }
        }
    }
}

/// What a catalogue match has in common with the file: (name, capture time, length, size).
type Agreement = (bool, bool, bool, bool);

/// The [`Agreement`] of match `m` with the file `q` describes.
fn agreement(m: &AssetMatch, q: &AssetQuery) -> Agreement {
    let name = matches!((&m.file_name, &q.file_name), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b));
    let when = matches!((&m.captured, &q.captured), (Some(a), Some(b)) if same_moment(a, b));
    let length = matches!((m.duration_seconds, q.duration_seconds), (Some(a), Some(b)) if (a - b).abs() <= SAME_LENGTH_SECONDS);
    let size = matches!((m.bytes, q.bytes), (Some(a), Some(b)) if a == b);
    (name, when, length, size)
}

/// The FrameAtlas finding for an item, from the catalogue's answer to `q`.
fn frame_atlas_finding(found: Vec<AssetMatch>, q: &AssetQuery) -> Option<Finding> {
    let scored: Vec<(AssetMatch, Agreement)> = found
        .into_iter()
        .map(|m| {
            let a = agreement(&m, q);
            (m, a)
        })
        .collect();
    let strong: Vec<&(AssetMatch, Agreement)> = scored.iter().filter(|(_, (n, w, l, _))| *n && (*w || *l)).collect();
    let (m, a, confidence) = match strong.as_slice() {
        [one] => {
            let c = if one.1.3 { Confidence::Certain } else { Confidence::Likely };
            (one.0.clone(), one.1, c)
        }
        [first, ..] => (first.0.clone(), first.1, Confidence::Possible),
        [] => {
            let (m, a) = scored.iter().find(|(_, (n, ..))| *n)?;
            (m.clone(), *a, Confidence::Possible)
        }
    };
    let fa = FrameAtlas {
        asset_id: Some(m.asset_id.clone()),
        provider: m.provider.clone(),
        source_id: m.source_id.clone(),
        library_media_id: m.library_media_id.clone(),
    };
    let record = Provenance { frame_atlas: Some(fa), ..Default::default() };
    let detail = json!({
        "assetId": m.asset_id, "provider": m.provider, "matches": {"name": a.0, "captured": a.1, "duration": a.2, "bytes": a.3},
        "candidates": scored.len(),
    });
    Some(Finding { source: "frameAtlas", confidence, detail, record })
}

/// Everything a scan finds about media item `id`.
fn findings(s: &Session, id: ItemId, m: &MediaClip, rec: &Provenance, lookups: &mut Lookups, issues: &mut Vec<String>) -> Vec<Finding> {
    let mut out = Vec::new();
    let path = file_path(m);
    let it = s.project.item(id);
    let name = path.map(|p| components(p).last().cloned().unwrap_or_default()).or_else(|| it.map(|i| i.name.clone())).unwrap_or_default();
    // the file as it was imported
    if let Some(identity) = m.identity
        && rec.file.as_ref().and_then(pv::FileInfo::identity).is_none()
    {
        let record = Provenance { file: Some(pv::FileInfo::of(&name, Some(identity))), ..Default::default() };
        out.push(Finding {
            source: "file",
            confidence: Confidence::Certain,
            detail: json!({"bytes": identity.size, "fingerprint": pv::fingerprint_hex(&identity)}),
            record,
        });
    }
    let video = m.info.video.is_some() && !matches!(m.info.kind, filmcraft_media::MediaKind::Still);
    // Google Photos: the cache folder, then the sidecar
    if let Some(p) = path {
        if let Some(gid) = cache_path_id(p) {
            let mut record = Provenance::new(Origin::GooglePhotos);
            record.google_photos =
                Some(GooglePhotos { media_item_id: Some(gid.clone()), download: video.then(|| "pickerReencode".to_string()), ..Default::default() });
            out.push(Finding { source: "googlePhotosCache", confidence: Confidence::Certain, detail: json!({"mediaItemId": gid}), record });
        }
        if let Some(g) = crate::provenance::picker_sidecar(p) {
            let detail = json!({"mediaItemId": g.media_item_id, "created": g.created, "mimeType": g.mime_type});
            let mut record = Provenance::new(Origin::GooglePhotos);
            if let Some(c) = g.created.clone().filter(|c| unix_of(c).is_some()) {
                record.file = Some(pv::FileInfo { captured: Some(c), ..Default::default() });
            }
            record.google_photos = Some(g);
            out.push(Finding { source: "pickerSidecar", confidence: Confidence::Certain, detail, record });
        }
    }
    // what AutoCut made, as the project tells it
    let has_recipe = rec.recipe.is_some();
    if !has_recipe && let Some(n) = s.project.narrations.get(&id) {
        let recipe = crate::provenance::narration_recipe("tts.create", n);
        let detail = json!({"voice": n.voice, "language": n.language, "deterministic": recipe.deterministic});
        out.push(Finding { source: "narration", confidence: Confidence::Certain, detail, record: crate::provenance::generated(Some(recipe), None) });
    } else if !has_recipe && let Some(note) = it.and_then(|i| i.metadata.get("Log Note")) {
        let description = it.and_then(|i| i.metadata.get("Description")).map(String::as_str);
        if let Some(recipe) = neural_music_recipe(note, description) {
            let detail = json!({"command": recipe.command, "seed": recipe.seed, "model": recipe.model.as_ref().map(|m| m.id.clone()), "prompt": recipe.params.get("prompt").is_some()});
            out.push(Finding { source: "logNote", confidence: Confidence::Certain, detail, record: crate::provenance::generated(Some(recipe), None) });
        }
    }
    let made = out.iter().any(|f| matches!(f.source, "narration" | "logNote"));
    // a folder or name AutoCut uses for what it makes or records
    let origin_known = rec.origin.as_ref().is_some_and(|o| o.rank() > 0);
    if !made
        && !origin_known
        && let Some(origin) = path.and_then(generated_by_name)
    {
        let detail = json!({"origin": origin.as_str(), "recipe": "unknown"});
        out.push(Finding { source: "generatedFolder", confidence: Confidence::Likely, detail, record: Provenance::new(origin) });
    }
    // FrameAtlas: camera footage only (what AutoCut made is not in a catalogue of the user's media)
    let ours = made
        || out.iter().any(|f| f.source == "generatedFolder")
        || matches!(rec.origin, Some(Origin::Generated | Origin::Derived | Origin::Recorded))
        || rec.recipe.is_some();
    if !ours && rec.frame_atlas.is_none() && lookups.catalog.is_some() {
        let mut probe = rec.clone();
        for f in &out {
            probe.merge(f.record.clone());
        }
        let q = AssetQuery {
            asset_id: None,
            file_name: (!name.is_empty()).then(|| name.clone()),
            captured: captured_of(&probe, path),
            duration_seconds: duration_of(m),
            bytes: m.identity.map(|i| i.size),
        };
        match lookups.ask(&q) {
            Ok(found) => out.extend(frame_atlas_finding(found, &q)),
            Err(e) => issues.push(format!("FrameAtlas: {e}")),
        }
    }
    out
}

fn scan(s: &mut Session, p: &Value) -> Result<Value> {
    let ids = items_p(s, SCAN, p)?;
    let write = flag(SCAN, p, "write", false)?;
    let catalog = s.provenance.catalog.clone();
    let mut lookups = Lookups { catalog: catalog.as_deref(), made: 0, failures: 0, stopped: None };
    let mut rows = Vec::with_capacity(ids.len());
    let mut writes: Vec<(ItemId, Provenance)> = Vec::new();
    let (mut with_findings, mut changed_n) = (0usize, 0usize);
    for id in ids {
        let Some(it) = s.project.item(id) else { continue };
        let mut row = json!({"item": id.0, "name": it.name});
        let Some(m) = it.as_media() else {
            row["skipped"] = json!("not a media item");
            rows.push(row);
            continue;
        };
        row["path"] = json!(file_path(m));
        row["missing"] = json!(is_missing(s, m));
        let (rec, mut issues) = match record_of(it) {
            Ok(r) => r,
            Err(e) => {
                row["error"] = json!(format!("{e}: left alone"));
                rows.push(row);
                continue;
            }
        };
        let found = findings(s, id, m, &rec, &mut lookups, &mut issues);
        if !found.is_empty() {
            with_findings += 1;
        }
        // what the record would be with the findings that are written
        let mut add = Provenance::default();
        for f in found.iter().filter(|f| f.confidence.written()) {
            add.merge(f.record.clone());
        }
        let mut probe = it.clone();
        let changed = !add.is_empty()
            && pv::merge_into_item(&mut probe, add.clone()).is_ok()
            && probe.metadata.get(pv::METADATA_KEY) != it.metadata.get(pv::METADATA_KEY);
        if changed {
            changed_n += 1;
            writes.push((id, add));
        }
        row["origin"] = json!(rec.origin.as_ref().map(Origin::as_str));
        row["findings"] = json!(found.iter().map(Finding::json).collect::<Vec<_>>());
        row["changes"] = json!(changed);
        if !issues.is_empty() {
            row["issues"] = json!(issues);
        }
        rows.push(row);
    }
    let mut written = 0usize;
    if write && !writes.is_empty() {
        written = s.edit("Scan Provenance", |proj, _| {
            let mut n = 0usize;
            for (id, add) in writes {
                if crate::provenance::record_in(proj, id, add) {
                    n += 1;
                }
            }
            if n == 0 { Err(EngineError::Other("nothing to write".into())) } else { Ok(n) }
        })?;
    }
    let frame_atlas = match (&catalog, &lookups.stopped) {
        (None, _) => json!(NOT_CONNECTED),
        (Some(_), Some(why)) => json!(why),
        (Some(_), None) => json!(format!("connected: {} lookup(s)", lookups.made)),
    };
    Ok(json!({
        "items": rows,
        "summary": {"scanned": rows.len(), "withFindings": with_findings, "changes": changed_n, "written": written},
        "write": write,
        "frameAtlas": frame_atlas,
    }))
}

// ---- provenance.atRisk --------------------------------------------------------------------

/// How a used media item stands: what could bring it back.
pub struct Risk {
    pub item: ItemId,
    pub missing: bool,
    /// A recipe whose replay gives the same bytes.
    pub replayable: bool,
    /// A non-deterministic recipe (a close copy, not the same file).
    pub lossy_recipe: bool,
    /// Pointers to the original elsewhere: `googlePhotos`, `frameAtlas`, `insta360`.
    pub pointers: Vec<&'static str>,
    pub backed_up: bool,
    pub origin: Option<String>,
    pub issues: Vec<String>,
}

impl Risk {
    /// Nothing could bring it back: a cleanup would lose it for good.
    pub fn at_risk(&self) -> bool {
        !self.replayable && self.pointers.is_empty() && !self.backed_up
    }

    fn reasons(&self) -> Vec<&'static str> {
        let mut r = vec!["no replayable recipe", "no source pointer", "no backup"];
        if self.lossy_recipe {
            r[0] = "only a recipe that makes a close copy, not the same file";
        }
        if self.missing {
            r.insert(0, "the file is missing");
        }
        r
    }
}

/// How media item `id` stands (None: not file media).
pub fn risk_of(s: &Session, id: ItemId) -> Option<Risk> {
    let it = s.project.item(id)?;
    let m = it.as_media()?;
    file_path(m)?;
    let (rec, issues) = match record_of(it) {
        Ok(r) => r,
        Err(e) => (Provenance::default(), vec![format!("{e}: read as none")]),
    };
    let recipe = rec.recipe.as_ref().filter(|r| !r.command.trim().is_empty());
    let mut pointers = Vec::new();
    if rec.google_photos.as_ref().is_some_and(|g| g.media_item_id.as_deref().and_then(clean_id).is_some()) {
        pointers.push("googlePhotos");
    }
    if rec.frame_atlas.as_ref().is_some_and(|f| f.asset_id.as_deref().is_some_and(|a| !a.trim().is_empty())) {
        pointers.push("frameAtlas");
    }
    if rec.insta360.as_ref().is_some_and(|i| i.recording.as_deref().is_some_and(|r| !r.trim().is_empty())) {
        pointers.push("insta360");
    }
    Some(Risk {
        item: id,
        missing: is_missing(s, m),
        replayable: recipe.is_some_and(|r| r.deterministic),
        lossy_recipe: recipe.is_some_and(|r| !r.deterministic),
        pointers,
        backed_up: rec.backup.iter().any(|b| b.media_item_id.as_deref().is_some_and(|i| !i.trim().is_empty())),
        origin: rec.origin.as_ref().map(|o| o.as_str().to_string()),
        issues,
    })
}

/// The media items sequence `root` uses, in the order its tracks reach them: every clip of
/// every track, nested sequences and subclips followed (cycles and depth bounded). The flag says
/// whether the walk stopped at its bound.
pub fn used_media(s: &Session, root: ItemId) -> (Vec<ItemId>, bool) {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut stack = vec![(root, 0usize)];
    let mut truncated = false;
    while let Some((id, depth)) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if seen.len() > MAX_WALK || depth > MAX_NEST_DEPTH {
            truncated = true;
            break;
        }
        let Some(item) = s.project.item(id) else { continue };
        match &item.kind {
            ItemKind::Media(_) => out.push(id),
            ItemKind::Subclip { parent, .. } => stack.push((*parent, depth + 1)),
            ItemKind::Sequence(q) => {
                // reversed, so the first track's first clip is taken first
                let clips: Vec<ItemId> = q.video_tracks.iter().chain(&q.audio_tracks).flat_map(|t| &t.items).map(|c| c.item).collect();
                for c in clips.into_iter().rev() {
                    if stack.len() >= MAX_WALK {
                        truncated = true;
                        break;
                    }
                    if !seen.contains(&c) {
                        stack.push((c, depth + 1));
                    }
                }
            }
            _ => {}
        }
    }
    (out, truncated)
}

/// `provenance.atRisk` for sequence `seq`.
pub fn at_risk(s: &Session, seq: ItemId) -> Result<Value> {
    let it = s.project.item(seq).ok_or_else(|| bad(AT_RISK, format!("no item {}", seq.0)))?;
    if it.as_sequence().is_none() {
        return Err(bad(AT_RISK, format!("item {} is not a sequence", seq.0)));
    }
    let (used, truncated) = used_media(s, seq);
    let (mut risky, mut restorable, mut issues) = (Vec::new(), Vec::new(), Vec::new());
    let mut files = 0usize;
    for id in used {
        let Some(r) = risk_of(s, id) else { continue };
        files += 1;
        let name = s.project.item(id).map(|i| i.name.clone()).unwrap_or_default();
        let path = s.project.item(id).and_then(|i| i.as_media()).and_then(file_path).map(str::to_string);
        for i in &r.issues {
            issues.push(json!({"item": id.0, "issue": i}));
        }
        if r.at_risk() {
            risky.push(json!({"item": id.0, "name": name, "path": path, "origin": r.origin, "missing": r.missing, "reasons": r.reasons()}));
        } else if r.missing {
            let mut via: Vec<&str> = Vec::new();
            if r.replayable {
                via.push("recipe");
            }
            via.extend(r.pointers.iter().copied());
            if r.backed_up {
                via.push("backup");
            }
            restorable.push(json!({"item": id.0, "name": name, "path": path, "origin": r.origin, "via": via}));
        }
    }
    let lost = risky.iter().filter(|r| r["missing"] == true).count();
    Ok(json!({
        "sequence": seq.0,
        "media": files,
        "atRisk": risky,
        "lost": lost,
        "restorable": restorable,
        "issues": issues,
        "truncated": truncated,
    }))
}

fn at_risk_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let seq = match p.get("sequence") {
        None | Some(Value::Null) => s.state.active_sequence.ok_or(EngineError::NoSequence)?,
        Some(v) => v.as_u64().map(ItemId).ok_or_else(|| bad(AT_RISK, "`sequence` must be a sequence's item id"))?,
    };
    at_risk(s, seq)
}

/// The `provenance` check of `delivery.preflight` (Reflex: a warning, never a block): the items
/// sequence `seq` uses that a cleanup would lose for good, named. `(state, detail)`.
pub fn preflight_check(s: &Session, seq: ItemId) -> (&'static str, Value) {
    match at_risk(s, seq) {
        Ok(v) => {
            let items: Vec<Value> = v["atRisk"].as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                return ("pass", json!({"findings": [], "restorable": v["restorable"], "media": v["media"]}));
            }
            let names: Vec<String> = items.iter().take(8).filter_map(|i| i["name"].as_str().map(|n| format!("\u{201c}{n}\u{201d}"))).collect();
            let more = items.len().saturating_sub(names.len());
            let lost = v["lost"].as_u64().unwrap_or(0);
            let mut message = format!(
                "{} item(s) used here have no replayable recipe, no source pointer and no backup: {}{}",
                items.len(),
                names.join(", "),
                if more > 0 { format!(" and {more} more") } else { String::new() }
            );
            if lost > 0 {
                message.push_str(&format!("; {lost} of them are missing already"));
            }
            let finding =
                json!({"code": "atRisk", "severity": "warn", "tier": "reflex", "count": items.len(), "lost": lost, "items": items, "message": message});
            ("warning", json!({"findings": [finding], "restorable": v["restorable"], "media": v["media"], "truncated": v["truncated"]}))
        }
        Err(e) => ("warning", json!({"findings": [], "error": e.to_string()})),
    }
}

#[cfg(test)]
#[path = "provenance_scan_tests.rs"]
mod tests;
