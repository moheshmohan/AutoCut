//! Templates panel: the video template browser. A grid of the built-in starters and the user's
//! saved templates, each with a thumbnail rendered from its own placeholder sequence
//! (`template.thumbnail`), filtered by layout (16:9, 9:16, 1:1, 4:5), category and how many
//! media it takes. Picking one opens it: choose the layout, fill its slots from the project's
//! media (the Google Photos picks already imported can be shown alone), type its text — or
//! Auto-fill from the bin — then Preview (frames of the filled template, the project untouched)
//! and Build (`template.apply`: one undo step; the new sequence opens in the Timeline to tweak).
//!
//! This file only draws (and keeps the textures of thumbnails, previews and the QR code): the
//! draft, the library and the `template.*` commands are the model's
//! ([`crate::models::templates`]).
//!
//! The draft is UI state: `ui.set {templates: {...}}` patches it (`fills` are `template.apply`'s
//! `slots`: item ids for media, strings for text). Automation ids: `templates.search`,
//! `templates.aspect`, `templates.category`, `templates.slotCount`, `templates.refresh`,
//! `templates.card.<template id>`, `templates.back`, `templates.variant`,
//! `templates.variant.<id>`, `templates.googlePhotos`, `templates.autofill`, `templates.clear`,
//! `templates.slot.<slot>.add`, `templates.slot.<slot>.option.<item id>`,
//! `templates.slot.<slot>.<i>.remove`, `templates.slot.<slot>.text.<i>`, `templates.name`,
//! `templates.preview`, `templates.previewFrame.<k>`, `templates.build`, `templates.openTimeline`.
//!
//! Authoring and sharing (A3): Save as Template… (`templates.saveAs`, also Sequence ▸ Save as Video
//! Template…) opens a form — `templates.save.name` / `.description` / `.author` / `.license` /
//! `.category`, `templates.save.slotId` and `templates.save.mark.<kind>` / `.mark.clear` (flag the
//! selected clips), `templates.save.slot.<id>.name`, `templates.save.captions`,
//! `templates.save.variant.<layout>`, `templates.save.posterOn` / `.poster`,
//! `templates.save.bundle.<item>`, `templates.save.zip`, `templates.save.cancel` / `.close` /
//! `.go` — that writes into the user templates folder. `templates.install.path` and
//! `templates.install.go` install a `.zip` or an https link. An open template's Share section:
//! `templates.share.exportPath` / `.export`, `templates.share.otioPath` / `.otio`,
//! `templates.share.link` and its QR code `templates.share.qr`. Quick Short… (`templates.quickShort`)
//! opens the dialog that lets AutoCut pick a template and fill it from the clips
//! ([`crate::panels::quick_short`]).

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Rect, Sense, pos2, vec2};
use serde_json::{Value, json};

use filmcraft_engine::video_templates as vt;
use filmcraft_templates::manifest::SlotKind;

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::models::templates::{self as model, ASPECTS, Card, InstallPoll, LAYOUTS, Library, MARK_KINDS, SLOT_COUNTS};

const PAD: f32 = 12.0;
const CARD_W: f32 = 176.0;
const THUMB_H: f32 = 108.0;
const CARD_H: f32 = THUMB_H + 54.0;
const FOOTER_H: f32 = 44.0;
/// New thumbnails drawn per frame (each renders the template's sequence once).
const THUMBS_PER_FRAME: usize = 2;

/// Apply `ui.set {templates: patch}` ([`model::patch_draft`]).
pub fn patch(app: &mut FilmcraftApp, patch: &Value) -> Result<(), String> {
    app.ui.templates = model::patch_draft(&app.session, &app.ui.templates, patch)?;
    Ok(())
}

/// Textures of thumbnails (`id|variant`) and of the current preview.
#[derive(Clone, Default)]
struct Textures {
    thumbs: HashMap<String, egui::TextureHandle>,
    failed: HashMap<String, String>,
    preview_key: String,
    preview: Vec<(egui::TextureHandle, f64)>,
    /// The template the preview was drawn from (the key it was found by, and the package as read).
    preview_of: Option<(String, Arc<filmcraft_templates::Package>)>,
}

impl Textures {
    /// The user templates folder changed (a template saved or installed, by this window, another
    /// one or an agent): what did not change stays. The built-in thumbnails are compiled in; the
    /// preview stays while its template reads the same. The rest is drawn anew. (Dropping it all
    /// made the preview vanish whenever any template was installed, and with it a UI test that
    /// ran beside one that installs.)
    fn library_changed(&mut self, session: &filmcraft_engine::Session) {
        self.thumbs.retain(|k, _| model::is_builtin_key(k));
        self.failed.retain(|k, _| model::is_builtin_key(k));
        let same = self.preview_of.as_ref().is_some_and(|(key, was)| model::reads_the_same(session, key, was));
        if !same {
            self.preview_key.clear();
            self.preview.clear();
            self.preview_of = None;
        }
    }
}

/// The template being filled, as read.
#[derive(Clone)]
struct Selected {
    id: String,
    entry: Arc<vt::Entry>,
}

fn sel_id() -> egui::Id {
    egui::Id::new("templates-panel-selected")
}

fn lib_id() -> egui::Id {
    egui::Id::new("templates-panel-library")
}

fn tex_id() -> egui::Id {
    egui::Id::new("templates-panel-textures")
}

