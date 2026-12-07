//! Clip provenance: every way media comes into the project records where it came from and, when
//! AutoCut made it, exactly how ([`filmcraft_project::provenance`], kept in the item's metadata
//! under `autocut.provenance`).
//!
//! | command | does |
//! |---|---|
//! | `provenance.show` | the records of `items` (default: every media item, and any other item that has one), read and checked: `{item, name, provenance}` (`null` without a record), with `issues` for parts of a record that did not read and `error` for one that did not read at all |
//!
//! Entry points record through [`record_in`] (inside the edit that imports or makes the item) or
//! [`record`] (right after that edit, into the same undo step). Recording never makes an import
//! or a generation fail: a problem is logged and the record skipped.
//!
//! - **Imports** ([`imported`], from every `file.import` path): the file (name, size and
//!   fingerprint, the capture date as `media.captureDate` reads it), the path at import and when;
//!   a Google Photos picker sidecar beside the file (`<file>.json` with `googlePhotosId`) makes it
//!   a Google Photos pick.
//! - **Generation** ([`generated`], [`recipe`]): the command and its checked parameters with the
//!   seed made concrete, the model or tool and its pin, the app's version and build; the bytes'
//!   SHA-256 when they were in memory.
//! - **Derived copies** ([`copy_of`]): a copy made from an item, shown in its place or written
//!   beside it, with a recipe whose `inputs` name the item by fingerprint.

use std::sync::Arc;

use filmcraft_project::provenance::{self as pv, AppRef, FileInfo, Input, ModelRef, Origin, Provenance, Recipe};
use filmcraft_project::{ItemId, ItemKind, MediaIdentity, Project};
use serde_json::{Map, Value, json};

use crate::commands::{CommandSpec, always, bad};
use crate::{Result, Session};

pub const SHOW: &str = "provenance.show";
/// Most items `provenance.show` answers for.
const MAX_SHOW: usize = 10_000;
/// The largest picker sidecar read.
#[cfg(not(target_arch = "wasm32"))]
const MAX_SIDECAR_BYTES: u64 = 1 << 20;
/// The longest Google Photos media item id taken from a sidecar.
#[cfg(not(target_arch = "wasm32"))]
const MAX_ID_CHARS: usize = 512;

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: SHOW,
        label: "Clip Provenance",
        menu: &[],
        shortcut: None,
        params: r#"{"items":[id]?}"#,
        enabled: always,
        run: show,
        journal: false,
    }]
}

/// Merge `rec` into `item`'s record in `p`: for an edit closure, so the record is part of that
/// edit's undo step. Returns whether the stored record changed; a problem is logged, never
/// returned.
pub fn record_in(p: &mut Project, item: ItemId, rec: Provenance) -> bool {
    if rec.is_empty() {
        return false;
    }
    let Some(it) = p.item_mut(item) else {
        log::warn!("provenance: item {} is not in the project; nothing recorded", item.0);
        return false;
    };
    let before = it.metadata.get(pv::METADATA_KEY).cloned();
    match pv::merge_into_item(it, rec) {
        Ok(issues) => {
            for i in issues {
                log::warn!("provenance of item {}: {i}", item.0);
            }
            it.metadata.get(pv::METADATA_KEY) != before.as_ref()
        }
        Err(e) => {
            log::warn!("provenance of item {} not recorded: {e}", item.0);
            false
        }
    }
}

/// Merge `rec` into `item`'s record in the project as it is now, inside the caller's undo step:
/// call it right after the edit that imported or made the item (undoing that edit takes the
/// record with it; redoing brings it back). A problem is logged, never returned.
pub fn record(s: &mut Session, item: ItemId, rec: Provenance) {
    if rec.is_empty() {
        return;
    }
    if s.project.item(item).is_none() {
        log::warn!("provenance: item {} is not in the project; nothing recorded", item.0);
        return;
    }
    if record_in(Arc::make_mut(&mut s.project), item, rec) {
        s.bump();
    }
}

