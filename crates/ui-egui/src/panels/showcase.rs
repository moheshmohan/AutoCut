//! Showcase panel: review an AutoCut showcase ("every robot I've filmed, in order") before it is
//! built. "Analyze…" finds every clip that shows a subject (filmed since a date, or as a request
//! in words; of the whole project, or only the clips of a Google Photos album) and writes a plan; the entries are listed in date order, each with a thumbnail, its
//! label, description and the line the narrator says, a switch to leave it out, "Merge with
//! previous" (the same robot again) and its shots (each plays in the Source monitor; a photo says
//! so, and its move). Title,
//! voice (cloned voices included), mood, intro and outro are the plan's too. "Write script" has
//! the script model write the words again for the entries as reviewed; "Build" and "Build and
//! export" make the sequence (and the export, optionally uploaded to Google Photos).
//!
//! This file only draws: the draft, the `autocut.*` commands the buttons run and the job the
//! panel follows are the model's ([`crate::models::showcase`]).
//!
//! Every action is an `autocut.*` engine command running as a background job (progress and
//! Cancel here, in the Progress panel and in `jobs.list`), so the panel, the CLI, the control
//! channel and MCP agents share one path; a job started elsewhere (an agent, the AutoCut prompt
//! "make a video of every robot since 2020") brings the panel forward and its plan loads here.
//!
//! Automation ids: `showcase.analyzeOpen`, `showcase.subject`, `showcase.since`, `showcase.prompt`,
//! `showcase.album`, `showcase.analyze`, `showcase.analyzeCancel`, `showcase.cancel`, `showcase.title`,
//! `showcase.voice`, `showcase.mood`, `showcase.intro`, `showcase.outro`,
//! `showcase.entry.<i>.include`, `.thumb`, `.label`, `.description`, `.line`, `.merge`, `.shots`,
//! `.shot.<k>`, `showcase.exportPath`, `showcase.upload`, `showcase.writeScript`,
//! `showcase.build`, `showcase.buildExport`; for shorts (`autocut.shorts` on the active
//! sequence: its best passages reframed to a vertical shape, captioned) `showcase.shortsOpen`,
//! `showcase.shortsCount`, `showcase.shortsAspect`, `showcase.shortsExport`, `showcase.shorts`.
//! The look and the branded outro (`look` in the draft; the plan's `style`, `timeline`,
//! `loudness`, `embedCaptions` and `outro`): `showcase.lookOpen`, `showcase.style`,
//! `showcase.timeline`, `showcase.loudness`, `showcase.embedCaptions`, `showcase.outroOn`,
//! `showcase.outroLogo`, `showcase.outroLogoBrowse`, `showcase.outroChannel`, `showcase.outroHandle`,
//! `showcase.outroTagline`, `showcase.outroCta`, `showcase.outroCtaDone`, `showcase.outroTerminal`,
//! `showcase.outroSeconds`, `showcase.outroBackground`.
//! The draft is UI state: `ui.set {showcase: {...}}`
//! patches it, with `entries` a list (replaced) or `{"<index>": {...}}` (those entries patched).

use egui::{Rect, Sense, pos2, vec2};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::models::showcase::{self as model, Action, Heading, LOUDNESS, LookDraft, MAX_LABEL, MAX_OUTRO_TEXT, MAX_TEXT, MOODS, SHORT_ASPECTS, STYLES, Then};

const PAD: f32 = 14.0;
const FOOTER_H: f32 = 84.0;
/// Thumbnails asked for per frame (the frame cache decodes them in the background).
const THUMBS_PER_FRAME: usize = 64;

/// Apply `ui.set {showcase: patch}` ([`model::patch_draft`]).
pub fn patch(app: &mut FilmcraftApp, patch: &Value) -> Result<(), String> {
    app.ui.showcase = model::patch_draft(&app.ui.showcase, patch)?;
    Ok(())
}

/// Every frame, also when the panel is hidden: wake the UI when a job sends the session a
/// command, load a new plan into the draft, bring the panel forward for a new showcase job and
/// report how it ended ([`model::poll`]).
pub fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if !app.session.autocut.port.has_waker() {
        let c = ctx.clone();
        app.session.set_port_waker(std::sync::Arc::new(move || c.request_repaint()));
    }
    let polled = model::poll(&app.session, &mut app.ui.showcase);
    if polled.show_panel {
        app.show_panel(PanelKind::Showcase);
    }
    if polled.running {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    if let Some(status) = polled.status {
        app.ui.status = status;
    }
}