enum Action {
    Refresh,
    Select(String),
    Back,
    AutoFill,
    Clear,
    Preview,
    Build,
    OpenTimeline,
    OpenSave,
    CancelSave,
    Save,
    /// Flag the selected clips as a slot of this kind (None: clear the flag).
    Mark(Option<SlotKind>),
    Install,
    Export,
    ExportOtio,
    /// Open the Quick Short dialog.
    QuickShort,
}

fn kind_label(k: SlotKind) -> &'static str {
    match k {
        SlotKind::Video => tl!("Video"),
        SlotKind::Photo => tl!("Photo"),
        SlotKind::Logo => tl!("Logo"),
        SlotKind::Music => tl!("Music"),
        SlotKind::Text => tl!("Text"),
        SlotKind::Captions => tl!("Captions"),
    }
}

/// The Template Slot submenu of the Timeline's clip menu: flag the selected clips as a slot of a
/// kind (`template.markSlot`), or clear the flag. Automation ids
/// `timeline.clipMenu.templateSlot.<kind>` and `timeline.clipMenu.templateSlot.clear`.
pub fn slot_menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, any: bool) {
    let mut run: Option<Option<SlotKind>> = None;
    ui.add_enabled_ui(any, |ui| {
        let r = ui.menu_button(tl!("Template Slot"), |ui| {
            for k in MARK_KINDS {
                let label = kind_label(k);
                let r = ui.button(label);
                app.auto.add(&format!("timeline.clipMenu.templateSlot.{}", k.id()), r.rect, label);
                if r.clicked() {
                    run = Some(Some(k));
                    ui.close();
                }
            }
            ui.separator();
            let r = ui.button(tl!("Not a Slot"));
            app.auto.add("timeline.clipMenu.templateSlot.clear", r.rect, tl!("Not a Slot"));
            if r.clicked() {
                run = Some(None);
                ui.close();
            }
        });
        app.auto.add_response("timeline.clipMenu.template.markSlot", &r.response, tl!("Template Slot"));
    });
    if let Some(kind) = run {
        app.ui.status = model::mark(&mut app.session, kind, "");
    }
}

/// Sequence ▸ Save as Video Template…: the panel with the save form open.
pub fn open_save(app: &mut FilmcraftApp) -> Result<Value, String> {
    model::open_save(&app.session, &mut app.ui.templates)?;
    app.show_panel(PanelKind::Templates);
    Ok(json!({"panel": "Templates"}))
}

/// A finished install-from-a-link job: say so (the library reads the folder again).
fn poll_install(app: &mut FilmcraftApp, ctx: &egui::Context) {
    match model::poll_install(&app.session, &mut app.ui.templates) {
        InstallPoll::Idle => {}
        InstallPoll::Running => ctx.request_repaint_after(std::time::Duration::from_millis(100)),
        InstallPoll::Done(status) => app.ui.status = status,
    }
}

/// The QR code of `link` as a texture (cached by the link).
fn qr_texture(ctx: &egui::Context, link: &str) -> Option<egui::TextureHandle> {
    #[derive(Clone, Default)]
    struct Qr(String, Option<egui::TextureHandle>);
    let id = egui::Id::new("templates-panel-qr");
    if let Some(Qr(k, t)) = ctx.data(|d| d.get_temp::<Qr>(id))
        && k == link
    {
        return t;
    }
    let tex = model::qr_rgba(link).map(|(w, h, px)| {
        ctx.load_texture("template-share-qr", egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px), egui::TextureOptions::NEAREST)
    });
    ctx.data_mut(|d| d.insert_temp(id, Qr(link.to_string(), tex.clone())));
    tex
}