/// [`record_in`] as an edit labelled `label`, for a caller that folds its steps into one
/// (`clip_ops::collapse_history`, `Session::edit_group`): the record joins that step, whatever
/// the caller's other steps were (an item it reused, too). Nothing is recorded and no step made
/// when the record cannot be written (logged).
pub fn record_step(s: &mut Session, label: &str, item: ItemId, rec: Provenance) {
    if rec.is_empty() {
        return;
    }
    let r = s.edit(label, |p, _| if record_in(p, item, rec) { Ok(()) } else { Err(crate::EngineError::Other("nothing recorded".into())) });
    if r.is_err() {
        log::debug!("provenance of item {}: no step made", item.0);
    }
}

/// The build that makes things: the app's version and its source hash (no commit hash is built in).
pub fn app() -> AppRef {
    AppRef { version: env!("CARGO_PKG_VERSION").to_string(), build: Some(crate::render_cache::ENGINE.to_string()), commit: None }
}

/// RFC 3339 UTC of Unix seconds.
pub fn rfc3339(unix: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(unix, 0).map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// Now, RFC 3339 UTC.
pub fn now() -> Option<String> {
    let secs = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).ok()?.as_secs();
    rfc3339(i64::try_from(secs).ok()?)
}

/// SHA-256 of bytes already in memory, hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

/// A pin over a model catalogue's files: `catalog:` and the SHA-256 of their `name sha256` lines,
/// sorted (the files are each pinned by SHA-256 in the catalogue and checked when downloaded).
pub fn catalog_pin<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut lines: Vec<String> = files.into_iter().map(|(name, sha)| format!("{name} {sha}\n")).collect();
    lines.sort();
    format!("catalog:{}", sha256_hex(lines.concat().as_bytes()))
}

/// A recipe for `command` with its checked `params`, `seed` and the app.
pub fn recipe(command: &str, params: Value, seed: Option<u64>, deterministic: bool) -> Recipe {
    Recipe { command: command.to_string(), params, seed, app: Some(app()), deterministic, ..Default::default() }
}

/// The entries of `p` named in `keep` (what made the media, not where it went).
pub fn params_of(p: &Value, keep: &[&str]) -> Map<String, Value> {
    keep.iter().filter_map(|k| p.get(*k).filter(|v| !v.is_null()).map(|v| (k.to_string(), v.clone()))).collect()
}

