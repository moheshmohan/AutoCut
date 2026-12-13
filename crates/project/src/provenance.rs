//! Where a project item came from and, when AutoCut made it, exactly how: one versioned JSON
//! record per item, kept in the item's metadata under [`METADATA_KEY`].
//!
//! Item metadata is already a string map, so the record needs no schema step: older builds keep it
//! as they read it, and it travels with the item through project import, copy and paste and the
//! Project Manager. The cost is a string-typed value; [`parse`] and [`Provenance::to_metadata`]
//! make up for it.
//!
//! ```json
//! {"format": "autocut.provenance", "version": 1, "origin": "generated",
//!  "file": {"name": "Whoosh 1.wav", "bytes": 192044, "fingerprint": "9f3c…", "sha256": "…"},
//!  "local": {"importedFrom": "<path at import>", "importedAt": "2026-12-06T10:00:00Z"},
//!  "recipe": {"command": "audio.generate", "params": {"kind": "whoosh", "seed": 3},
//!             "seed": 3, "app": {"version": "0.16.0"}, "deterministic": true}}
//! ```
//!
//! - `origin`: `googlePhotos`, `insta360`, `frameAtlas`, `local`, `generated`, `derived` or
//!   `recorded` (another value, from a newer build, is kept as it is).
//! - `file`: what the file looked like (its [`MediaIdentity`], and a SHA-256 when the bytes were
//!   in memory anyway), and when it was captured.
//! - `googlePhotos`, `frameAtlas`, `insta360`, `local`: pointers to the original.
//! - `recipe`: how AutoCut made it (the command and its checked parameters, the seed made
//!   concrete, the model or tool and its pin, the app). `deterministic` is true only where a
//!   replay gives the same bytes.
//! - `copies`: derived copies shown in the item's place (an upscale, smooth slow motion, a
//!   removed object, the room's echo taken out, separated voices), each with its own recipe whose
//!   `inputs` name the item by fingerprint.
//! - `backup`: where the item was backed up.
//! - `restored`: how its file was last brought back after it went missing (`provenance.restore`):
//!   the method and whether the result is bit-exact.
//!
//! **Hostile input.** The value comes from project files, sidecars and other apps. [`parse`]
//! refuses a value over [`MAX_BYTES`] and anything that is not a JSON object, keeps what it can of
//! a damaged one (a block that does not read is dropped and reported), and caps every string,
//! list and nested value. Unknown top-level fields are kept; unknown fields inside a block are
//! ignored. Nothing here panics.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{MediaIdentity, ProjectItem};

/// The item metadata key the record is stored under.
pub const METADATA_KEY: &str = "autocut.provenance";
/// The record's `format`.
pub const FORMAT: &str = "autocut.provenance";
/// The record version this build writes (and the newest it reads).
pub const VERSION: u32 = 1;
/// The largest stored record, in bytes; a larger value is refused, never read.
pub const MAX_BYTES: usize = 64 * 1024;
/// The longest string field (names, ids, paths), in characters.
pub const MAX_TEXT_CHARS: usize = 4096;
/// The longest string inside free-form values (a recipe's parameters: a prompt, a script).
pub const MAX_PARAM_TEXT_CHARS: usize = 16 * 1024;
/// The most entries of a list (inputs, copies, backups, tool steps, arguments).
pub const MAX_LIST: usize = 64;
/// How deep free-form values (a recipe's parameters, unknown fields) nest; deeper is dropped.
pub const MAX_JSON_DEPTH: usize = 16;
/// The most entries of an array or object inside a free-form value.
pub const MAX_JSON_ENTRIES: usize = 256;

/// Why a stored record was not read or not written.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ProvenanceError {
    #[error("the provenance record is {0} bytes; records over 64 KiB are not read or written")]
    TooLarge(usize),
    #[error("the provenance record does not read: {0}")]
    Invalid(String),
    #[error("the provenance record was written by a newer build (version {0}; this build reads version {VERSION})")]
    Newer(u64),
}