/// The Save as Template form: what the template is called and who made it, its placeholders
/// (mark the selected clips), a captions slot, its layouts, the poster frame, the user's own
/// files to bundle; Save writes it into the user templates folder.
fn save_form(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, body: Rect, actions: &mut Vec<Action>) {
    let t = app.tokens;
    let slots = model::flagged(&app.session);
    let own = model::own_media(&app.session);
    let selected = app.session.state.selection.len();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).id_salt("templates-save"));
    let ui = &mut child;
    egui::ScrollArea::vertical().id_salt("templates-save-scroll").auto_shrink([false, false]).show(ui, |ui| {
        ui.set_max_width(ui.available_width() - 6.0);
        let w = ui.available_width();
        ui.horizontal(|ui| {
            let b = ui.small_button(tl!("‹ All templates"));
            add(&mut app.auto, ui, "templates.save.cancel", b.rect, tl!("All templates"));
            if b.clicked() {
                actions.push(Action::CancelSave);
            }
            ui.label(egui::RichText::new(tl!("Save as Template")).color(t.text).size(14.0).strong());
        });
        small(ui, &t, tl!("Your clips become placeholders: the template never carries your footage, photos or words."));
        ui.add_space(6.0);
        let Some(sd) = app.ui.templates.save.as_mut() else { return };
        for (id, label, field, max) in [
            ("templates.save.name", tl!("Name"), &mut sd.name, 200),
            ("templates.save.description", tl!("Description"), &mut sd.description, 4000),
            ("templates.save.author", tl!("Author"), &mut sd.author, 200),
            ("templates.save.license", tl!("Licence (SPDX)"), &mut sd.license, 200),
            ("templates.save.category", tl!("Category"), &mut sd.category, 200),
        ] {
            ui.horizontal(|ui| {
                ui.add_sized(vec2(90.0, 18.0), egui::Label::new(egui::RichText::new(label).color(t.text_dim).size(11.5)));
                let r = ui.add(egui::TextEdit::singleline(field).desired_width((w - 100.0).max(60.0)).char_limit(max));
                add(&mut app.auto, ui, id, r.rect, label);
            });
        }
        ui.add_space(8.0);
        ui.label(egui::RichText::new(tl!("Placeholders")).color(t.text).size(12.0).strong());
        small(ui, &t, &tlf!("Mark the selected clips ({n}) as a slot:", n = selected));
        ui.horizontal_wrapped(|ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut sd.slot).hint_text(tl!("slot id (optional)")).desired_width(120.0).char_limit(64));
            add(&mut app.auto, ui, "templates.save.slotId", r.rect, tl!("slot id (optional)"));
            for k in MARK_KINDS {
                let b = ui.add_enabled(selected > 0, egui::Button::new(kind_label(k)).small());
                add(&mut app.auto, ui, &format!("templates.save.mark.{}", k.id()), b.rect, kind_label(k));
                if b.clicked() {
                    actions.push(Action::Mark(Some(k)));
                }
            }
            let b = ui.add_enabled(selected > 0, egui::Button::new(tl!("Not a Slot")).small());
            add(&mut app.auto, ui, "templates.save.mark.clear", b.rect, tl!("Not a Slot"));
            if b.clicked() {
                actions.push(Action::Mark(None));
            }
        });
        if slots.is_empty() {
            small(ui, &t, tl!("No clip is a slot yet: select clips in the Timeline and mark them."));
        }
        for (id, (kind, n)) in &slots {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("{} · {id} · {}", kind_label(*kind), tlf!("{n} clips", n))).color(t.text).size(11.5));
                let name = sd.slot_names.entry(id.clone()).or_default();
                let r = ui.add(egui::TextEdit::singleline(name).hint_text(tl!("name shown when filling")).desired_width((w - 220.0).max(60.0)).char_limit(200));
                add(&mut app.auto, ui, &format!("templates.save.slot.{id}.name"), r.rect, id);
            });
        }
        ui.add_space(8.0);
        let c = ui.checkbox(&mut sd.captions, tl!("Captions slot (transcribed from the video slots with sound)"));
        add(&mut app.auto, ui, "templates.save.captions", c.rect, tl!("Captions slot"));
        ui.horizontal_wrapped(|ui| {
            small(ui, &t, tl!("Layouts:"));
            for l in LAYOUTS {
                let mut on = sd.variants.iter().any(|v| v == l);
                let c = ui.checkbox(&mut on, l);
                add(&mut app.auto, ui, &format!("templates.save.variant.{l}"), c.rect, l);
                if c.changed() {
                    sd.set_layout(l, on);
                }
            }
        });
        ui.horizontal(|ui| {
            let mut has = sd.poster_seconds.is_some();
            let c = ui.checkbox(&mut has, tl!("Poster frame at"));
            add(&mut app.auto, ui, "templates.save.posterOn", c.rect, tl!("Poster frame at"));
            if c.changed() {
                sd.set_poster(has);
            }
            if let Some(x) = sd.poster_seconds.as_mut() {
                let r = ui.add(egui::DragValue::new(x).range(0.0..=3600.0).speed(0.1).suffix(" s"));
                add(&mut app.auto, ui, "templates.save.poster", r.rect, tl!("Poster frame at"));
            }
        });
        if !own.is_empty() {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(tl!("Your own files outside the slots")).color(t.text).size(12.0).strong());
            small(ui, &t, tl!("Left out unless you bundle them; a bundled file is marked as yours, under the template's licence."));
            for (item, name) in &own {
                let mut on = sd.bundle.contains(item);
                let c = ui.checkbox(&mut on, tlf!("Bundle “{name}”", name));
                add(&mut app.auto, ui, &format!("templates.save.bundle.{item}"), c.rect, name);
                if c.changed() {
                    sd.set_bundled(*item, on);
                }
            }
        }
        ui.add_space(6.0);
        let c = ui.checkbox(&mut sd.zip, tl!("Save as one .zip file"));
        add(&mut app.auto, ui, "templates.save.zip", c.rect, tl!("Save as one .zip file"));
    });
    // footer: Cancel | Save
    let fy = rect.max.y - FOOTER_H + 8.0;
    let half = (rect.width() - PAD * 2.0 - 8.0) / 2.0;
    let ready = model::can_save(&app.session, &app.ui.templates);
    for (k, (bid, text)) in [("templates.save.close", tl!("Cancel")), ("templates.save.go", tl!("Save Template"))].into_iter().enumerate() {
        let r = Rect::from_min_size(pos2(rect.min.x + PAD + k as f32 * (half + 8.0), fy), vec2(half, 28.0));
        let primary = k == 1;
        let b = ui.put(
            r,
            egui::Button::new(egui::RichText::new(text).strong().color(if primary { egui::Color32::WHITE } else { t.text })).fill(if primary {
                t.accent
            } else {
                t.field_bg
            }),
        );
        app.auto.add(bid, r, text);
        if b.clicked() && (!primary || ready) {
            actions.push(if primary { Action::Save } else { Action::CancelSave });
        }
    }
}