/// "Make a Showcase…" from the menu: the panel with the Analyze form open.
pub fn open(app: &mut FilmcraftApp) -> Result<Value, String> {
    model::open(&app.session, &mut app.ui.showcase)?;
    app.show_panel(PanelKind::Showcase);
    Ok(json!({"panel": "Showcase"}))
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    ui.painter().rect_filled(rect, 0.0, t.panel_bg);
    let ctx = ui.ctx().clone();
    let job = model::job_view(&app.session);
    let busy = job.as_ref().is_some_and(|j| j.running);
    let available = model::available(&app.session);
    let has_report = model::has_report(&app.session);
    // thumbnails first (the frame cache needs the app), the first shot's best moment
    let thumbs: Vec<Option<(egui::TextureId, egui::Vec2)>> = (0..app.ui.showcase.entries.len().min(THUMBS_PER_FRAME * 8))
        .map(|i| {
            let first = app.ui.showcase.entries.get(i).and_then(model::DraftEntry::first_shot);
            first.and_then(|s| app.thumbnail(&ctx, filmcraft_project::ItemId(s.item), filmcraft_time::Tick::from_seconds_f64(s.best), 128))
        })
        .collect();
    let voices = model::voices();
    let mut actions: Vec<Action> = Vec::new();
    let auto = &mut app.auto;
    let d = &mut app.ui.showcase;

    let body = Rect::from_min_max(pos2(rect.min.x + PAD, rect.min.y + 8.0), pos2(rect.max.x - PAD, rect.max.y - FOOTER_H));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).id_salt("showcase-body"));
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut child, |ui| {
        ui.set_max_width(ui.available_width() - 6.0);
        let w = ui.available_width();
        // what is here, and the Analyze… form
        ui.horizontal(|ui| {
            let (n, shown) = d.counts();
            let what = if n == 0 { tl!("No showcase planned yet").to_string() } else { tlf!("{n} entries, {shown} in the video", n, shown) };
            ui.label(egui::RichText::new(what).color(t.text_dim).size(11.5));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let b = ui.add_enabled(!busy, egui::Button::new(tl!("Analyze…")));
                add(auto, ui, "showcase.analyzeOpen", b.rect, tl!("Analyze…"));
                if b.clicked() {
                    d.analyze_open = !d.analyze_open;
                }
            });
        });
        if let Err(why) = &available {
            ui.label(egui::RichText::new(why).color(t.text_faint).size(11.0));
        }
        if d.analyze_open && !busy {
            ui.add_space(6.0);
            egui::Frame::new().fill(t.field_bg).stroke(egui::Stroke::new(1.0, t.field_border)).corner_radius(4.0).inner_margin(8.0).show(ui, |ui| {
                ui.set_width(w - 18.0);
                let fw = w - 18.0;
                label(ui, &t, tl!("Find every clip that shows"));
                let r = ui.add(egui::TextEdit::singleline(&mut d.subject).hint_text(tl!("robot")).desired_width(fw).char_limit(80));
                add(auto, ui, "showcase.subject", r.rect, tl!("Subject"));
                label(ui, &t, tl!("Filmed since (optional)"));
                let r = ui.add(egui::TextEdit::singleline(&mut d.since).hint_text(tl!("2020 or 2020-06-15")).desired_width(fw).char_limit(10));
                add(auto, ui, "showcase.since", r.rect, tl!("Filmed since"));
                label(ui, &t, tl!("Or describe the video"));
                let r =
                    ui.add(egui::TextEdit::singleline(&mut d.prompt).hint_text(tl!("make a video of every robot since 2020")).desired_width(fw).char_limit(400));
                add(auto, ui, "showcase.prompt", r.rect, tl!("Describe the video"));
                label(ui, &t, tl!("From a Google Photos album (optional)"));
                let r = ui.add(egui::TextEdit::singleline(&mut d.album).hint_text(tl!("the album's exact title")).desired_width(fw).char_limit(500));
                add(auto, ui, "showcase.album", r.rect, tl!("Google Photos album"));
                ui.label(
                    egui::RichText::new(tl!(
                        "A vision model looks at every video clip, then the clips are grouped into entries and a voice-over is written. Nothing is built until you choose Build."
                    ))
                    .color(t.text_dim)
                    .size(11.0),
                );
                ui.horizontal(|ui| {
                    let ready = d.can_analyze(available.is_ok());
                    let b = ui.add_enabled(ready, egui::Button::new(egui::RichText::new(tl!("Analyze")).strong()));
                    add(auto, ui, "showcase.analyze", b.rect, tl!("Analyze"));
                    if b.clicked() {
                        actions.push(Action::Analyze);
                    }
                    let c = ui.button(tl!("Cancel"));
                    add(auto, ui, "showcase.analyzeCancel", c.rect, tl!("Cancel"));
                    if c.clicked() {
                        d.analyze_open = false;
                    }
                });
            });
        }
        // long video → shorts, from the active sequence
        ui.add_space(6.0);
        let toggle_text = if d.shorts_open { format!("{} ▾", tl!("Shorts")) } else { tl!("Make shorts from this sequence…").to_string() };
        let toggle = ui.add_enabled(!busy, egui::Button::new(toggle_text).small());
        add(auto, ui, "showcase.shortsOpen", toggle.rect, tl!("Make shorts"));
        if toggle.clicked() {
            d.shorts_open = !d.shorts_open;
        }
        if d.shorts_open && !busy {
            egui::Frame::new().fill(t.field_bg).stroke(egui::Stroke::new(1.0, t.field_border)).corner_radius(4.0).inner_margin(8.0).show(ui, |ui| {
                ui.set_width(w - 18.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(tl!("Shorts")).color(t.text).size(12.0));
                    let r = ui.add(egui::DragValue::new(&mut d.shorts_count).range(1..=20));
                    add(auto, ui, "showcase.shortsCount", r.rect, tl!("How many shorts"));
                    let cb = egui::ComboBox::from_id_salt("showcase-shorts-aspect").selected_text(d.shorts_aspect.clone()).show_ui(ui, |ui| {
                        for a in SHORT_ASPECTS {
                            if ui.selectable_label(d.shorts_aspect == a, a).clicked() {
                                d.shorts_aspect = a.to_string();
                            }
                        }
                    });
                    add(auto, ui, "showcase.shortsAspect", cb.response.rect, tl!("Shape"));
                });
                let r = ui.add(egui::TextEdit::singleline(&mut d.shorts_export).hint_text(tl!("Export folder (optional)")).desired_width(w - 18.0).char_limit(4096));
                add(auto, ui, "showcase.shortsExport", r.rect, tl!("Export folder"));
                let about = tl!("The transcript's best passages, on whole sentences, each a new sequence reframed to follow the speaker, with big captions.");
                ui.label(egui::RichText::new(about).color(t.text_dim).size(11.0));
                let b = ui.add_enabled(available.is_ok(), egui::Button::new(egui::RichText::new(tl!("Make shorts")).strong()));
                add(auto, ui, "showcase.shorts", b.rect, tl!("Make shorts"));
                if b.clicked() {
                    actions.push(Action::Shorts);
                }
            });
        }
        // the running (or last failed) job
        if let Some(j) = job.as_ref().filter(|j| j.running || j.error.is_some()) {
            ui.add_space(6.0);
            egui::Frame::new().fill(t.field_bg).stroke(egui::Stroke::new(1.0, t.field_border)).corner_radius(4.0).inner_margin(8.0).show(ui, |ui| {
                ui.set_width(w - 18.0);
                let text = j.error.clone().unwrap_or_else(|| j.status.clone());
                ui.horizontal_wrapped(|ui| {
                    if j.running {
                        ui.spinner();
                    }
                    ui.label(egui::RichText::new(text).color(if j.error.is_some() { t.hot_text } else { t.text }).size(11.5));
                });
                if j.running {
                    // counts once the job knows them (clips analysed, entries built)
                    if j.fraction > 0.0 {
                        ui.add(egui::ProgressBar::new(j.fraction).desired_width(w - 18.0).fill(t.accent).show_percentage());
                    }
                    let b = ui.small_button(tl!("Cancel"));
                    add(auto, ui, "showcase.cancel", b.rect, tl!("Cancel"));
                    if b.clicked() {
                        actions.push(Action::Cancel(j.id));
                    }
                }
            });
        }
        ui.add_space(10.0);
        label(ui, &t, tl!("Title"));
        let r = ui.add(egui::TextEdit::singleline(&mut d.title).hint_text(tl!("Every Robot I've Filmed")).desired_width(w).char_limit(200));
        add(auto, ui, "showcase.title", r.rect, tl!("Title"));
        ui.add_space(6.0);
        ui.columns(2, |cols| {
            if let [left, right] = cols {
                label(left, &t, tl!("Voice"));
                let name = voices.iter().find(|(id, _)| *id == d.voice).map_or_else(|| d.voice.clone(), |(_, n)| n.clone());
                let cb = egui::ComboBox::from_id_salt("showcase-voice").selected_text(name).width(left.available_width()).show_ui(left, |ui| {
                    for (id, n) in &voices {
                        if ui.selectable_label(d.voice == *id, n).clicked() {
                            d.voice = id.clone();
                        }
                    }
                });
                add(auto, left, "showcase.voice", cb.response.rect, tl!("Voice"));
                label(right, &t, tl!("Mood"));
                let mood = MOODS.iter().find(|(id, _)| *id == d.mood).map_or(d.mood.as_str(), |(_, n)| crate::i18n::t(n)).to_string();
                let cb = egui::ComboBox::from_id_salt("showcase-mood").selected_text(mood).width(right.available_width()).show_ui(right, |ui| {
                    for (id, n) in MOODS {
                        if ui.selectable_label(d.mood == id, crate::i18n::t(n)).clicked() {
                            d.mood = id.to_string();
                        }
                    }
                });
                add(auto, right, "showcase.mood", cb.response.rect, tl!("Mood"));
            }
        });
        // the look, and the channel's own outro
        ui.add_space(6.0);
        let look_text = if d.look.open { format!("{} ▾", tl!("Look and channel outro")) } else { tl!("Look and channel outro…").to_string() };
        let toggle = ui.add(egui::Button::new(look_text).small());
        add(auto, ui, "showcase.lookOpen", toggle.rect, tl!("Look and channel outro"));
        if toggle.clicked() {
            d.look.open = !d.look.open;
        }
        if d.look.open {
            look_form(ui, auto, &t, &mut d.look, w, &mut actions);
        }
        ui.add_space(6.0);
        label(ui, &t, tl!("Intro"));
        let r =
            ui.add(egui::TextEdit::multiline(&mut d.intro).hint_text(tl!("What the narrator says first")).desired_width(w).desired_rows(2).char_limit(MAX_TEXT));
        add(auto, ui, "showcase.intro", r.rect, tl!("Intro"));
        // the entries, oldest first
        let mut number = 0;
        for (i, e) in d.entries.iter_mut().enumerate() {
            ui.add_space(8.0);
            let shown = e.numbered(number);
            if shown {
                number += 1;
            }
            let fill = if e.include { t.field_bg } else { t.panel_bg };
            egui::Frame::new().fill(fill).stroke(egui::Stroke::new(1.0, t.field_border)).corner_radius(4.0).inner_margin(8.0).show(ui, |ui| {
                ui.set_width(w - 18.0);
                let fw = w - 18.0;
                ui.horizontal(|ui| {
                    let c = ui.checkbox(&mut e.include, "");
                    add(auto, ui, &format!("showcase.entry.{i}.include"), c.rect, tl!("Include in the video"));
                    let (tr, resp) = ui.allocate_exact_size(vec2(64.0, 36.0), Sense::click());
                    ui.painter().rect_filled(tr, 2.0, egui::Color32::from_rgb(12, 12, 12));
                    if let Some(Some((tex, sz))) = thumbs.get(i) {
                        ui.painter().image(*tex, crate::panels::monitor::fit(tr, sz.x, sz.y), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), egui::Color32::WHITE);
                    }
                    add(auto, ui, &format!("showcase.entry.{i}.thumb"), tr, tl!("Play in the Source monitor"));
                    if let Some(first) = e.first_shot()
                        && resp.on_hover_text(tl!("Play in the Source monitor")).clicked()
                    {
                        actions.push(Action::Play { item: first.item, seconds: first.best });
                    }
                    ui.vertical(|ui| {
                        let head = match e.heading(number) {
                            Heading::LeftOut => tl!("Left out").to_string(),
                            Heading::With(number) => tlf!("With #{number}", number),
                            Heading::Number(number) => format!("#{number}"),
                        };
                        ui.label(egui::RichText::new(head).color(t.text).size(12.5).strong());
                        ui.label(egui::RichText::new(e.date()).color(t.text_dim).size(11.0));
                    });
                });
                // its name, what it is like, and the words over it
                let field_w = (fw - CAPTION_W - 6.0).max(40.0);
                egui::Grid::new(("showcase-entry", i)).num_columns(2).spacing([6.0, 4.0]).show(ui, |ui| {
                    caption(ui, &t, tl!("Name"));
                    let r = ui.add(egui::TextEdit::singleline(&mut e.label).hint_text(tl!("What it is")).desired_width(field_w).char_limit(MAX_LABEL));
                    add(auto, ui, &format!("showcase.entry.{i}.label"), r.rect, tl!("Label"));
                    ui.end_row();
                    caption(ui, &t, tl!("About"));
                    let r = ui.add(
                        egui::TextEdit::multiline(&mut e.description)
                            .hint_text(tl!("What it looks like and does"))
                            .desired_width(field_w)
                            .desired_rows(1)
                            .char_limit(MAX_TEXT),
                    );
                    add(auto, ui, &format!("showcase.entry.{i}.description"), r.rect, tl!("Description"));
                    ui.end_row();
                    if shown || !e.include {
                        caption(ui, &t, tl!("Says"));
                        let line = egui::TextEdit::multiline(&mut e.line)
                            .hint_text(tl!("What the narrator says"))
                            .desired_width(field_w)
                            .desired_rows(2)
                            .char_limit(MAX_TEXT);
                        let r = ui.add_enabled(e.include, line);
                        add(auto, ui, &format!("showcase.entry.{i}.line"), r.rect, tl!("Narration line"));
                        ui.end_row();
                    }
                });
                let list = e.shots();
                ui.horizontal(|ui| {
                    let m = ui.add_enabled(i > 0, egui::Checkbox::new(&mut e.merge_previous, tl!("Merge with previous")));
                    add(auto, ui, &format!("showcase.entry.{i}.merge"), m.rect, tl!("Merge with previous"));
                    let shots_text = format!("{} {}", if e.open { "▾" } else { "▸" }, tlf!("{n} shot(s)", n = list.len()));
                    let twirl = ui.add(egui::Label::new(egui::RichText::new(shots_text).color(t.text_dim).size(11.5)).sense(Sense::click()));
                    add(auto, ui, &format!("showcase.entry.{i}.shots"), twirl.rect, tl!("Shots"));
                    if twirl.clicked() {
                        e.open = !e.open;
                    }
                });
                if e.open {
                    for (k, shot) in list.into_iter().enumerate() {
                        // a photo: held with a slow pan and zoom (its move, when the plan gives one)
                        let text = match &shot.photo {
                            Some(Some(m)) => tlf!("▶ {name} (photo, {how})", name = shot.name, how = m),
                            Some(None) => tlf!("▶ {name} (photo)", name = shot.name),
                            None => tlf!("▶ {name} at {seconds} s", name = shot.name, seconds = format!("{:.1}", shot.best)),
                        };
                        let b = ui.small_button(text);
                        add(auto, ui, &format!("showcase.entry.{i}.shot.{k}"), b.rect, tl!("Play shot"));
                        if b.clicked() {
                            actions.push(Action::Play { item: shot.item, seconds: shot.best });
                        }
                    }
                }
            });
        }
        ui.add_space(8.0);
        label(ui, &t, tl!("Outro"));
        let r =
            ui.add(egui::TextEdit::multiline(&mut d.outro).hint_text(tl!("What the narrator says last")).desired_width(w).desired_rows(2).char_limit(MAX_TEXT));
        add(auto, ui, "showcase.outro", r.rect, tl!("Outro"));
    });

    // footer: where to export, then Write script | Build | Build and export
    let fx = rect.min.x + PAD;
    let fw = rect.width() - PAD * 2.0;
    let row1 = Rect::from_min_size(pos2(fx, rect.max.y - FOOTER_H + 8.0), vec2(fw, 24.0));
    let mut top = ui.new_child(egui::UiBuilder::new().max_rect(row1).id_salt("showcase-export").layout(egui::Layout::left_to_right(egui::Align::Center)));
    let up = top.checkbox(&mut d.upload, tl!("Upload to Google Photos"));
    app.auto.add("showcase.upload", up.rect, tl!("Upload to Google Photos"));
    let pw = top.available_width();
    let hint = model::default_export_path(&d.title);
    let r = top.add(egui::TextEdit::singleline(&mut d.export_path).hint_text(hint).desired_width(pw).char_limit(4096));
    app.auto.add("showcase.exportPath", r.rect, tl!("Export to"));
    let fy = rect.max.y - FOOTER_H + 44.0;
    let third = (fw - 16.0) / 3.0;
    let can_write = d.can_write_script(available.is_ok(), busy, has_report);
    let can_build = d.can_build(available.is_ok(), busy);
    let can_export = can_build;
    let buttons = [
        ("showcase.writeScript", tl!("Write script"), can_write, Action::WriteScript),
        ("showcase.build", tl!("Build"), can_build, Action::Build { export: false }),
        ("showcase.buildExport", tl!("Build and export"), can_export, Action::Build { export: true }),
    ];
    for (k, (id, text, enabled, action)) in buttons.into_iter().enumerate() {
        let r = Rect::from_min_size(pos2(fx + k as f32 * (third + 8.0), fy), vec2(third, 28.0));
        let primary = k == 2;
        let b = ui.put(
            r,
            egui::Button::new(egui::RichText::new(text).strong().color(match (enabled, primary) {
                (false, _) => t.text_faint,
                (true, true) => egui::Color32::WHITE,
                (true, false) => t.text,
            }))
            .fill(if primary && enabled { t.accent } else { t.field_bg })
            .sense(if enabled { Sense::click() } else { Sense::hover() }),
        );
        app.auto.add(id, r, text);
        if enabled && b.clicked() {
            actions.push(action);
        }
    }

    for a in actions {
        let r = match model::run(&mut app.session, &app.ui.showcase, a) {
            Ok(Then::Status(s)) => Ok(s),
            Ok(Then::PickLogo) => {
                let dialog = crate::native_dialogs::FileDialog::OpenFile {
                    filter: tl!("Image").into(),
                    exts: ["png", "jpg", "jpeg", "webp"].map(String::from).to_vec(),
                };
                app.pick_ui(dialog, |app, paths| {
                    if let Some(p) = paths.into_iter().next() {
                        app.ui.showcase.set_logo(p);
                    }
                });
                Ok(tl!("Choose the channel's logo").to_string())
            }
            Ok(Then::PlaySource) => app.play_source().map(|()| tl!("Playing the shot").to_string()),
            Err(e) => Err(e),
        };
        app.ui.status = r.unwrap_or_else(|e| e);
    }
}

