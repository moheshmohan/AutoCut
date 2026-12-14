//! The Templates panel's model: the video template browser's draft (filters, the template being
//! filled and its slots, the Save as Template form, install and share), the library it lists,
//! and the `template.*` commands its buttons run.
//!
//! The browser lists the built-in starters and the user's saved templates ([`read_library`]),
//! filtered by layout, category, how many media they take and words ([`filtered`]). Picking one
//! ([`select`]) opens it: choose the layout, fill its slots from the project's media ([`offer`],
//! [`autofill`]) and type its text, then Preview ([`preview`]: frames of the filled template, the
//! project untouched) and Build ([`build`]: `template.apply`, one undo step). Save as Template
//! ([`start_save`], [`save`]) writes the active sequence into the user templates folder, its
//! clips flagged as slots ([`mark`]); Install ([`install`], [`poll_install`]) adds a `.zip` or an
//! https link; Share exports a `.zip` or OpenTimelineIO ([`export`]) and draws a QR code of a
//! link ([`qr_rgba`]).
//!
//! The draft is UI state (`UiState::templates`): `ui.set {templates: {...}}` patches it
//! ([`patch_draft`]; `fills` are `template.apply`'s `slots`: item ids for media, strings for text).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use filmcraft_engine::Session;
use filmcraft_engine::video_template_frames::{self as frames, Candidate, Frame, THUMB_SIDE};
use filmcraft_engine::video_template_share as vts;
use filmcraft_engine::video_templates as vt;
use filmcraft_templates::Package;
use filmcraft_templates::manifest::{Manifest, Slot, SlotKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::cap_chars;

/// Preview frames.
pub const PREVIEW_FRAMES: usize = 6;
/// Longest side of a preview frame, pixels.
const PREVIEW_SIDE: u32 = 240;
/// Values a slot holds at most in the draft (a template's slot takes at most 256).
pub const MAX_VALUES: usize = 256;
/// Longest text the fields take.
pub const MAX_TEXT: usize = 1000;

/// The aspect filter's choices: (value, label; translated where drawn).
pub const ASPECTS: [(&str, &str); 5] = [("", "Any layout"), ("16:9", "16:9"), ("9:16", "9:16"), ("1:1", "1:1"), ("4:5", "4:5")];
/// The media-count filter's choices: (value, label, min, max; the label translated where drawn).
pub const SLOT_COUNTS: [(&str, &str, usize, usize); 5] = [
    ("", "Any number of clips", 0, usize::MAX),
    ("1", "One clip or photo", 0, 1),
    ("2-3", "2 or 3 clips", 2, 3),
    ("4-6", "4 to 6 clips", 4, 6),
    ("7+", "7 or more clips", 7, usize::MAX),
];
/// The kinds the Mark buttons flag clips with.
pub const MARK_KINDS: [SlotKind; 5] = [SlotKind::Video, SlotKind::Photo, SlotKind::Logo, SlotKind::Music, SlotKind::Text];
/// The layouts a saved template can have besides the sequence's own.
pub const LAYOUTS: [&str; 4] = ["16:9", "9:16", "1:1", "4:5"];

/// The browser's state (UI state, serde so agents can read and set it).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TemplatesDraft {
    /// Search in names, descriptions and tags.
    pub query: String,
    /// Only templates with this layout (`9:16`); empty: all.
    pub aspect: String,
    /// Only this category; empty: all.
    pub category: String,
    /// How many clips or photos it takes: "", "1", "2-3", "4-6", "7+".
    pub slots: String,
    /// The template being filled (its id); none: the grid.
    pub selected: Option<String>,
    /// Its layout.
    pub variant: String,
    /// Slot → values, as `template.apply`'s `slots`: item ids for media, strings for text.
    pub fills: BTreeMap<String, Vec<Value>>,
    /// Offer only Google Photos picks in the slot menus.
    pub google_photos: bool,
    /// Name of the sequence Build makes (empty: the template's name and layout).
    pub name: String,
    /// The sequence the last Build made.
    pub built: Option<u64>,
    /// The Save as Template form, open while set.
    pub save: Option<SaveDraft>,
    /// Install: a `.zip` package's path or an https link to one.
    pub install: String,
    /// The install-from-a-link job running.
    pub install_job: Option<u64>,
    /// Share (the template open): where Export .zip writes (a folder or a `.zip`).
    pub export_path: String,
    /// Share: where Export OpenTimelineIO writes (`.otio`).
    pub otio_path: String,
    /// Share: the link the package will be downloaded from, shown as a QR code.
    pub link: String,
}

/// The Save as Template form (UI state): `template.save`'s parameters for the active sequence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SaveDraft {
    pub name: String,
    pub description: String,
    pub author: String,
    pub license: String,
    pub category: String,
    /// The slot id the Mark buttons flag the selected clips with (empty: the kind's own).
    pub slot: String,
    /// Display names of the slots, by slot id.
    pub slot_names: BTreeMap<String, String>,
    /// A captions slot (of the video slots with sound).
    pub captions: bool,
    /// The layouts besides the sequence's own.
    pub variants: Vec<String>,
    /// Where the thumbnail is taken, seconds (none: the template's own choice).
    pub poster_seconds: Option<f64>,
    /// Media items of the user's (no slot) to bundle with their attribution.
    pub bundle: Vec<u64>,
    /// Write one `.zip` instead of a folder.
    pub zip: bool,
}