/// Where an item came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum Origin {
    /// Picked from the user's Google Photos.
    GooglePhotos,
    /// An Insta360 recording (Studio's download folder, the cloud or the camera's card).
    Insta360,
    /// Handed over by FrameAtlas (`catalog.importEditPlan`).
    FrameAtlas,
    /// A file imported from disk.
    Local,
    /// Made by AutoCut (generated audio, music, narration, pictures, renders).
    Generated,
    /// Made by AutoCut from other media.
    Derived,
    /// Recorded in the app (voice-over takes): no recipe makes it again.
    Recorded,
    /// A value this build does not know (kept as it is, at most [`MAX_TEXT_CHARS`]).
    Other(String),
}

impl Origin {
    /// How specific it is: a plain import (`local`) says least, a catalogue's handoff
    /// (`frameAtlas`) more, the original's own service or AutoCut's making most. A merge never
    /// replaces an origin with a less specific one.
    pub fn rank(&self) -> u8 {
        match self {
            Origin::Local => 0,
            Origin::FrameAtlas => 1,
            _ => 2,
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Origin::GooglePhotos => "googlePhotos",
            Origin::Insta360 => "insta360",
            Origin::FrameAtlas => "frameAtlas",
            Origin::Local => "local",
            Origin::Generated => "generated",
            Origin::Derived => "derived",
            Origin::Recorded => "recorded",
            Origin::Other(s) => s.as_str(),
        }
    }
}

impl From<String> for Origin {
    fn from(s: String) -> Self {
        match s.as_str() {
            "googlePhotos" => Origin::GooglePhotos,
            "insta360" => Origin::Insta360,
            "frameAtlas" => Origin::FrameAtlas,
            "local" => Origin::Local,
            "generated" => Origin::Generated,
            "derived" => Origin::Derived,
            "recorded" => Origin::Recorded,
            _ => Origin::Other(capped(&s, MAX_TEXT_CHARS)),
        }
    }
}

impl From<Origin> for String {
    fn from(o: Origin) -> Self {
        o.as_str().to_string()
    }
}

/// What the file looked like.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FileInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// [`MediaIdentity::fingerprint`] as 16 hex digits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// SHA-256 of the whole file, hex (generated and recorded media, when the bytes were in memory).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// When it was captured, RFC 3339.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captured: Option<String>,
}

impl FileInfo {
    /// A file `name` with `identity` (size and fingerprint).
    pub fn of(name: &str, identity: Option<MediaIdentity>) -> FileInfo {
        FileInfo {
            name: (!name.is_empty()).then(|| name.to_string()),
            bytes: identity.map(|i| i.size),
            fingerprint: identity.map(|i| fingerprint_hex(&i)),
            ..Default::default()
        }
    }

    /// The identity this block records, when it records one.
    pub fn identity(&self) -> Option<MediaIdentity> {
        let fingerprint = u64::from_str_radix(self.fingerprint.as_deref()?, 16).ok()?;
        Some(MediaIdentity { size: self.bytes?, fingerprint })
    }

    fn merge(&mut self, new: FileInfo) {
        take(&mut self.name, new.name);
        take(&mut self.bytes, new.bytes);
        take(&mut self.fingerprint, new.fingerprint);
        take(&mut self.sha256, new.sha256);
        take(&mut self.captured, new.captured);
    }

    fn sanitize(&mut self) {
        for s in [&mut self.name, &mut self.fingerprint, &mut self.sha256, &mut self.captured] {
            cap_opt(s);
        }
    }
}

/// The Google Photos media item a pick came from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GooglePhotos {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// How the bytes came: `pickerReencode` (the picker's download of a video is re-encoded) or
    /// `original`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download: Option<String>,
}

impl GooglePhotos {
    fn merge(&mut self, new: GooglePhotos) {
        take(&mut self.media_item_id, new.media_item_id);
        take(&mut self.filename, new.filename);
        take(&mut self.created, new.created);
        take(&mut self.mime_type, new.mime_type);
        take(&mut self.download, new.download);
    }