/// The open template's Share section: one `.zip` to pass on, its timeline as OpenTimelineIO, and
/// the QR code of the link it will be downloaded from.
fn share_section(app: &mut FilmcraftApp, ui: &mut egui::Ui, ctx: &egui::Context, w: f32, actions: &mut Vec<Action>) {
    let t = app.tokens;
    ui.add_space(8.0);
    ui.label(egui::RichText::new(tl!("Share")).color(t.text).size(12.0).strong());
    small(ui, &t, tl!("Templates are plain files: pass on the .zip, or put it online and share its link."));
    let d = &mut app.ui.templates;
    for (field, hint, bid, fid, label, action) in [
        (&mut d.export_path, tl!("Folder or .zip path"), "templates.share.export", "templates.share.exportPath", tl!("Export .zip"), Action::Export),
        (&mut d.otio_path, tl!(".otio path"), "templates.share.otio", "templates.share.otioPath", tl!("Export OpenTimelineIO"), Action::ExportOtio),
    ] {
        ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(field).hint_text(hint).desired_width((w - 170.0).max(60.0)).char_limit(4096));
            add(&mut app.auto, ui, fid, r.rect, hint);
            let b = ui.add_enabled(!field.trim().is_empty(), egui::Button::new(label).small());
            add(&mut app.auto, ui, bid, b.rect, label);
            if b.clicked() {
                actions.push(action);
            }
        });
    }
    let r = ui.add(egui::TextEdit::singleline(&mut d.link).hint_text(tl!("https:// link to the .zip, for a QR code")).desired_width(w - 10.0).char_limit(2048));
    add(&mut app.auto, ui, "templates.share.link", r.rect, tl!("https:// link to the .zip, for a QR code"));
    let link = d.link.trim().to_string();
    if !link.is_empty() {
        match model::check_link(&link) {
            Ok(()) => {
                if let Some(tex) = qr_texture(ctx, &link) {
                    let side = (w * 0.5).clamp(96.0, 220.0);
                    let (r, _) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
                    ui.painter().image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), egui::Color32::WHITE);
                    add(&mut app.auto, ui, "templates.share.qr", r, tl!("QR code of the install link"));
                    small(ui, &t, tl!("Scan to download; open the file with Templates ▸ Install."));
                }
            }
            Err(e) => small(ui, &t, &e),
        }
    }
}

/// Register widget `id` by the part of `r` the scroll area shows.
fn add(auto: &mut crate::automation::Registry, ui: &egui::Ui, id: &str, r: Rect, label: &str) {
    let shown = r.intersect(ui.clip_rect());
    if shown.is_positive() {
        auto.add(id, shown, label);
    }
}

fn small(ui: &mut egui::Ui, t: &crate::theme::Tokens, text: &str) {
    ui.label(egui::RichText::new(text).color(t.text_dim).size(11.0));
}

/// A thumbnail texture for `id` in `variant`, rendering at most `budget` new ones this frame.
fn thumb(session: &filmcraft_engine::Session, ctx: &egui::Context, id: &str, variant: &str, budget: &mut usize) -> Option<egui::TextureHandle> {
    let key = format!("{id}|{variant}");
    let have = ctx.data(|d| d.get_temp::<Textures>(tex_id())).unwrap_or_default();
    if let Some(t) = have.thumbs.get(&key) {
        return Some(t.clone());
    }
    if have.failed.contains_key(&key) || *budget == 0 {
        return None;
    }
    *budget -= 1;
    // (the texture is made outside `data_mut`, which holds the context's lock)
    match model::thumbnail(session, id, variant) {
        Ok(f) => {
            let img = egui::ColorImage::from_rgba_unmultiplied([f.width as usize, f.height as usize], &f.rgba);
            let h = ctx.load_texture(format!("template-thumb-{key}"), img, egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.get_temp_mut_or_default::<Textures>(tex_id()).thumbs.insert(key, h.clone()));
            Some(h)
        }
        Err(e) => {
            ctx.data_mut(|d| d.get_temp_mut_or_default::<Textures>(tex_id()).failed.insert(key, e));
            None
        }
    }
}