impl Default for SaveDraft {
    fn default() -> Self {
        SaveDraft {
            name: String::new(),
            description: String::new(),
            author: String::new(),
            license: "MIT OR Apache-2.0".into(),
            category: "My Templates".into(),
            slot: String::new(),
            slot_names: BTreeMap::new(),
            captions: false,
            variants: vec!["9:16".into(), "1:1".into(), "4:5".into()],
            poster_seconds: None,
            bundle: Vec::new(),
            zip: false,
        }
    }
}

impl SaveDraft {
    /// `template.save`'s parameters (into the user templates folder).
    pub fn params(&self) -> Value {
        let mut p = json!({
            "name": self.name.trim(), "description": self.description, "author": self.author.trim(),
            "license": self.license.trim(), "category": self.category.trim(), "variants": self.variants,
            "captions": self.captions, "zip": self.zip,
        });
        if !self.slot_names.is_empty() {
            p["slots"] =
                Value::Object(self.slot_names.iter().filter(|(_, n)| !n.trim().is_empty()).map(|(k, n)| (k.clone(), json!({"name": n.trim()}))).collect());
        }
        if let Some(x) = self.poster_seconds.filter(|x| x.is_finite() && *x >= 0.0) {
            p["posterSeconds"] = json!(x);
        }
        if !self.bundle.is_empty() {
            p["bundle"] = json!(self.bundle);
        }
        p
    }

    /// A layout ticked on or off.
    pub fn set_layout(&mut self, layout: &str, on: bool) {
        self.variants.retain(|v| v != layout);
        if on {
            self.variants.push(layout.to_string());
        }
    }

    /// One of the user's own files bundled with the template, or not.
    pub fn set_bundled(&mut self, item: u64, on: bool) {
        self.bundle.retain(|x| *x != item);
        if on {
            self.bundle.push(item);
        }
    }

    /// A poster frame chosen (from the start) or left to the template.
    pub fn set_poster(&mut self, on: bool) {
        self.poster_seconds = on.then_some(0.0);
    }
}

impl TemplatesDraft {
    /// `template.apply` / `template.preview` parameters for the selected template.
    pub fn apply_params(&self) -> Option<Value> {
        let id = self.selected.as_ref()?;
        let mut p = json!({"template": id, "slots": self.fills});
        if !self.variant.is_empty() {
            p["variant"] = json!(self.variant);
        }
        if !self.name.trim().is_empty() {
            p["name"] = json!(self.name.trim());
        }
        Some(p)
    }

    /// Back to the grid.
    pub fn back(&mut self) {
        self.selected = None;
    }

    /// Every slot emptied.
    pub fn clear_fills(&mut self) {
        self.fills.clear();
    }

    /// The Save as Template form closed without saving.
    pub fn cancel_save(&mut self) {
        self.save = None;
    }

    /// The parameters of Export .zip (`otio`: Export OpenTimelineIO) for the template open.
    pub fn export_params(&self, otio: bool) -> Option<(&'static str, Value)> {
        let id = self.selected.as_ref()?;
        Some(if otio {
            ("template.exportOtio", json!({"template": id, "path": self.otio_path.trim(), "variant": self.variant}))
        } else {
            ("template.export", json!({"template": id, "path": self.export_path.trim()}))
        })
    }

    /// `template.install`'s parameters: an http(s) link, or a path.
    pub fn install_params(&self) -> Value {
        let what = self.install.trim();
        if what.starts_with("https://") || what.starts_with("http://") { json!({"url": what}) } else { json!({"path": what}) }
    }

    /// Install can start: something to install and no install running.
    pub fn can_install(&self) -> bool {
        !self.install.trim().is_empty() && self.install_job.is_none()
    }
}

/// Apply `ui.set {templates: patch}` to `current`: fields merged into the draft (`fills`
/// replaced per slot); text capped, lists truncated. A template chosen by an agent opens in its
/// default layout unless one is given.
pub fn patch_draft(session: &Session, current: &TemplatesDraft, patch: &Value) -> Result<TemplatesDraft, String> {
    let mut cur = serde_json::to_value(current).map_err(|e| e.to_string())?;
    super::merge(&mut cur, patch);
    let mut d: TemplatesDraft = serde_json::from_value(cur).map_err(|e| format!("bad `templates`: {e}"))?;
    for s in [&mut d.install, &mut d.export_path, &mut d.otio_path, &mut d.link] {
        cap_chars(s, 4096);
    }
    if let Some(sd) = d.save.as_mut() {
        for (s, n) in
            [(&mut sd.name, 200), (&mut sd.description, 4000), (&mut sd.author, 200), (&mut sd.license, 200), (&mut sd.category, 200), (&mut sd.slot, 64)]
        {
            cap_chars(s, n);
        }
        sd.variants.truncate(8);
        sd.bundle.truncate(256);
        if sd.slot_names.len() > 64 {
            sd.slot_names = sd.slot_names.iter().take(64).map(|(k, v)| (k.clone(), v.clone())).collect();
        }
        for v in sd.slot_names.values_mut() {
            cap_chars(v, 200);
        }
        sd.poster_seconds = sd.poster_seconds.filter(|x| x.is_finite() && *x >= 0.0 && *x <= 3600.0);
    }
    for v in d.fills.values_mut() {
        v.truncate(MAX_VALUES);
        for x in v.iter_mut() {
            if let Value::String(s) = x
                && s.len() > MAX_TEXT
            {
                *s = s.chars().take(MAX_TEXT).collect();
            }
        }
    }
    if d.selected != current.selected {
        // a template chosen by an agent: its default layout unless one is given
        if let Some(id) = &d.selected
            && patch.get("variant").is_none()
        {
            d.variant = vt::find_template(session, id, "templates").map(|e| e.package.manifest.default_variant).unwrap_or_default();
        }
    }
    Ok(d)
}