    fn sanitize(&mut self) {
        for s in [&mut self.media_item_id, &mut self.filename, &mut self.created, &mut self.mime_type, &mut self.download] {
            cap_opt(s);
        }
    }
}

/// The FrameAtlas catalogue asset an item was handed over from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FrameAtlas {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<String>,
    /// `google_photos`, `insta360`, `local`…
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library_media_id: Option<String>,
}

impl FrameAtlas {
    fn merge(&mut self, new: FrameAtlas) {
        take(&mut self.asset_id, new.asset_id);
        take(&mut self.provider, new.provider);
        take(&mut self.source_id, new.source_id);
        take(&mut self.library_media_id, new.library_media_id);
    }

    fn sanitize(&mut self) {
        for s in [&mut self.asset_id, &mut self.provider, &mut self.source_id, &mut self.library_media_id] {
            cap_opt(s);
        }
    }
}

/// The Insta360 recording an item is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Insta360 {
    /// The recording's stem (`VID_<date>_<time>_00_<n>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording: Option<String>,
    /// When it started, camera time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captured: Option<String>,
    /// The second lens's file of a two-file camera.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lens: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<String>,
    /// Fetched from the user's Insta360 cloud by Insta360 Studio (`insta360.download`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_cloud: Option<bool>,
}

impl Insta360 {
    fn merge(&mut self, new: Insta360) {
        take(&mut self.recording, new.recording);
        take(&mut self.captured, new.captured);
        take(&mut self.lens, new.lens);
        take(&mut self.camera, new.camera);
        take(&mut self.from_cloud, new.from_cloud);
    }

    fn sanitize(&mut self) {
        for s in [&mut self.recording, &mut self.captured, &mut self.lens, &mut self.camera] {
            cap_opt(s);
        }
    }
}

/// The file an item was imported from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Local {
    /// The path at import (the user's own path, in their own project file).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<String>,
    /// When, RFC 3339.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported_at: Option<String>,
}

impl Local {
    fn merge(&mut self, new: Local) {
        take(&mut self.imported_from, new.imported_from);
        take(&mut self.imported_at, new.imported_at);
    }

    fn sanitize(&mut self) {
        cap_opt(&mut self.imported_from);
        cap_opt(&mut self.imported_at);
    }
}

/// A model and the pin of its weights (a SHA-256, or a pin over a catalogue's files).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ModelRef {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weights: Option<String>,
}

/// A generation tool (`generate.providers`), its version when known.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProviderRef {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// One program run of a generation: the tool and its arguments as they were given.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ToolStep {
    pub provider: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

/// The build that made it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppRef {
    pub version: String,
    /// The build's source hash (the render engine's identity), when the build has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

/// An item a generation or a derived copy was made from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Input {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// What it was used as (`source`, `voice reference`…).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

impl Input {
    fn sanitize(&mut self) {
        cap_opt(&mut self.fingerprint);
        cap_opt(&mut self.role);
    }
}

/// How AutoCut made something.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Recipe {
    /// The command that made it.
    pub command: String,
    /// The command's checked parameters, the seed made concrete (what a replay runs).
    #[serde(skip_serializing_if = "Value::is_null")]
    pub params: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Which of the command's results this is (a stem, a voice), when it made several.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<ToolStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<AppRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<Input>,
    /// A replay gives the same bytes (same request, seed and build).
    pub deterministic: bool,
}

impl Recipe {
    fn sanitize(&mut self) {
        cap(&mut self.command);
        self.params = capped_json(&self.params, 0);
        cap_opt(&mut self.output);
        if let Some(m) = &mut self.model {
            cap(&mut m.id);
            cap_opt(&mut m.weights);
        }
        if let Some(p) = &mut self.provider {
            cap(&mut p.id);
            cap_opt(&mut p.name);
            cap_opt(&mut p.version);
        }
        self.steps.truncate(MAX_LIST);
        for st in &mut self.steps {
            cap(&mut st.provider);
            st.args.truncate(MAX_JSON_ENTRIES);
            st.args.iter_mut().for_each(cap);
        }
        if let Some(a) = &mut self.app {
            cap(&mut a.version);
            cap_opt(&mut a.build);
            cap_opt(&mut a.commit);
        }
        self.inputs.truncate(MAX_LIST);
        self.inputs.iter_mut().for_each(Input::sanitize);
    }
}