fn draw_image(ui: &egui::Ui, r: Rect, tex: Option<&egui::TextureHandle>) {
    ui.painter().rect_filled(r, 3.0, egui::Color32::from_rgb(14, 14, 16));
    if let Some(t) = tex {
        let sz = t.size_vec2();
        ui.painter().image(t.id(), crate::panels::monitor::fit(r, sz.x, sz.y), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), egui::Color32::WHITE);
    }
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    ui.painter().rect_filled(rect, 0.0, t.panel_bg);
    let ctx = ui.ctx().clone();
    let mut lib = ctx.data(|d| d.get_temp::<Library>(lib_id())).unwrap_or_default();
    if !lib.is_current() {
        if lib.read {
            // a template was saved or installed: the open one is read anew, and the textures
            // of what changed are drawn anew
            let mut tx = ctx.data(|d| d.get_temp::<Textures>(tex_id())).unwrap_or_default();
            tx.library_changed(&app.session);
            ctx.data_mut(|d| {
                d.insert_temp(tex_id(), tx);
                d.remove::<Selected>(sel_id());
            });
        }
        lib = model::read_library(&app.session);
        ctx.data_mut(|d| d.insert_temp(lib_id(), lib.clone()));
    }
    poll_install(app, &ctx);
    let mut actions: Vec<Action> = Vec::new();
    let mut budget = THUMBS_PER_FRAME;
    let mut missing = false;
    let body = Rect::from_min_max(pos2(rect.min.x + PAD, rect.min.y + 8.0), pos2(rect.max.x - PAD, rect.max.y - FOOTER_H));
    if app.ui.templates.save.is_some() {
        save_form(app, ui, rect, body, &mut actions);
        for a in actions {
            run(app, &ctx, a);
        }
        return;
    }
    match app.ui.templates.selected.clone() {
        None => {
            // the filters
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).id_salt("templates-grid"));
            let ui = &mut child;
            let w = ui.available_width();
            // authoring and sharing: save the open sequence, install a package
            ui.horizontal(|ui| {
                let has_seq = app.session.state.active_sequence.is_some();
                let b = ui.add_enabled(has_seq, egui::Button::new(tl!("Save as Template…")));
                add(&mut app.auto, ui, "templates.saveAs", b.rect, tl!("Save as Template…"));
                if b.on_hover_text(tl!("Make a template of the open sequence: mark its placeholders, choose what travels with it")).clicked() {
                    actions.push(Action::OpenSave);
                }
                let b = ui.button(tl!("Quick Short…"));
                add(&mut app.auto, ui, "templates.quickShort", b.rect, tl!("Quick Short…"));
                if b.on_hover_text(tl!("Let AutoCut pick a template and fill it from your clips")).clicked() {
                    actions.push(Action::QuickShort);
                }
                let d = &mut app.ui.templates;
                let r = ui.add(
                    egui::TextEdit::singleline(&mut d.install)
                        .hint_text(tl!("A .zip package or an https:// link"))
                        .desired_width((w - 220.0).max(60.0))
                        .char_limit(2048),
                );
                add(&mut app.auto, ui, "templates.install.path", r.rect, tl!("A .zip package or an https:// link"));
                let b = ui.add_enabled(d.can_install(), egui::Button::new(tl!("Install")));
                add(&mut app.auto, ui, "templates.install.go", b.rect, tl!("Install"));
                if b.on_hover_text(tl!("Check the package and add it to your templates; nothing in it is run")).clicked() {
                    actions.push(Action::Install);
                }
            });
            ui.horizontal(|ui| {
                let d = &mut app.ui.templates;
                let r = ui.add(egui::TextEdit::singleline(&mut d.query).hint_text(tl!("Search templates")).desired_width((w - 90.0).max(60.0)).char_limit(120));
                add(&mut app.auto, ui, "templates.search", r.rect, tl!("Search templates"));
                let b = ui.small_button(tl!("Refresh"));
                add(&mut app.auto, ui, "templates.refresh", b.rect, tl!("Refresh"));
                if b.on_hover_text(tl!("Read the template folder again")).clicked() {
                    actions.push(Action::Refresh);
                }
            });
            ui.horizontal_wrapped(|ui| {
                let d = &mut app.ui.templates;
                let label = crate::i18n::t(ASPECTS.iter().find(|(v, _)| *v == d.aspect).map_or("Any layout", |(_, l)| l)).to_string();
                let cb = egui::ComboBox::from_id_salt("templates-aspect").selected_text(label).width(110.0).show_ui(ui, |ui| {
                    for (v, l) in ASPECTS {
                        let l = crate::i18n::t(l);
                        let r = ui.selectable_label(d.aspect == v, l);
                        app.auto.add(&format!("templates.aspect.{}", if v.is_empty() { "any" } else { v }), r.rect, l);
                        if r.clicked() {
                            d.aspect = v.to_string();
                        }
                    }
                });
                add(&mut app.auto, ui, "templates.aspect", cb.response.rect, tl!("Layout"));
                let cats = lib.categories();
                let label = if d.category.is_empty() { tl!("All categories").to_string() } else { d.category.clone() };
                let cb = egui::ComboBox::from_id_salt("templates-category").selected_text(label).width(130.0).show_ui(ui, |ui| {
                    let r = ui.selectable_label(d.category.is_empty(), tl!("All categories"));
                    app.auto.add("templates.category.all", r.rect, tl!("All categories"));
                    if r.clicked() {
                        d.category.clear();
                    }
                    for c in &cats {
                        let r = ui.selectable_label(d.category == *c, c);
                        app.auto.add(&format!("templates.category.{c}"), r.rect, c);
                        if r.clicked() {
                            d.category = c.clone();
                        }
                    }
                });
                add(&mut app.auto, ui, "templates.category", cb.response.rect, tl!("Category"));
                let label = crate::i18n::t(SLOT_COUNTS.iter().find(|(v, ..)| *v == d.slots).map_or("Any number of clips", |(_, l, ..)| l)).to_string();
                let cb = egui::ComboBox::from_id_salt("templates-slots").selected_text(label).width(150.0).show_ui(ui, |ui| {
                    for (v, l, ..) in SLOT_COUNTS {
                        let l = crate::i18n::t(l);
                        let r = ui.selectable_label(d.slots == v, l);
                        app.auto.add(&format!("templates.slotCount.{}", if v.is_empty() { "any" } else { v }), r.rect, l);
                        if r.clicked() {
                            d.slots = v.to_string();
                        }
                    }
                });
                add(&mut app.auto, ui, "templates.slotCount", cb.response.rect, tl!("Media slots"));
            });
            let shown = model::filtered(&lib.cards, &app.ui.templates);
            let what = match (shown.len(), lib.invalid) {
                (n, 0) => tlf!("{n} of {total} templates", n, total = lib.cards.len()),
                (n, bad) => tlf!("{n} of {total} templates ({bad} in the folder could not be read: template.list says why)", n, total = lib.cards.len(), bad),
            };
            small(ui, &t, &what);
            ui.add_space(4.0);
            let cards: Vec<Card> = shown.into_iter().cloned().collect();
            egui::ScrollArea::vertical().id_salt("templates-cards").auto_shrink([false, false]).show(ui, |ui| {
                let w = ui.available_width();
                let cols = (((w + 8.0) / (CARD_W + 8.0)).floor() as usize).max(1);
                let rows = cards.len().div_ceil(cols);
                let (area, _) = ui.allocate_exact_size(vec2(w, rows as f32 * (CARD_H + 8.0)), Sense::hover());
                for (k, c) in cards.iter().enumerate() {
                    let (col, row) = (k % cols, k / cols);
                    let r = Rect::from_min_size(pos2(area.min.x + col as f32 * (CARD_W + 8.0), area.min.y + row as f32 * (CARD_H + 8.0)), vec2(CARD_W, CARD_H));
                    if !ui.is_rect_visible(r) {
                        continue;
                    }
                    let variant = model::card_variant(c, &app.ui.templates);
                    let tex = thumb(&app.session, &ctx, &c.id, &variant, &mut budget);
                    missing |= tex.is_none();
                    let resp = ui.interact(r, egui::Id::new(("template-card", &c.id)), Sense::click());
                    let fill = if resp.hovered() { t.hover } else { t.field_bg };
                    ui.painter().rect_filled(r, 5.0, fill);
                    draw_image(ui, Rect::from_min_size(r.min + vec2(6.0, 6.0), vec2(CARD_W - 12.0, THUMB_H - 6.0)), tex.as_ref());
                    let name_at = pos2(r.min.x + 8.0, r.min.y + THUMB_H + 6.0);
                    ui.painter().text(name_at, egui::Align2::LEFT_TOP, &c.name, egui::FontId::proportional(12.5), t.text);
                    let mut line = format!("{:.0} s · {} · {}", c.seconds, tlf!("{n} clips", n = c.media_count), c.aspects.join(" "));
                    if c.captions {
                        line.push_str(" · CC");
                    }
                    ui.painter().text(name_at + vec2(0.0, 18.0), egui::Align2::LEFT_TOP, line, egui::FontId::proportional(10.5), t.text_dim);
                    let tag = if c.user { format!("{} · {}", c.category, tl!("yours")) } else { c.category.clone() };
                    ui.painter().text(name_at + vec2(0.0, 32.0), egui::Align2::LEFT_TOP, tag, egui::FontId::proportional(10.0), t.text_faint);
                    add(&mut app.auto, ui, &format!("templates.card.{}", c.id), r, &c.name);
                    if resp.on_hover_text(&c.description).clicked() {
                        actions.push(Action::Select(c.id.clone()));
                    }
                }
            });
        }
        Some(id) => {
            // the template, read once while it is open (a user template is a folder on disk)
            let cached = ctx.data(|d| d.get_temp::<Selected>(sel_id())).filter(|s| s.id == id);
            let entry = match cached {
                Some(s) => s.entry,
                None => match model::find(&app.session, &id) {
                    Ok(e) => {
                        let e = Arc::new(e);
                        ctx.data_mut(|d| d.insert_temp(sel_id(), Selected { id: id.clone(), entry: e.clone() }));
                        e
                    }
                    Err(_) => {
                        small(ui, &t, &tlf!("The template {id} is gone", id));
                        app.ui.templates.back();
                        return;
                    }
                },
            };
            let m = entry.package.manifest.clone();
            if m.variant(Some(&app.ui.templates.variant)).is_none() {
                app.ui.templates.variant = m.default_variant.clone();
            }
            let variant = app.ui.templates.variant.clone();
            let tex = thumb(&app.session, &ctx, &m.id, &variant, &mut budget);
            missing |= tex.is_none();
            let all = model::candidates(&app.session);
            let placeholders = model::placeholders(&entry);
            let preview_key = model::preview_key(&m.id, &variant, &app.ui.templates.fills);
            let textures = ctx.data(|d| d.get_temp::<Textures>(tex_id())).unwrap_or_default();
            let preview: Vec<(egui::TextureHandle, f64)> = if textures.preview_key == preview_key { textures.preview.clone() } else { Vec::new() };
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).id_salt("templates-detail"));
            let ui = &mut child;
            egui::ScrollArea::vertical().id_salt("templates-detail-scroll").auto_shrink([false, false]).show(ui, |ui| {
                ui.set_max_width(ui.available_width() - 6.0);
                let w = ui.available_width();
                ui.horizontal(|ui| {
                    let b = ui.small_button(tl!("‹ All templates"));
                    add(&mut app.auto, ui, "templates.back", b.rect, tl!("All templates"));
                    if b.clicked() {
                        actions.push(Action::Back);
                    }
                    ui.label(egui::RichText::new(&m.name).color(t.text).size(14.0).strong());
                });
                small(ui, &t, &format!("{} · {:.1} s · {}", m.category, m.duration.seconds(), m.description));
                ui.add_space(6.0);
                // the layout and its thumbnail
                ui.horizontal(|ui| {
                    let d = &mut app.ui.templates;
                    let current = m.variant(Some(&d.variant)).map_or(d.variant.clone(), |v| format!("{} ({}×{})", v.name, v.width, v.height));
                    let cb = egui::ComboBox::from_id_salt("templates-variant").selected_text(current).width((w - 20.0).min(320.0)).show_ui(ui, |ui| {
                        for v in &m.variants {
                            let r = ui.selectable_label(d.variant == v.id, format!("{} ({}×{})", v.name, v.width, v.height));
                            app.auto.add(&format!("templates.variant.{}", v.id), r.rect, &v.name);
                            if r.clicked() {
                                d.variant = v.id.clone();
                            }
                        }
                    });
                    add(&mut app.auto, ui, "templates.variant", cb.response.rect, tl!("Layout"));
                });
                let th = (w * 0.5).clamp(90.0, 220.0);
                let (r, _) = ui.allocate_exact_size(vec2(w, th), Sense::hover());
                draw_image(ui, r, tex.as_ref());
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    let d = &mut app.ui.templates;
                    let c = ui.checkbox(&mut d.google_photos, tl!("Only Google Photos picks"));
                    add(&mut app.auto, ui, "templates.googlePhotos", c.rect, tl!("Only Google Photos picks"));
                    let b = ui.button(tl!("Auto-fill from the bin"));
                    add(&mut app.auto, ui, "templates.autofill", b.rect, tl!("Auto-fill from the bin"));
                    if b.clicked() {
                        actions.push(Action::AutoFill);
                    }
                    let b = ui.small_button(tl!("Clear"));
                    add(&mut app.auto, ui, "templates.clear", b.rect, tl!("Clear"));
                    if b.clicked() {
                        actions.push(Action::Clear);
                    }
                });
                // the slots
                let mut slots: Vec<_> = m.slots.iter().collect();
                slots.sort_by_key(|s| s.order);
                for s in slots {
                    ui.add_space(6.0);
                    egui::Frame::new().fill(t.field_bg).stroke(egui::Stroke::new(1.0, t.field_border)).corner_radius(4.0).inner_margin(6.0).show(ui, |ui| {
                        ui.set_width(w - 14.0);
                        let d = &mut app.ui.templates;
                        let values = d.fills.entry(s.id.clone()).or_default();
                        let need = if s.min_count > 0 { tlf!("needs {n}", n = s.min_count) } else { tl!("optional").into() };
                        let head = match s.kind {
                            SlotKind::Text | SlotKind::Captions => s.name.clone(),
                            _ => format!("{} · {}", s.name, tlf!("{n} of {total} ({need})", n = values.len(), total = s.count, need)),
                        };
                        ui.label(egui::RichText::new(head).color(t.text).size(12.0).strong());
                        if !s.prompt.is_empty() {
                            small(ui, &t, &s.prompt);
                        }
                        match s.kind {
                            SlotKind::Text => {
                                // start from the template's own text
                                let own = placeholders.get(&s.id).cloned().unwrap_or_default();
                                model::fit_text_values(values, s.count as usize, &own);
                                let max = model::text_limit(s);
                                for (i, v) in values.iter_mut().enumerate() {
                                    let mut text = v.as_str().unwrap_or("").to_string();
                                    let r = ui.add(
                                        egui::TextEdit::singleline(&mut text).hint_text(tl!("the template's own text")).desired_width(w - 30.0).char_limit(max),
                                    );
                                    add(&mut app.auto, ui, &format!("templates.slot.{}.text.{i}", s.id), r.rect, &s.name);
                                    *v = json!(text);
                                }
                            }
                            SlotKind::Captions => {
                                let from: Vec<String> =
                                    s.captions.iter().flat_map(|c| c.source.iter()).filter_map(|x| m.slot(x).map(|sl| sl.name.clone())).collect();
                                let and = format!(" {} ", tl!("and"));
                                small(
                                    ui,
                                    &t,
                                    &tlf!("Transcribed from {slots} when you build (needs a speech model: Transcribe…)", slots = from.join(and.as_str())),
                                );
                            }
                            _ => {
                                let mut remove = None;
                                for (i, v) in values.iter().enumerate() {
                                    let name = v.as_u64().and_then(|n| all.iter().find(|c| c.item.0 == n)).map_or_else(|| v.to_string(), |c| c.name.clone());
                                    ui.horizontal(|ui| {
                                        ui.label(egui::RichText::new(format!("{}. {name}", i + 1)).color(t.text).size(11.5));
                                        let b = ui.small_button("✕");
                                        add(&mut app.auto, ui, &format!("templates.slot.{}.{i}.remove", s.id), b.rect, tl!("Remove"));
                                        if b.clicked() {
                                            remove = Some(i);
                                        }
                                    });
                                }
                                if let Some(i) = remove {
                                    values.remove(i);
                                }
                                if values.len() < s.count as usize {
                                    let choices = model::offer(&all, s.kind, d.google_photos);
                                    let label = if choices.is_empty() { tl!("Nothing in the project fits") } else { tl!("Add from the project…") };
                                    let cb = egui::ComboBox::from_id_salt(("templates-add", &s.id)).selected_text(label).width((w - 30.0).min(320.0)).show_ui(
                                        ui,
                                        |ui| {
                                            for c in &choices {
                                                let text = format!("{}{} ({})", if c.google_photos { "Google Photos · " } else { "" }, c.name, c.kind);
                                                let r = ui.selectable_label(false, text);
                                                app.auto.add(&format!("templates.slot.{}.option.{}", s.id, c.item.0), r.rect, &c.name);
                                                if r.clicked() {
                                                    values.push(json!(c.item.0));
                                                }
                                            }
                                        },
                                    );
                                    add(&mut app.auto, ui, &format!("templates.slot.{}.add", s.id), cb.response.rect, tl!("Add from the project"));
                                }
                                if s.kind == SlotKind::Music && values.is_empty() {
                                    let what = match &s.default {
                                        Some(filmcraft_templates::SlotDefault::Generate { mood, bpm, .. }) => {
                                            tlf!("Empty: a {mood} bed at {bpm} bpm is generated", mood, bpm = format!("{bpm:.0}"))
                                        }
                                        _ => tl!("Empty: the template's placeholder stays").into(),
                                    };
                                    small(ui, &t, &what);
                                }
                            }
                        }
                    });
                }
                ui.add_space(8.0);
                let d = &mut app.ui.templates;
                let r = ui.add(egui::TextEdit::singleline(&mut d.name).hint_text(format!("{} ({})", m.name, d.variant)).desired_width(w).char_limit(200));
                add(&mut app.auto, ui, "templates.name", r.rect, tl!("Sequence name"));
                // the preview filmstrip
                if !preview.is_empty() {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(tl!("Preview")).color(t.text).size(12.0).strong());
                    let n = preview.len().max(1) as f32;
                    let fw = ((w - 4.0 * (n - 1.0)) / n).max(20.0);
                    let aspect = m.variant(Some(&d.variant)).map_or(16.0 / 9.0, |v| f64::from(v.width) / f64::from(v.height.max(1))) as f32;
                    let fh = (fw / aspect).clamp(20.0, 220.0);
                    let (strip, _) = ui.allocate_exact_size(vec2(w, fh), Sense::hover());
                    for (k, (tx, secs)) in preview.iter().enumerate() {
                        let r = Rect::from_min_size(pos2(strip.min.x + k as f32 * (fw + 4.0), strip.min.y), vec2(fw, fh));
                        draw_image(ui, r, Some(tx));
                        add(&mut app.auto, ui, &format!("templates.previewFrame.{k}"), r, &format!("{secs:.1} s"));
                    }
                }
                if d.built.is_some() {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        small(ui, &t, tl!("Built: it is open in the Timeline to tweak."));
                        let b = ui.small_button(tl!("Show the Timeline"));
                        add(&mut app.auto, ui, "templates.openTimeline", b.rect, tl!("Show the Timeline"));
                        if b.clicked() {
                            actions.push(Action::OpenTimeline);
                        }
                    });
                }
                share_section(app, ui, &ctx, w, &mut actions);
            });
            // footer: Preview | Build
            let fy = rect.max.y - FOOTER_H + 8.0;
            let half = (rect.width() - PAD * 2.0 - 8.0) / 2.0;
            for (k, (bid, text)) in [("templates.preview", tl!("Preview")), ("templates.build", tl!("Build"))].into_iter().enumerate() {
                let r = Rect::from_min_size(pos2(rect.min.x + PAD + k as f32 * (half + 8.0), fy), vec2(half, 28.0));
                let primary = k == 1;
                let b = ui.put(
                    r,
                    egui::Button::new(egui::RichText::new(text).strong().color(if primary { egui::Color32::WHITE } else { t.text })).fill(if primary {
                        t.accent
                    } else {
                        t.field_bg
                    }),
                );
                app.auto.add(bid, r, text);
                if b.clicked() {
                    actions.push(if primary { Action::Build } else { Action::Preview });
                }
            }
        }
    }
    if missing {
        ctx.request_repaint();
    }
    for a in actions {
        run(app, &ctx, a);
    }
}