/// One template in the grid.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub id: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub tags: Vec<String>,
    pub seconds: f64,
    pub media_count: usize,
    pub aspects: Vec<String>,
    pub default_variant: String,
    pub captions: bool,
    /// The user's own (saved or installed), not a built-in starter.
    pub user: bool,
}

/// The library, read once (Refresh, or a template saved or installed anywhere, reads it again).
#[derive(Clone, Debug, Default)]
pub struct Library {
    pub cards: Arc<Vec<Card>>,
    /// Files in the user folder that could not be read (`template.list` says why).
    pub invalid: usize,
    pub read: bool,
    /// The user folder's revision when it was read ([`vt::library_revision`]).
    pub revision: u64,
}

impl Library {
    /// Read, and not changed since.
    pub fn is_current(&self) -> bool {
        self.read && self.revision == vt::library_revision()
    }

    /// The categories of its templates, sorted, each once.
    pub fn categories(&self) -> Vec<String> {
        let mut c: Vec<String> = self.cards.iter().map(|c| c.category.clone()).collect();
        c.sort();
        c.dedup();
        c
    }
}

/// Read the library: the built-in starters and the user's templates.
pub fn read_library(session: &Session) -> Library {
    let (lib, invalid) = vt::library(session);
    let cards = lib
        .iter()
        .map(|e| {
            let m = &e.package.manifest;
            Card {
                id: m.id.clone(),
                name: m.name.clone(),
                category: m.category.clone(),
                description: m.description.clone(),
                tags: m.tags.clone(),
                seconds: m.duration.seconds(),
                media_count: m.media_count(),
                aspects: m.variants.iter().map(|v| v.id.clone()).collect(),
                default_variant: m.default_variant.clone(),
                captions: m.captions_slot().is_some(),
                user: e.source != "builtin",
            }
        })
        .collect();
    Library { cards: Arc::new(cards), invalid: invalid.len(), read: true, revision: vt::library_revision() }
}

/// The cards the filters let through.
pub fn filtered<'a>(cards: &'a [Card], d: &TemplatesDraft) -> Vec<&'a Card> {
    let q = d.query.trim().to_lowercase();
    let (min, max) = SLOT_COUNTS.iter().find(|(v, ..)| *v == d.slots).map_or((0, usize::MAX), |(_, _, a, b)| (*a, *b));
    cards
        .iter()
        .filter(|c| d.aspect.is_empty() || c.aspects.contains(&d.aspect))
        .filter(|c| d.category.is_empty() || c.category.eq_ignore_ascii_case(&d.category))
        .filter(|c| c.media_count >= min && c.media_count <= max)
        .filter(|c| {
            q.is_empty()
                || c.name.to_lowercase().contains(&q)
                || c.description.to_lowercase().contains(&q)
                || c.tags.iter().any(|t| t.to_lowercase().contains(&q))
        })
        .collect()
}

/// The layout a card shows: the aspect filter's when it has it, else its own.
pub fn card_variant(c: &Card, d: &TemplatesDraft) -> String {
    if !d.aspect.is_empty() && c.aspects.contains(&d.aspect) { d.aspect.clone() } else { c.default_variant.clone() }
}

/// The project's media that can fill a slot.
pub fn candidates(session: &Session) -> Vec<Candidate> {
    frames::candidates(session, None)
}

/// The candidates a slot of `kind` offers.
pub fn offer(all: &[Candidate], kind: SlotKind, google_photos: bool) -> Vec<Candidate> {
    all.iter()
        .filter(|c| !google_photos || c.google_photos)
        .filter(|c| match kind {
            SlotKind::Music => c.has_audio,
            SlotKind::Photo => c.kind == "photo" || c.kind == "video",
            SlotKind::Video | SlotKind::Logo => c.kind == "video" || c.kind == "photo",
            SlotKind::Text | SlotKind::Captions => false,
        })
        .cloned()
        .collect()
}

/// Fill every empty picture slot from the project's media, in order: photos for photo slots
/// (then clips), clips for video slots, each medium used once while there are enough. How many
/// slots were filled.
pub fn autofill(m: &Manifest, d: &mut TemplatesDraft, all: &[Candidate]) -> usize {
    let mut used: Vec<u64> = d.fills.values().flatten().filter_map(Value::as_u64).collect();
    let mut filled = 0;
    let mut slots: Vec<_> = m.slots.iter().filter(|s| s.kind.is_visual()).collect();
    slots.sort_by_key(|s| s.order);
    for s in slots {
        if d.fills.get(&s.id).is_some_and(|v| !v.is_empty()) {
            continue;
        }
        let mut pool = offer(all, s.kind, d.google_photos);
        let prefer = if s.kind == SlotKind::Video { "video" } else { "photo" };
        pool.sort_by_key(|c| c.kind != prefer);
        let fresh: Vec<u64> = pool.iter().map(|c| c.item.0).filter(|i| !used.contains(i)).collect();
        let source = if fresh.is_empty() { pool.iter().map(|c| c.item.0).collect() } else { fresh };
        let take: Vec<Value> = source.iter().take(s.count as usize).map(|i| json!(i)).collect();
        if take.is_empty() {
            continue;
        }
        used.extend(take.iter().filter_map(Value::as_u64));
        filled += 1;
        d.fills.insert(s.id.clone(), take);
    }
    filled
}