/// A copy made from the item and shown in its place (Upscale and Restore, Smooth Slow Motion,
/// Remove Object, Remove Room Echo) or written beside it (Separate Voices).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DerivedCopy {
    /// What it is: `upscaled`, `interpolated`, `cleaned`, `dereverbed`, `voice1`, `voice2`… One
    /// copy of a kind per item: a new one takes the old one's place in the record.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<FileInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipe: Option<Recipe>,
}

impl DerivedCopy {
    fn sanitize(&mut self) {
        cap(&mut self.kind);
        cap_opt(&mut self.path);
        if let Some(f) = &mut self.file {
            f.sanitize();
        }
        if let Some(r) = &mut self.recipe {
            r.sanitize();
        }
    }
}

/// Where an item was backed up.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BackupEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_id: Option<String>,
    /// `asIs`, `videoCard` or `png`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packaged: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploaded_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploaded_fingerprint: Option<String>,
}

impl BackupEntry {
    fn sanitize(&mut self) {
        for s in [&mut self.service, &mut self.media_item_id, &mut self.album_id, &mut self.packaged, &mut self.uploaded_at, &mut self.uploaded_fingerprint] {
            cap_opt(s);
        }
    }
}

/// How a missing item's file was brought back (`provenance.restore`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Restored {
    /// `googlePhotosCache`, `frameAtlas`, `search`, `replay`, `backup`, `lossyReplay` or `picker`.
    pub method: String,
    /// The file is the original's bytes (its identity matched the one recorded).
    pub exact: bool,
    /// When, RFC 3339.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// The file it was relinked to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl Restored {
    fn sanitize(&mut self) {
        cap(&mut self.method);
        cap_opt(&mut self.at);
        cap_opt(&mut self.path);
    }
}

/// One item's record.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Provenance {
    pub origin: Option<Origin>,
    pub file: Option<FileInfo>,
    pub google_photos: Option<GooglePhotos>,
    pub frame_atlas: Option<FrameAtlas>,
    pub insta360: Option<Insta360>,
    pub local: Option<Local>,
    pub recipe: Option<Recipe>,
    pub copies: Vec<DerivedCopy>,
    pub backup: Vec<BackupEntry>,
    /// How its file was last brought back.
    pub restored: Option<Restored>,
    /// Top-level fields this build does not know (a newer build's), kept as they were.
    pub extra: BTreeMap<String, Value>,
}

/// A record as read: what could be read, and what was dropped and why.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parsed {
    pub record: Provenance,
    pub issues: Vec<String>,
}

/// The top-level keys of the record this build reads into typed fields.
const KNOWN: [&str; 12] = ["format", "version", "origin", "file", "googlePhotos", "frameAtlas", "insta360", "local", "recipe", "copies", "backup", "restored"];