/// The look and the channel outro: theme, timeline, loudness, embedded captions; the outro's
/// logo, words, length and footage.
fn look_form(ui: &mut egui::Ui, auto: &mut crate::automation::Registry, t: &crate::theme::Tokens, l: &mut LookDraft, w: f32, actions: &mut Vec<Action>) {
    egui::Frame::new().fill(t.field_bg).stroke(egui::Stroke::new(1.0, t.field_border)).corner_radius(4.0).inner_margin(8.0).show(ui, |ui| {
        ui.set_width(w - 18.0);
        let fw = w - 18.0;
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(tl!("Style")).color(t.text).size(12.0));
            let shown = STYLES.iter().find(|(id, _)| *id == l.style).map_or(l.style.as_str(), |(_, n)| crate::i18n::t(n)).to_string();
            let cb = egui::ComboBox::from_id_salt("showcase-style").selected_text(shown).show_ui(ui, |ui| {
                for (id, n) in STYLES {
                    if ui.selectable_label(l.style == id, crate::i18n::t(n)).clicked() {
                        l.style = id.to_string();
                    }
                }
            });
            add(auto, ui, "showcase.style", cb.response.rect, tl!("Style"));
            ui.label(egui::RichText::new(tl!("Loudness")).color(t.text).size(12.0));
            let shown = LOUDNESS.iter().find(|(id, _)| *id == l.loudness).map_or(l.loudness.as_str(), |(_, n)| crate::i18n::t(n)).to_string();
            let cb = egui::ComboBox::from_id_salt("showcase-loudness").selected_text(shown).show_ui(ui, |ui| {
                for (id, n) in LOUDNESS {
                    if ui.selectable_label(l.loudness == id, crate::i18n::t(n)).clicked() {
                        l.loudness = id.to_string();
                    }
                }
            });
            add(auto, ui, "showcase.loudness", cb.response.rect, tl!("Loudness"));
        });
        ui.horizontal(|ui| {
            let c = ui.checkbox(&mut l.timeline, tl!("Timeline of the years"));
            add(auto, ui, "showcase.timeline", c.rect, tl!("Timeline"));
            let c = ui.checkbox(&mut l.embed_captions, tl!("Captions in the export"));
            add(auto, ui, "showcase.embedCaptions", c.rect, tl!("Embed captions"));
        });
        ui.add_space(4.0);
        let o = &mut l.outro;
        let c = ui.checkbox(&mut o.on, tl!("Channel outro (logo, subscribe button, end screen)"));
        add(auto, ui, "showcase.outroOn", c.rect, tl!("Channel outro"));
        if !o.on {
            return;
        }
        ui.horizontal(|ui| {
            let b = ui.small_button(tl!("Choose…"));
            add(auto, ui, "showcase.outroLogoBrowse", b.rect, tl!("Choose the logo"));
            if b.clicked() {
                actions.push(Action::PickLogo);
            }
            let r = ui.add(egui::TextEdit::singleline(&mut o.logo).hint_text(tl!("Logo (PNG)")).desired_width(ui.available_width()).char_limit(4096));
            add(auto, ui, "showcase.outroLogo", r.rect, tl!("Logo"));
        });
        let field_w = (fw - 70.0).max(40.0);
        egui::Grid::new("showcase-outro").num_columns(2).spacing([6.0, 4.0]).show(ui, |ui| {
            let mut row = |ui: &mut egui::Ui, name: &str, id: &str, text: &mut String, hint: &str| {
                ui.add_sized([64.0, 18.0], egui::Label::new(egui::RichText::new(name).color(t.text_dim).size(11.0)));
                let r = ui.add(egui::TextEdit::singleline(text).hint_text(hint).desired_width(field_w).char_limit(MAX_OUTRO_TEXT));
                add(auto, ui, id, r.rect, name);
                ui.end_row();
            };
            row(ui, tl!("Channel"), "showcase.outroChannel", &mut o.channel, tl!("the channel's name"));
            row(ui, tl!("Handle"), "showcase.outroHandle", &mut o.handle, tl!("@handle"));
            row(ui, tl!("Tagline"), "showcase.outroTagline", &mut o.tagline, tl!("what the channel is about"));
            row(ui, tl!("Button"), "showcase.outroCta", &mut o.cta, tl!("the subscribe button's words"));
            row(ui, tl!("Clicked"), "showcase.outroCtaDone", &mut o.cta_done, tl!("the button once clicked"));
            row(ui, tl!("Typed"), "showcase.outroTerminal", &mut o.terminal, tl!("> a line typed out"));
            row(ui, tl!("Footage"), "showcase.outroBackground", &mut o.background, tl!("item:from:to, item…"));
        });
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(tl!("Seconds")).color(t.text_dim).size(11.0));
            let r = ui.add(egui::DragValue::new(&mut o.seconds).range(8.0..=30.0).speed(0.1));
            add(auto, ui, "showcase.outroSeconds", r.rect, tl!("Outro length"));
        });
        ui.label(
            egui::RichText::new(tl!(
                "Its last 5–20 s leave the middle clear for YouTube's end screen: a video tile left of centre, the subscribe button right of it."
            ))
            .color(t.text_dim)
            .size(11.0),
        );
    });
}

/// Register widget `id` by the part of `r` the scroll area shows (what a click can reach); one
/// scrolled out of view is not registered, so a click by id can't land on whatever is drawn
/// where it would be.
fn add(auto: &mut crate::automation::Registry, ui: &egui::Ui, id: &str, r: Rect, label: &str) {
    let shown = r.intersect(ui.clip_rect());
    if shown.is_positive() {
        auto.add(id, shown, label);
    }
}

/// Width of an entry's field captions.
const CAPTION_W: f32 = 40.0;

fn caption(ui: &mut egui::Ui, t: &crate::theme::Tokens, text: &str) {
    ui.add_sized([CAPTION_W, 18.0], egui::Label::new(egui::RichText::new(text).color(t.text_dim).size(11.0)));
}

fn label(ui: &mut egui::Ui, t: &crate::theme::Tokens, text: &str) {
    ui.label(egui::RichText::new(text).color(t.text).size(12.5).strong());
    ui.add_space(2.0);
}