/// A text slot's values as the panel edits them: one per line the slot takes, starting from the
/// template's own text (`own`).
pub fn fit_text_values(values: &mut Vec<Value>, count: usize, own: &[String]) {
    while values.len() < count {
        values.push(json!(own.get(values.len()).cloned().unwrap_or_default()));
    }
    values.truncate(count);
}

/// The longest text a text slot takes in the panel.
pub fn text_limit(s: &Slot) -> usize {
    s.constraints.max_chars.map_or(MAX_TEXT, |n| n as usize).min(MAX_TEXT)
}

/// The template's own text of each of its text slots.
pub fn placeholders(entry: &vt::Entry) -> HashMap<String, Vec<String>> {
    entry.package.manifest.slots.iter().filter(|s| s.kind == SlotKind::Text).map(|s| (s.id.clone(), entry.package.placeholder_texts(&s.id))).collect()
}

/// The slots flagged on the active sequence's clips: id → (kind, clips).
pub fn flagged(session: &Session) -> BTreeMap<String, (SlotKind, usize)> {
    let mut out: BTreeMap<String, (SlotKind, usize)> = BTreeMap::new();
    let Some(q) = session.active_sequence() else { return out };
    for t in q.video_tracks.iter().chain(q.audio_tracks.iter()) {
        for c in &t.items {
            for f in c.markers.iter().filter_map(|m| filmcraft_templates::apply::parse_slot_marker(&m.name)) {
                out.entry(f.slot).or_insert((f.kind, 0)).1 += 1;
            }
        }
    }
    out
}

/// The user's own files in the active sequence that are no slot: `(item, name)`.
pub fn own_media(session: &Session) -> Vec<(u64, String)> {
    session
        .active_sequence()
        .map(|q| vt::own_media(session, q).into_iter().map(|(i, _)| (i.0, session.project.item(i).map(|x| x.name.clone()).unwrap_or_default())).collect())
        .unwrap_or_default()
}

/// `template.markSlot`'s parameters: flag the selected clips as a slot of `kind` (named `slot`,
/// else the kind's own), or clear the flag.
pub fn mark_params(kind: Option<SlotKind>, slot: &str) -> Value {
    let mut p = match kind {
        Some(k) => json!({"kind": k.id()}),
        None => json!({"clear": true}),
    };
    let slot = slot.trim();
    if kind.is_some() && !slot.is_empty() {
        p["slot"] = json!(slot);
    }
    p
}

/// Flag the selected clips ([`mark_params`]); the status line.
pub fn mark(session: &mut Session, kind: Option<SlotKind>, slot: &str) -> String {
    match session.execute("template.markSlot", mark_params(kind, slot)) {
        Ok(v) if v["slot"].is_null() => tlf!("{n} clips are no slot now", n = v["clips"]),
        Ok(v) => tlf!("{n} clips are now slot “{slot}”", n = v["clips"], slot = v["slot"].as_str().unwrap_or_default()),
        Err(e) => e.to_string(),
    }
}

/// Sequence ▸ Save as Video Template…: refused when `template.save` is not available here;
/// otherwise the form opens (the view shows the panel).
pub fn open_save(session: &Session, d: &mut TemplatesDraft) -> Result<(), String> {
    filmcraft_engine::find_command("template.save").map_or(Ok(()), |c| (c.enabled)(session))?;
    start_save(session, d);
    Ok(())
}

/// Open the Save as Template form (kept as it was if open), named after the active sequence
/// when it has no name yet.
pub fn start_save(session: &Session, d: &mut TemplatesDraft) {
    let name = session.state.active_sequence.and_then(|s| session.project.item(s)).map(|i| i.name.clone()).unwrap_or_default();
    let mut sd = d.save.take().unwrap_or_default();
    if sd.name.trim().is_empty() {
        sd.name = name;
    }
    d.save = Some(sd);
}

/// Save can start: the form has a name and there is a sequence to save.
pub fn can_save(session: &Session, d: &TemplatesDraft) -> bool {
    d.save.as_ref().is_some_and(|s| !s.name.trim().is_empty()) && session.state.active_sequence.is_some()
}

/// Save the form's template (`template.save`): the status line, or none without a form. A saved
/// template opens, so the user sees what was saved.
pub fn save(session: &mut Session, d: &mut TemplatesDraft) -> Option<String> {
    let sd = d.save.clone()?;
    Some(match session.execute("template.save", sd.params()) {
        Ok(r) => {
            let name = r["template"]["name"].as_str().unwrap_or_default().to_string();
            let warn = r["warnings"].as_array().map_or(0, Vec::len);
            d.save = None;
            if let Some(id) = r["template"]["id"].as_str() {
                d.selected = Some(id.to_string());
                d.variant = r["template"]["defaultVariant"].as_str().unwrap_or_default().to_string();
                d.fills.clear();
                d.built = None;
            }
            if warn == 0 {
                tlf!("Saved “{name}” to your templates", name)
            } else {
                tlf!("Saved “{name}” to your templates ({n} notes: template.save lists them)", name, n = warn)
            }
        }
        Err(e) => tlf!("Save as Template: {e}", e),
    })
}