/// Read a stored record. Refuses a value over [`MAX_BYTES`], one that is not a JSON object, one
/// of another `format`, and one a newer build wrote ([`ProvenanceError::Newer`]: leave it alone).
/// A block that does not read is dropped and reported in [`Parsed::issues`]; everything kept is
/// capped as [`Provenance::sanitize`] says.
pub fn parse(text: &str) -> Result<Parsed, ProvenanceError> {
    if text.len() > MAX_BYTES {
        return Err(ProvenanceError::TooLarge(text.len()));
    }
    // serde_json stops at 128 levels of nesting, so a hostile value cannot exhaust the stack
    let v: Value = serde_json::from_str(text).map_err(|e| ProvenanceError::Invalid(e.to_string()))?;
    let Value::Object(map) = v else { return Err(ProvenanceError::Invalid("not a JSON object".into())) };
    match map.get("format") {
        None => {}
        Some(Value::String(f)) if f == FORMAT => {}
        Some(other) => return Err(ProvenanceError::Invalid(format!("format {}", capped(&other.to_string(), 80)))),
    }
    match map.get("version") {
        None => {}
        Some(v) => match v.as_u64() {
            Some(n) if n > u64::from(VERSION) => return Err(ProvenanceError::Newer(n)),
            Some(_) => {}
            None => return Err(ProvenanceError::Invalid(format!("version {}", capped(&v.to_string(), 80)))),
        },
    }
    let mut issues = Vec::new();
    let mut r = Provenance::default();
    for (key, value) in map {
        match key.as_str() {
            "format" | "version" => {}
            "origin" => r.origin = block(&key, value, &mut issues),
            "file" => r.file = block(&key, value, &mut issues),
            "googlePhotos" => r.google_photos = block(&key, value, &mut issues),
            "frameAtlas" => r.frame_atlas = block(&key, value, &mut issues),
            "insta360" => r.insta360 = block(&key, value, &mut issues),
            "local" => r.local = block(&key, value, &mut issues),
            "recipe" => r.recipe = block(&key, value, &mut issues),
            "copies" => r.copies = list(&key, value, &mut issues),
            "backup" => r.backup = list(&key, value, &mut issues),
            "restored" => r.restored = block(&key, value, &mut issues),
            _ => {
                if r.extra.len() < MAX_JSON_ENTRIES {
                    r.extra.insert(capped(&key, MAX_TEXT_CHARS), value);
                } else {
                    issues.push(format!("`{}` dropped: too many fields", capped(&key, 80)));
                }
            }
        }
    }
    r.sanitize();
    Ok(Parsed { record: r, issues })
}

/// One block, or `None` (and an issue) when it does not read.
fn block<T: serde::de::DeserializeOwned>(key: &str, v: Value, issues: &mut Vec<String>) -> Option<T> {
    if v.is_null() {
        return None;
    }
    match serde_json::from_value(v) {
        Ok(t) => Some(t),
        Err(e) => {
            issues.push(format!("`{key}` dropped: {}", capped(&e.to_string(), 200)));
            None
        }
    }
}

/// A list of blocks: the entries that read (at most [`MAX_LIST`]); an issue for the others.
fn list<T: serde::de::DeserializeOwned>(key: &str, v: Value, issues: &mut Vec<String>) -> Vec<T> {
    let Value::Array(a) = v else {
        if !v.is_null() {
            issues.push(format!("`{key}` dropped: not a list"));
        }
        return Vec::new();
    };
    if a.len() > MAX_LIST {
        issues.push(format!("`{key}`: only the first {MAX_LIST} of {} kept", a.len()));
    }
    let mut out = Vec::new();
    for (i, x) in a.into_iter().take(MAX_LIST).enumerate() {
        match serde_json::from_value(x) {
            Ok(t) => out.push(t),
            Err(e) => issues.push(format!("`{key}[{i}]` dropped: {}", capped(&e.to_string(), 200))),
        }
    }
    out
}

impl Provenance {
    /// A record of `origin` alone.
    pub fn new(origin: Origin) -> Provenance {
        Provenance { origin: Some(origin), ..Default::default() }
    }

    /// Whether it says nothing.
    pub fn is_empty(&self) -> bool {
        *self == Provenance::default()
    }