/// The entries of `p` except those named in `drop`.
pub fn params_without(p: &Value, drop: &[&str]) -> Map<String, Value> {
    p.as_object().map(|m| m.iter().filter(|(k, _)| !drop.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default()
}

/// What made by AutoCut records: the recipe, and the bytes' SHA-256 when they were in memory.
pub fn generated(recipe: Option<Recipe>, sha256: Option<String>) -> Provenance {
    let mut r = Provenance::new(Origin::Generated);
    if sha256.is_some() {
        r.file = Some(FileInfo { sha256, ..Default::default() });
    }
    r.recipe = recipe;
    r
}

/// What a recording made in the app records (a voice-over take): no recipe makes it again.
pub fn recorded(sha256: Option<String>) -> Provenance {
    let mut r = Provenance::new(Origin::Recorded);
    r.file = Some(FileInfo { sha256, captured: now(), ..Default::default() });
    r
}

/// `item` as an input of a recipe: its id and its file's identity.
pub fn input_of(p: &Project, item: ItemId, role: &str) -> Input {
    let identity = p.item(item).and_then(|i| i.as_media()).and_then(|m| m.identity);
    Input { item: Some(item.0), bytes: identity.map(|i| i.size), fingerprint: identity.map(|i| pv::fingerprint_hex(&i)), role: Some(role.to_string()) }
}

/// A copy of `item` of `kind` at `path` and how it was made (`recipe`, which gets `item` as its
/// source): the file's identity when it can be read (2 MiB of it at most). The item keeps its own
/// origin; the copy is listed with it.
pub fn copy_of(s: &Session, item: ItemId, kind: &str, path: &str, mut recipe: Recipe) -> Provenance {
    recipe.inputs.push(input_of(&s.project, item, "source"));
    let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let identity = crate::relink::identity_of(&*s.services, path).ok();
    Provenance {
        copies: vec![pv::DerivedCopy { kind: kind.to_string(), path: Some(path.to_string()), file: Some(FileInfo::of(&name, identity)), recipe: Some(recipe) }],
        ..Default::default()
    }
}

/// What an import of the file at `path` records: the file (`name`, `identity`, its capture date),
/// the path and when; a Google Photos pick when the picker's sidecar is beside it.
pub fn imported(path: &str, name: &str, identity: Option<MediaIdentity>) -> Provenance {
    let mut file = FileInfo::of(name, identity);
    file.captured = crate::media_date::file_capture_date(path).and_then(|(t, _)| rfc3339(t));
    let google = picker_sidecar(path);
    let mut r = Provenance::new(if google.is_some() { Origin::GooglePhotos } else { Origin::Local });
    r.file = Some(file);
    r.local = Some(pv::Local { imported_from: Some(path.to_string()), imported_at: now() });
    r.google_photos = google;
    r
}

/// The Google Photos picker's sidecar beside `path` (`<file>.json`, written with each download:
/// `googlePhotosId`, `title`, `created`, `mimeType`), when it names a media item. A video's
/// download is the picker's re-encode, never the original bytes.
#[cfg(not(target_arch = "wasm32"))]
pub fn picker_sidecar(path: &str) -> Option<pv::GooglePhotos> {
    use std::io::Read;
    let side = format!("{path}.json");
    let meta = std::fs::metadata(&side).ok()?;
    if !meta.is_file() || meta.len() > MAX_SIDECAR_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&side).ok()?.take(MAX_SIDECAR_BYTES).read_to_end(&mut bytes).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    let id = v.get("googlePhotosId")?.as_str()?.trim();
    if id.is_empty() || id.chars().count() > MAX_ID_CHARS {
        return None;
    }
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(|s| s.trim().chars().take(pv::MAX_TEXT_CHARS).collect::<String>()).filter(|s| !s.is_empty());
    let mime_type = text("mimeType");
    let download = mime_type.as_deref().is_some_and(|m| m.to_ascii_lowercase().starts_with("video/")).then(|| "pickerReencode".to_string());
    Some(pv::GooglePhotos { media_item_id: Some(id.to_string()), filename: text("title"), created: text("created"), mime_type, download })
}

#[cfg(target_arch = "wasm32")]
pub fn picker_sidecar(_path: &str) -> Option<pv::GooglePhotos> {
    None
}

/// A text field of a hostile JSON value: trimmed, not empty, capped.
fn text_of(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(pv::MAX_TEXT_CHARS).collect())
}

/// What a FrameAtlas handoff's `source` (`catalog.importEditPlan`) says of the media: its asset,
/// provider, source and library ids, and the file's SHA-256 when the handoff pins it (checked
/// before the import).
pub fn from_frame_atlas(source: &Value) -> Provenance {
    let locator = source.get("locator");
    let fa = pv::FrameAtlas {
        asset_id: text_of(source.get("asset_id")),
        provider: text_of(source.get("provider")),
        source_id: text_of(source.get("source_id")),
        library_media_id: text_of(source.get("library_media_id").or_else(|| locator.and_then(|l| l.get("library_media_id")))),
    };
    let mut r = Provenance::new(Origin::FrameAtlas);
    let sha = text_of(source.get("editing_sha256")).filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));
    if sha.is_some() {
        r.file = Some(FileInfo { sha256: sha, ..Default::default() });
    }
    r.frame_atlas = Some(fa);
    r
}

/// What an Insta360 recording records: its stem, when it was shot, the camera and the second
/// lens's file, and whether Insta360 Studio fetched it from the user's cloud.
pub fn from_insta360(rec: &crate::insta360::Recording, from_cloud: bool) -> Provenance {
    let mut r = Provenance::new(Origin::Insta360);
    let text = |s: &str| Some(s.trim().chars().take(pv::MAX_TEXT_CHARS).collect::<String>()).filter(|t| !t.is_empty());
    r.insta360 = Some(pv::Insta360 {
        recording: text(rec.stem.as_str()),
        captured: text(rec.shot.as_str()),
        lens: rec.second_lens.as_deref().and_then(text),
        camera: rec.camera.as_deref().and_then(text),
        from_cloud: from_cloud.then_some(true),
    });
    r
}