/// Install the package the draft names (`template.install`); a link downloads as a job
/// ([`poll_install`]). The status line.
pub fn install(session: &mut Session, d: &mut TemplatesDraft) -> String {
    match session.execute("template.install", d.install_params()) {
        Ok(r) if r["job"].is_u64() => {
            d.install_job = r["job"].as_u64();
            tl!("Downloading the template…").into()
        }
        Ok(r) => {
            d.install.clear();
            tlf!("Installed “{name}”", name = r["name"].as_str().unwrap_or_default())
        }
        Err(e) => tlf!("Install: {e}", e),
    }
}

/// How the install-from-a-link job is going.
#[derive(Clone, Debug, PartialEq)]
pub enum InstallPoll {
    /// No install job (or it is gone).
    Idle,
    /// Still downloading: look again soon.
    Running,
    /// It ended: the status line.
    Done(String),
}

/// Follow the install-from-a-link job: once it ends, say so (the library reads it anew by its
/// revision).
pub fn poll_install(session: &Session, d: &mut TemplatesDraft) -> InstallPoll {
    let Some(id) = d.install_job else { return InstallPoll::Idle };
    let Some(j) = session.jobs.iter().find(|j| j.id == id).map(|j| j.to_json()) else {
        d.install_job = None;
        return InstallPoll::Idle;
    };
    if j["finished"] != json!(true) {
        return InstallPoll::Running;
    }
    d.install_job = None;
    InstallPoll::Done(match j["result"]["error"].as_str() {
        Some(e) => tlf!("Install: {e}", e),
        None => {
            d.install.clear();
            tlf!("Installed {path}", path = j["result"]["path"].as_str().unwrap_or_default())
        }
    })
}

/// Export the template open as a `.zip` (`otio`: its timeline as OpenTimelineIO): the status
/// line, or none without a template open.
pub fn export(session: &mut Session, d: &TemplatesDraft, otio: bool) -> Option<String> {
    let (command, params) = d.export_params(otio)?;
    Some(match session.execute(command, params) {
        Ok(r) => tlf!("Wrote {path}", path = r["path"].as_str().unwrap_or_default()),
        Err(e) => e.to_string(),
    })
}

/// The link checked before a QR code is drawn of it.
pub fn check_link(link: &str) -> Result<(), String> {
    vts::check_url(link)
}

/// The QR code of `link` as RGBA pixels: `(width, height, rgba)`.
pub fn qr_rgba(link: &str) -> Option<(u32, u32, Vec<u8>)> {
    vts::qr_code(link, filmcraft_templates::qr::EcLevel::M).ok().map(|q| q.to_rgba(4, 4))
}

/// The template `id` as read now (a user template is a folder on disk).
pub fn find(session: &Session, id: &str) -> Result<vt::Entry, String> {
    vt::find_template(session, id, "templates").map_err(|e| e.to_string())
}

/// A thumbnail of template `id` in `variant`.
pub fn thumbnail(session: &Session, id: &str, variant: &str) -> Result<Arc<Frame>, String> {
    frames::thumbnail(session, id, Some(variant), None, THUMB_SIDE).map_err(|e| e.to_string())
}

/// Whether a thumbnail key (`id|variant`) is a built-in starter's: those do not change when the
/// user folder does.
pub fn is_builtin_key(key: &str) -> bool {
    key.rsplit_once('|').is_some_and(|(id, _)| filmcraft_templates::builtin::find(id).is_some_and(|p| p.manifest.id == id))
}

/// Whether template `key` still reads as `was` (by its files: `Package`'s `==` is false between
/// two copies of the same template, as a fragment's motion effects hold NaN for "the frame's
/// centre").
pub fn reads_the_same(session: &Session, key: &str, was: &Package) -> bool {
    vt::find_template(session, key, "templates").is_ok_and(|e| e.package.files() == was.files())
}

/// What a preview is drawn for: the template, its layout and its fills.
pub fn preview_key(id: &str, variant: &str, fills: &BTreeMap<String, Vec<Value>>) -> String {
    format!("{id}|{variant}|{}", serde_json::to_string(fills).unwrap_or_default())
}

/// Open template `id`: in the aspect filter's layout when it has it, else its own; its slots
/// empty and no sequence built yet.
pub fn select(session: &Session, d: &mut TemplatesDraft, id: String) {
    let variant = vt::find_template(session, &id, "templates").map(|e| {
        let m = e.package.manifest;
        if !d.aspect.is_empty() && m.variant(Some(&d.aspect)).is_some() { d.aspect.clone() } else { m.default_variant }
    });
    d.variant = variant.unwrap_or_default();
    d.selected = Some(id);
    d.fills.clear();
    d.built = None;
    d.name.clear();
}

/// Auto-fill the open template's empty slots from the project ([`autofill`]): the status line,
/// or none without a template open.
pub fn autofill_selected(session: &Session, d: &mut TemplatesDraft) -> Option<String> {
    let id = d.selected.clone()?;
    let e = vt::find_template(session, &id, "templates").ok()?;
    let all = candidates(session);
    let n = autofill(&e.package.manifest, d, &all);
    Some(if n == 0 { tl!("Nothing in the project fits the empty slots").into() } else { tlf!("Filled {n} slots from the project", n) })
}

/// Frames of the filled template, the project untouched.
pub struct Preview {
    /// What they were drawn for ([`preview_key`]).
    pub key: String,
    /// The template's id and its package as read.
    pub id: String,
    pub package: Arc<Package>,
    pub frames: Vec<Frame>,
    /// The status line: the first warning, or how many frames.
    pub status: String,
}