    /// Cap every string, list and free-form value (see the module docs).
    pub fn sanitize(&mut self) {
        if let Some(Origin::Other(s)) = &mut self.origin {
            cap(s);
        }
        if let Some(b) = &mut self.file {
            b.sanitize();
        }
        if let Some(b) = &mut self.google_photos {
            b.sanitize();
        }
        if let Some(b) = &mut self.frame_atlas {
            b.sanitize();
        }
        if let Some(b) = &mut self.insta360 {
            b.sanitize();
        }
        if let Some(b) = &mut self.local {
            b.sanitize();
        }
        if let Some(b) = &mut self.recipe {
            b.sanitize();
        }
        if self.copies.len() > MAX_LIST {
            // the newest copies are the ones kept
            let extra = self.copies.len() - MAX_LIST;
            self.copies.drain(..extra);
        }
        self.copies.iter_mut().for_each(DerivedCopy::sanitize);
        self.backup.truncate(MAX_LIST);
        self.backup.iter_mut().for_each(BackupEntry::sanitize);
        if let Some(b) = &mut self.restored {
            b.sanitize();
        }
        let extra = std::mem::take(&mut self.extra);
        self.extra = extra
            .into_iter()
            .filter(|(k, _)| !KNOWN.contains(&k.as_str()))
            .take(MAX_JSON_ENTRIES)
            .map(|(k, v)| (capped(&k, MAX_TEXT_CHARS), capped_json(&v, 1)))
            .collect();
    }

    /// Merge a newer record into this one: what `new` says replaces what this one said, field by
    /// field; what it does not say stays. An origin replaces one at most as specific ([`Origin::rank`]:
    /// a file picked from Google Photos and imported again, or handed over by FrameAtlas, is still
    /// a Google Photos pick); a recipe is replaced whole; a copy replaces the copy of its kind; a
    /// backup is added once; a `restored` replaces the one before.
    pub fn merge(&mut self, new: Provenance) {
        if let Some(o) = new.origin
            && self.origin.as_ref().is_none_or(|old| o.rank() >= old.rank())
        {
            self.origin = Some(o);
        }
        merge_block(&mut self.file, new.file, FileInfo::merge);
        merge_block(&mut self.google_photos, new.google_photos, GooglePhotos::merge);
        merge_block(&mut self.frame_atlas, new.frame_atlas, FrameAtlas::merge);
        merge_block(&mut self.insta360, new.insta360, Insta360::merge);
        merge_block(&mut self.local, new.local, Local::merge);
        if new.recipe.is_some() {
            self.recipe = new.recipe;
        }
        for c in new.copies {
            match self.copies.iter_mut().find(|o| o.kind == c.kind) {
                Some(old) => *old = c,
                None => self.copies.push(c),
            }
        }
        for b in new.backup {
            let known = b.media_item_id.is_some() && self.backup.iter().any(|o| o.service == b.service && o.media_item_id == b.media_item_id);
            if !known {
                self.backup.push(b);
            }
        }
        if new.restored.is_some() {
            self.restored = new.restored;
        }
        self.extra.extend(new.extra);
    }

    /// The record as JSON (what is stored, and what `provenance.show` answers).
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        for (k, v) in &self.extra {
            if !KNOWN.contains(&k.as_str()) {
                m.insert(k.clone(), v.clone());
            }
        }
        m.insert("format".into(), Value::from(FORMAT));
        m.insert("version".into(), Value::from(VERSION));
        if let Some(o) = &self.origin {
            m.insert("origin".into(), Value::from(o.as_str()));
        }
        put(&mut m, "file", self.file.as_ref());
        put(&mut m, "googlePhotos", self.google_photos.as_ref());
        put(&mut m, "frameAtlas", self.frame_atlas.as_ref());
        put(&mut m, "insta360", self.insta360.as_ref());
        put(&mut m, "local", self.local.as_ref());
        put(&mut m, "recipe", self.recipe.as_ref());
        if !self.copies.is_empty() {
            put(&mut m, "copies", Some(&self.copies));
        }
        if !self.backup.is_empty() {
            put(&mut m, "backup", Some(&self.backup));
        }
        put(&mut m, "restored", self.restored.as_ref());
        Value::Object(m)
    }

    /// The stored text: capped, and at most [`MAX_BYTES`] (unknown fields are let go first when
    /// it would be larger; [`ProvenanceError::TooLarge`] when it still is).
    pub fn to_metadata(&self) -> Result<String, ProvenanceError> {
        let mut r = self.clone();
        r.sanitize();
        let text = serde_json::to_string(&r.to_json()).map_err(|e| ProvenanceError::Invalid(e.to_string()))?;
        if text.len() <= MAX_BYTES {
            return Ok(text);
        }
        r.extra.clear();
        let text = serde_json::to_string(&r.to_json()).map_err(|e| ProvenanceError::Invalid(e.to_string()))?;
        if text.len() <= MAX_BYTES { Ok(text) } else { Err(ProvenanceError::TooLarge(text.len())) }
    }
}