/// The model a narration's voice speaks with, the pin of its weights, and whether a replay gives
/// the same audio (the built-in voices are plain DSP; the neural ones are not bit-exact).
pub fn narration_model(n: &filmcraft_project::Narration) -> (ModelRef, bool) {
    use filmcraft_tts as tts;
    let pin = |files: &[tts::catalog::ModelFile]| catalog_pin(files.iter().map(|f| (f.name, f.sha256)));
    if tts::malayalam::is_tag(&n.language) {
        let p = &tts::catalog::INDICF5;
        return (ModelRef { id: p.id.to_string(), weights: Some(pin(p.files)) }, false);
    }
    if n.voice.starts_with(tts::CLONE_PREFIX) {
        return (clone_model(&n.voice), false);
    }
    if tts::catalog::find(&n.voice).is_some() {
        return (ModelRef { id: tts::catalog::PACKAGE_ID.to_string(), weights: Some(pin(tts::catalog::FILES)) }, false);
    }
    (ModelRef { id: "formant".to_string(), weights: None }, true)
}

/// A cloned voice's model, from its profile (the natural engine's VoxCPM release, or the
/// OpenVoice converter).
#[cfg(feature = "neural-voices")]
fn clone_model(voice: &str) -> ModelRef {
    use filmcraft_tts::{catalog, clone};
    let pin = |files: &[catalog::ModelFile]| catalog_pin(files.iter().map(|f| (f.name, f.sha256)));
    let profile = crate::transcript::models_dir().and_then(|dir| clone::load_profile(&clone::voices_dir(&dir), voice).ok());
    match profile {
        Some(p) => match p.model().and_then(catalog::voxcpm) {
            Some(pkg) => ModelRef { id: pkg.id.to_string(), weights: Some(pin(pkg.files)) },
            None => ModelRef { id: catalog::CLONE_PACKAGE_ID.to_string(), weights: Some(pin(catalog::CLONE_FILES)) },
        },
        None => ModelRef { id: "clone".to_string(), weights: None },
    }
}

#[cfg(not(feature = "neural-voices"))]
fn clone_model(_voice: &str) -> ModelRef {
    ModelRef { id: "clone".to_string(), weights: None }
}

/// The recipe of a narration made by `command` (`tts.create`, `tts.edit`, a script's narration):
/// its settings and the voice's model. The script itself is the item's entry in the project's
/// narrations, next to this record.
pub fn narration_recipe(command: &str, n: &filmcraft_project::Narration) -> Recipe {
    let (model, deterministic) = narration_model(n);
    let mut params = serde_json::to_value(n).unwrap_or(Value::Null);
    if let Value::Object(m) = &mut params {
        m.remove("text");
        m.remove("speechDuration");
    }
    let mut r = recipe(command, params, None, deterministic);
    r.model = Some(model);
    r
}

fn show(s: &mut Session, p: &Value) -> Result<Value> {
    let ids: Vec<ItemId> = match p.get("items") {
        None | Some(Value::Null) => s
            .project
            .items
            .iter()
            .filter(|(_, i)| matches!(i.kind, ItemKind::Media(_)) || i.metadata.contains_key(pv::METADATA_KEY))
            .map(|(id, _)| *id)
            .take(MAX_SHOW)
            .collect(),
        Some(v) => {
            let a = v.as_array().ok_or_else(|| bad(SHOW, "`items` must be a list of item ids"))?;
            if a.len() > MAX_SHOW {
                return Err(bad(SHOW, format!("at most {MAX_SHOW} items at once")));
            }
            a.iter().map(|x| x.as_u64().map(ItemId).ok_or_else(|| bad(SHOW, "`items` must be a list of item ids"))).collect::<Result<_>>()?
        }
    };
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let it = s.project.item(id).ok_or_else(|| bad(SHOW, format!("no item {}", id.0)))?;
        let mut row = json!({"item": id.0, "name": it.name, "provenance": Value::Null});
        match pv::of_item(it) {
            Ok(Some(parsed)) => {
                row["provenance"] = parsed.record.to_json();
                if !parsed.issues.is_empty() {
                    row["issues"] = json!(parsed.issues);
                }
            }
            Ok(None) => {}
            Err(e) => row["error"] = json!(e.to_string()),
        }
        out.push(row);
    }
    Ok(json!({"items": out}))
}

#[cfg(test)]
#[path = "provenance_tests.rs"]
mod tests;