fn run(app: &mut FilmcraftApp, ctx: &egui::Context, a: Action) {
    match a {
        Action::QuickShort => {
            if let Err(e) = crate::panels::quick_short::open(app) {
                app.ui.status = e;
            }
        }
        Action::Refresh => {
            ctx.data_mut(|d| {
                d.remove::<Library>(lib_id());
                d.remove::<Textures>(tex_id());
                d.remove::<Selected>(sel_id());
            });
        }
        Action::Select(id) => model::select(&app.session, &mut app.ui.templates, id),
        Action::Back => app.ui.templates.back(),
        Action::Clear => app.ui.templates.clear_fills(),
        Action::AutoFill => {
            if let Some(status) = model::autofill_selected(&app.session, &mut app.ui.templates) {
                app.ui.status = status;
            }
        }
        Action::Preview => match model::preview(&app.session, &app.ui.templates) {
            None => {}
            Some(Ok(p)) => {
                let list: Vec<(egui::TextureHandle, f64)> = p
                    .frames
                    .iter()
                    .enumerate()
                    .map(|(k, f)| {
                        let img = egui::ColorImage::from_rgba_unmultiplied([f.width as usize, f.height as usize], &f.rgba);
                        (ctx.load_texture(format!("template-preview-{k}"), img, egui::TextureOptions::LINEAR), f.at.seconds())
                    })
                    .collect();
                ctx.data_mut(|d| {
                    let tx = d.get_temp_mut_or_default::<Textures>(tex_id());
                    tx.preview_key = p.key;
                    tx.preview = list;
                    tx.preview_of = Some((p.id, p.package));
                });
                app.ui.status = p.status;
            }
            Some(Err(status)) => app.ui.status = status,
        },
        Action::Build => match model::build(&mut app.session, &mut app.ui.templates) {
            None => {}
            Some(Ok(status)) => {
                app.ui.status = status;
                app.show_panel(PanelKind::Timeline);
            }
            Some(Err(status)) => app.ui.status = status,
        },
        Action::OpenTimeline => app.show_panel(PanelKind::Timeline),
        Action::OpenSave => model::start_save(&app.session, &mut app.ui.templates),
        Action::CancelSave => app.ui.templates.cancel_save(),
        Action::Mark(kind) => {
            let slot = app.ui.templates.save.as_ref().map(|s| s.slot.clone()).unwrap_or_default();
            app.ui.status = model::mark(&mut app.session, kind, &slot);
        }
        Action::Save => {
            if let Some(status) = model::save(&mut app.session, &mut app.ui.templates) {
                app.ui.status = status;
            }
        }
        Action::Install => app.ui.status = model::install(&mut app.session, &mut app.ui.templates),
        Action::Export | Action::ExportOtio => {
            if let Some(status) = model::export(&mut app.session, &app.ui.templates, matches!(a, Action::ExportOtio)) {
                app.ui.status = status;
            }
        }
    }
}