/// The record `it` carries: `Ok(None)` when it has none.
pub fn of_item(it: &ProjectItem) -> Result<Option<Parsed>, ProvenanceError> {
    it.metadata.get(METADATA_KEY).map(|t| parse(t.as_str())).transpose()
}

/// Merge `new` into the record `it` carries and store it. Returns what the old record lost when
/// it was read (a record that did not read at all is replaced, and says so). A newer build's
/// record is left alone ([`ProvenanceError::Newer`]), and so is the item when the merged record
/// would be too large.
pub fn merge_into_item(it: &mut ProjectItem, new: Provenance) -> Result<Vec<String>, ProvenanceError> {
    let (mut record, issues) = match of_item(it) {
        Ok(Some(p)) => (p.record, p.issues),
        Ok(None) => (Provenance::default(), Vec::new()),
        Err(e @ ProvenanceError::Newer(_)) => return Err(e),
        Err(e) => (Provenance::default(), vec![format!("an unreadable record was replaced ({e})")]),
    };
    record.merge(new);
    let text = record.to_metadata()?;
    it.metadata.insert(METADATA_KEY.to_string(), text);
    Ok(issues)
}

/// A [`MediaIdentity`]'s fingerprint as the record writes it.
pub fn fingerprint_hex(id: &MediaIdentity) -> String {
    format!("{:016x}", id.fingerprint)
}

fn put<T: Serialize>(m: &mut Map<String, Value>, key: &str, v: Option<&T>) {
    if let Some(v) = v.and_then(|v| serde_json::to_value(v).ok()) {
        m.insert(key.to_string(), v);
    }
}

fn merge_block<T>(old: &mut Option<T>, new: Option<T>, merge: fn(&mut T, T)) {
    let Some(n) = new else { return };
    match old {
        Some(o) => merge(o, n),
        None => *old = Some(n),
    }
}

fn take<T>(old: &mut Option<T>, new: Option<T>) {
    if new.is_some() {
        *old = new;
    }
}

/// `s`, at most `max` characters.
fn capped(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn cap(s: &mut String) {
    if s.len() > MAX_TEXT_CHARS && s.chars().count() > MAX_TEXT_CHARS {
        *s = capped(s, MAX_TEXT_CHARS);
    }
}

fn cap_opt(s: &mut Option<String>) {
    if let Some(s) = s {
        cap(s);
    }
}

/// A free-form value with its strings, arrays and objects capped and anything nested deeper than
/// [`MAX_JSON_DEPTH`] dropped (null). The recursion is bounded by that depth.
fn capped_json(v: &Value, depth: usize) -> Value {
    match v {
        Value::String(s) => Value::String(if s.len() > MAX_PARAM_TEXT_CHARS { capped(s, MAX_PARAM_TEXT_CHARS) } else { s.clone() }),
        Value::Array(_) | Value::Object(_) if depth >= MAX_JSON_DEPTH => Value::Null,
        Value::Array(a) => Value::Array(a.iter().take(MAX_JSON_ENTRIES).map(|x| capped_json(x, depth + 1)).collect()),
        Value::Object(m) => Value::Object(m.iter().take(MAX_JSON_ENTRIES).map(|(k, x)| (capped(k, MAX_TEXT_CHARS), capped_json(x, depth + 1))).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
#[path = "provenance_tests.rs"]
mod tests;