/// Preview the open template as filled: none without a template open, else its frames or the
/// status line saying why not.
pub fn preview(session: &Session, d: &TemplatesDraft) -> Option<Result<Preview, String>> {
    let p = d.apply_params()?;
    let id = d.selected.clone().unwrap_or_default();
    let r = vt::find_template(session, &id, "template.preview").and_then(|e| {
        let wanted = vt::read_slots(&e.package.manifest, &p, "template.preview")?;
        let fills = vt::fills_without_import(&e.package.manifest, wanted, "template.preview")?;
        let (fs, warnings) = frames::preview(session, &id, p["variant"].as_str(), fills, PREVIEW_FRAMES, PREVIEW_SIDE)?;
        Ok((fs, warnings, Arc::new(e.package)))
    });
    Some(match r {
        Ok((frames, warnings, package)) => {
            let status = match warnings.first() {
                Some(w) => tlf!("Preview: {what}", what = w),
                None => tlf!("Preview: {n} frames", n = frames.len()),
            };
            Ok(Preview { key: preview_key(&id, &d.variant, &d.fills), id, package, frames, status })
        }
        Err(e) => Err(tlf!("Preview: {what}", what = e)),
    })
}

/// Build the open template (`template.apply`, one undo step): none without a template open,
/// else the status line, `Ok` when the new sequence was made (the view shows the Timeline).
pub fn build(session: &mut Session, d: &mut TemplatesDraft) -> Option<Result<String, String>> {
    let p = d.apply_params()?;
    Some(match session.execute("template.apply", p) {
        Ok(r) => {
            d.built = r["sequence"].as_u64();
            let warn = r["warnings"].as_array().and_then(|w| w.first()).and_then(Value::as_str).map(|w| format!(" ({w})")).unwrap_or_default();
            let name = r["name"].as_str().unwrap_or(tl!("the sequence"));
            Ok(tlf!("Built “{name}”, {seconds} s{warn}", name, seconds = format!("{:.1}", r["seconds"].as_f64().unwrap_or(0.0)), warn))
        }
        Err(e) => Err(tlf!("Build: {e}", e)),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    use filmcraft_project::ItemId;

    use super::*;

    fn card(id: &str, cat: &str, media: usize, aspects: &[&str]) -> Card {
        Card {
            id: id.into(),
            name: id.into(),
            category: cat.into(),
            description: String::new(),
            tags: vec!["beat".into()],
            seconds: 10.0,
            media_count: media,
            aspects: aspects.iter().map(|a| a.to_string()).collect(),
            default_variant: aspects.first().copied().unwrap_or("16:9").into(),
            captions: false,
            user: false,
        }
    }

    fn candidate(item: u64, kind: &'static str, google_photos: bool) -> Candidate {
        Candidate {
            item: ItemId(item),
            name: format!("{kind}{item}"),
            kind,
            width: 1920,
            height: 1080,
            seconds: 5.0,
            has_audio: kind != "photo",
            google_photos,
        }
    }

    #[test]
    fn filters_by_layout_category_count_and_words() {
        let cards = vec![card("a", "Vlog", 1, &["16:9", "9:16"]), card("b", "Social", 4, &["1:1", "16:9", "9:16"]), card("c", "Vlog", 2, &["16:9", "9:16"])];
        let ids = |d: &TemplatesDraft| filtered(&cards, d).iter().map(|c| c.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&TemplatesDraft::default()), ["a", "b", "c"]);
        assert_eq!(ids(&TemplatesDraft { aspect: "1:1".into(), ..Default::default() }), ["b"]);
        assert_eq!(ids(&TemplatesDraft { category: "vlog".into(), ..Default::default() }), ["a", "c"]);
        assert_eq!(ids(&TemplatesDraft { slots: "2-3".into(), ..Default::default() }), ["c"]);
        assert_eq!(ids(&TemplatesDraft { slots: "4-6".into(), ..Default::default() }), ["b"]);
        assert_eq!(ids(&TemplatesDraft { query: "BEAT".into(), ..Default::default() }), ["a", "b", "c"]);
        assert!(ids(&TemplatesDraft { query: "nothing".into(), ..Default::default() }).is_empty());
        // a card shows the filtered layout when it has it
        let d = TemplatesDraft { aspect: "1:1".into(), ..Default::default() };
        assert_eq!(card_variant(&cards[1], &d), "1:1");
        assert_eq!(card_variant(&cards[0], &d), "16:9");
        let lib = Library { cards: Arc::new(cards), ..Default::default() };
        assert_eq!(lib.categories(), ["Social", "Vlog"]);
        assert!(!lib.is_current(), "not read yet");
    }

    #[test]
    fn apply_params_carry_the_fills() {
        let mut d = TemplatesDraft { selected: Some("builtin:quote-card".into()), variant: "1:1".into(), ..Default::default() };
        d.fills.insert("quote".into(), vec![json!("Be kind")]);
        d.fills.insert("background".into(), vec![json!(12)]);
        let p = d.apply_params().unwrap();
        assert_eq!(p, json!({"template": "builtin:quote-card", "variant": "1:1", "slots": {"background": [12], "quote": ["Be kind"]}}));
        assert!(TemplatesDraft::default().apply_params().is_none());
        assert_eq!(preview_key("builtin:quote-card", "1:1", &d.fills), r#"builtin:quote-card|1:1|{"background":[12],"quote":["Be kind"]}"#);
    }

    #[test]
    fn the_save_form_says_what_template_save_takes() {
        let mut sd = SaveDraft { name: "  Demo Kit ".into(), author: " me ".into(), ..Default::default() };
        sd.slot_names.insert("hero".into(), " Hero shot ".into());
        sd.slot_names.insert("blank".into(), "  ".into());
        sd.set_layout("16:9", true);
        sd.set_layout("1:1", false);
        sd.set_bundled(7, true);
        sd.set_bundled(8, true);
        sd.set_bundled(7, false);
        sd.set_poster(true);
        let p = sd.params();
        assert_eq!((p["name"].as_str(), p["author"].as_str(), p["license"].as_str()), (Some("Demo Kit"), Some("me"), Some("MIT OR Apache-2.0")));
        assert_eq!(p["slots"], json!({"hero": {"name": "Hero shot"}}), "unnamed slots keep their own names");
        assert_eq!(p["variants"], json!(["9:16", "4:5", "16:9"]));
        assert_eq!((p["bundle"].clone(), p["posterSeconds"].clone()), (json!([8]), json!(0.0)));
        sd.set_poster(false);
        sd.bundle.clear();
        sd.poster_seconds = Some(f64::NAN);
        let p = sd.params();
        assert!(p.get("posterSeconds").is_none() && p.get("bundle").is_none(), "{p}");
    }

    #[test]
    fn mark_params_flag_or_clear() {
        assert_eq!(mark_params(Some(SlotKind::Photo), "  "), json!({"kind": "photo"}));
        assert_eq!(mark_params(Some(SlotKind::Video), " hero "), json!({"kind": "video", "slot": "hero"}));
        assert_eq!(mark_params(None, "hero"), json!({"clear": true}), "clearing names no slot");
    }

    #[test]
    fn install_and_export_parameters() {
        let mut d = TemplatesDraft { install: " https://example.com/kit.zip ".into(), ..Default::default() };
        assert_eq!(d.install_params(), json!({"url": "https://example.com/kit.zip"}));
        assert!(d.can_install());
        d.install = "/tmp/kit.zip".into();
        assert_eq!(d.install_params(), json!({"path": "/tmp/kit.zip"}));
        d.install_job = Some(3);
        assert!(!d.can_install(), "one install at a time");
        assert!(d.export_params(false).is_none(), "no template open");
        d.selected = Some("user:kit".into());
        d.variant = "9:16".into();
        d.export_path = " /tmp/out ".into();
        d.otio_path = "/tmp/kit.otio".into();
        assert_eq!(d.export_params(false), Some(("template.export", json!({"template": "user:kit", "path": "/tmp/out"}))));
        assert_eq!(d.export_params(true), Some(("template.exportOtio", json!({"template": "user:kit", "path": "/tmp/kit.otio", "variant": "9:16"}))));
    }

    #[test]
    fn slots_are_offered_what_fits_and_auto_filled_once_each() {
        let all = [candidate(1, "video", false), candidate(2, "photo", true), candidate(3, "photo", false), candidate(4, "audio", false)];
        let ids = |v: Vec<Candidate>| v.into_iter().map(|c| c.item.0).collect::<Vec<_>>();
        assert_eq!(ids(offer(&all, SlotKind::Photo, false)), [1, 2, 3]);
        assert_eq!(ids(offer(&all, SlotKind::Photo, true)), [2], "only Google Photos picks");
        assert_eq!(ids(offer(&all, SlotKind::Music, false)), [1, 4]);
        assert!(offer(&all, SlotKind::Text, false).is_empty());
        // a built-in starter's picture slots, filled from the project
        let s = Session::default();
        let e = find(&s, "builtin:photo-collage").unwrap();
        let mut d = TemplatesDraft { selected: Some("builtin:photo-collage".into()), ..Default::default() };
        let n = autofill(&e.package.manifest, &mut d, &all);
        assert!(n > 0, "{:?}", d.fills);
        let mut used: Vec<u64> = d.fills.values().flatten().filter_map(Value::as_u64).collect();
        assert!(used.iter().all(|i| [1, 2, 3].contains(i)), "{used:?}");
        let before = used.len();
        used.sort_unstable();
        used.dedup();
        assert_eq!(used.len(), before.min(3), "each medium once while there are enough");
        // full slots are left alone
        let again = d.fills.clone();
        autofill(&e.package.manifest, &mut d, &all);
        assert_eq!(d.fills, again);
        // a text slot starts from the template's own text
        let mut values = vec![json!("typed")];
        fit_text_values(&mut values, 3, &["first".to_string(), "second".to_string()]);
        assert_eq!(values, [json!("typed"), json!("second"), json!("")]);
        fit_text_values(&mut values, 1, &[]);
        assert_eq!(values, [json!("typed")]);
    }

    #[test]
    fn select_back_and_clear() {
        let s = Session::default();
        let mut d = TemplatesDraft { aspect: "1:1".into(), name: "old".into(), built: Some(9), ..Default::default() };
        d.fills.insert("x".into(), vec![json!(1)]);
        select(&s, &mut d, "builtin:photo-collage".into());
        assert_eq!((d.selected.as_deref(), d.variant.as_str()), (Some("builtin:photo-collage"), "1:1"), "the layout the browser was filtered to");
        assert!(d.fills.is_empty() && d.built.is_none() && d.name.is_empty());
        let own = find(&s, "builtin:photo-collage").unwrap().package.manifest.default_variant;
        let mut plain = TemplatesDraft::default();
        select(&s, &mut plain, "builtin:photo-collage".into());
        assert_eq!(plain.variant, own);
        // a template that is not there opens with no layout (the panel says it is gone)
        select(&s, &mut plain, "builtin:no-such-template".into());
        assert_eq!(plain.variant, "");
        plain.fills.insert("x".into(), vec![json!(1)]);
        plain.clear_fills();
        assert!(plain.fills.is_empty());
        plain.back();
        assert!(plain.selected.is_none());
        assert!(preview(&s, &plain).is_none() && autofill_selected(&s, &mut plain).is_none(), "nothing open");
    }

    #[test]
    fn patches_cap_what_agents_send() {
        let s = Session::default();
        let d = TemplatesDraft::default();
        let long = "x".repeat(5000);
        let p = patch_draft(
            &s,
            &d,
            &json!({"link": long, "fills": {"t": [long, 1]}, "save": {"name": long, "slot": long, "variants": vec!["a"; 12], "posterSeconds": 1e9}}),
        )
        .unwrap();
        assert_eq!(p.link.chars().count(), 4096);
        assert_eq!(p.fills["t"][0].as_str().map(str::len), Some(MAX_TEXT));
        let sd = p.save.unwrap();
        assert_eq!((sd.name.len(), sd.slot.len(), sd.variants.len(), sd.poster_seconds), (200, 64, 8, None));
        // a template chosen by an agent opens in its own layout unless one is given
        let p = patch_draft(&s, &d, &json!({"selected": "builtin:photo-collage"})).unwrap();
        assert_eq!(p.variant, find(&s, "builtin:photo-collage").unwrap().package.manifest.default_variant);
        let p = patch_draft(&s, &d, &json!({"selected": "builtin:photo-collage", "variant": "4:5"})).unwrap();
        assert_eq!(p.variant, "4:5");
        assert!(patch_draft(&s, &d, &json!({"fills": "all"})).is_err());
        assert!(patch_draft(&s, &d, &json!({"save": {"bundle": ["x"]}})).is_err());
    }

    /// The install-from-a-link job is followed until it ends; its end is said once.
    #[test]
    fn an_install_job_is_followed_to_its_end() {
        let mut s = Session::default();
        let mut d = TemplatesDraft { install: "https://example.com/kit.zip".into(), ..Default::default() };
        assert_eq!(poll_install(&s, &mut d), InstallPoll::Idle);
        let progress = Arc::new(filmcraft_export::Progress::default());
        let result = Arc::new(Mutex::new(None));
        s.jobs.push(filmcraft_engine::Job { id: 4, label: "install".into(), progress: progress.clone(), result: result.clone() });
        d.install_job = Some(4);
        assert_eq!(poll_install(&s, &mut d), InstallPoll::Running);
        *result.lock().unwrap() = Some(Err("the link answered 404".to_string()));
        progress.finished.store(true, Ordering::Relaxed);
        assert_eq!(poll_install(&s, &mut d), InstallPoll::Done("Install: the link answered 404".into()));
        assert_eq!((d.install_job, d.install.as_str()), (None, "https://example.com/kit.zip"), "kept to try again");
        assert_eq!(poll_install(&s, &mut d), InstallPoll::Idle);
        // a download that worked
        *result.lock().unwrap() = Some(Ok(filmcraft_export::Report { path: "<data>/Video Templates/kit".into(), ..Default::default() }));
        d.install_job = Some(4);
        assert_eq!(poll_install(&s, &mut d), InstallPoll::Done("Installed <data>/Video Templates/kit".into()));
        assert!(d.install.is_empty());
        // a job the session no longer has
        d.install_job = Some(99);
        assert_eq!(poll_install(&s, &mut d), InstallPoll::Idle);
        assert!(d.install_job.is_none());
    }

    /// What the buttons say when the engine refuses: the error, on the status line.
    #[test]
    fn refusals_reach_the_status_line() {
        let mut s = Session::default();
        let mut d = TemplatesDraft { install: "/no/such/kit.zip".into(), ..Default::default() };
        assert!(install(&mut s, &mut d).starts_with("Install: "));
        assert!(d.install_job.is_none() && !d.install.is_empty());
        // no form, nothing saved; a form without a sequence is refused and stays open
        assert!(save(&mut s, &mut d).is_none());
        start_save(&s, &mut d);
        assert!(d.save.is_some() && !can_save(&s, &d), "no sequence to save");
        d.save.as_mut().unwrap().name = "Kit".into();
        assert!(save(&mut s, &mut d).is_some_and(|m| m.starts_with("Save as Template: ")));
        assert!(d.save.is_some());
        d.cancel_save();
        assert!(d.save.is_none());
        assert!(open_save(&s, &mut d).is_err(), "Save as Video Template needs a sequence");
        assert!(export(&mut s, &d, false).is_none() && build(&mut s, &mut d).is_none(), "nothing open");
        assert!(flagged(&s).is_empty() && own_media(&s).is_empty());
        assert!(!mark(&mut s, Some(SlotKind::Video), "").is_empty());
    }

    #[test]
    fn share_draws_a_qr_code_of_a_link() {
        let (w, h, px) = qr_rgba("https://example.com/kit.zip").unwrap();
        assert!(w > 0 && w == h);
        assert_eq!(px.len(), (w * h * 4) as usize);
        assert!(is_builtin_key("builtin:photo-collage|1:1"));
        assert!(!is_builtin_key("user:kit|1:1") && !is_builtin_key("builtin:photo-collage"));
    }
}
