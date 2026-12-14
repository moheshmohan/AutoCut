//! Export mode's Destinations (roadmap B5): the rows of the left column — Media File, YouTube,
//! YouTube Short, Instagram Reel, each with a generic glyph (no platform logo) and its connect
//! state — and, for a platform row, its form in the middle column: the account (Connect), the
//! metadata, the file to publish (the last export unless another is given), the pre-flight
//! checklist (`publish.preflight`: each failure with its fix, and Export a Fixed Copy,
//! `publish.fixCopy`), and Publish (`publish.run`, a job with progress and cancel).
//!
//! This file only draws: the form's state, the commands and the jobs are the model's
//! ([`crate::models::export`]); the state is in `ui.inspect` / `ui.set {"export": {"publish":
//! {…}}}`.
//!
//! Automation ids: `export.destination.<mediaFile|youtube|youtubeShort|instagramReel>` (label
//! "<Label>: <state>"), `export.publish.connect`, `export.publish.channel` (and
//! `….option.<i>`), `export.publish.title`, `export.publish.description`, `export.publish.tags`,
//! `export.publish.privacy`, `export.publish.caption`, `export.publish.captionCount`,
//! `export.publish.shareToFeed`, `export.publish.coverSeconds`, `export.publish.path`,
//! `export.publish.useExport`, `export.publish.check`, `export.publish.summary`,
//! `export.publish.check.<check id>` (label "<status>: <label> — <value>"), `export.publish.fix`,
//! `export.publish.run` (its label is the reason when disabled), `export.publish.status`,
//! `export.publish.open`.

use egui::{Align2, Rect, Sense, pos2, vec2};
use filmcraft_engine::publish::Destination;
use serde_json::Value;

use crate::FilmcraftApp;
use crate::icons::Icon;
use crate::models::export::{self as model, CheckStatus, Connection, JobLine, Tone};
use crate::theme::Tokens;

fn icon(d: Destination) -> Icon {
    match d {
        Destination::MediaFile => Icon::DestFile,
        Destination::Youtube => Icon::DestVideo,
        Destination::YoutubeShort => Icon::DestShort,
        Destination::InstagramReel => Icon::DestCamera,
    }
}

/// The rows, from `top` down the left column; returns where they end.
pub fn rows(app: &mut FilmcraftApp, ui: &egui::Ui, rect: Rect, top: f32) -> f32 {
    let t = app.tokens;
    let mut y = top;
    let mut clicked = None;
    for row in model::rows(&app.session, &app.ui.export.publishing) {
        let d = row.destination;
        let r = Rect::from_min_size(pos2(rect.min.x + 8.0, y), vec2(rect.width() - 16.0, 26.0));
        let resp = ui.interact(r, egui::Id::new(("export-destination", d.id())), Sense::click());
        let p = ui.painter();
        if row.picked {
            p.rect_filled(r, 4.0, t.row_selected);
        } else if resp.hovered() {
            p.rect_filled(r, 4.0, t.hover);
        }
        crate::icons::paint(
            p,
            Rect::from_center_size(pos2(r.min.x + 14.0, r.center().y), vec2(16.0, 16.0)),
            icon(d),
            if row.picked { t.icon_active } else { t.icon },
        );
        p.text(pos2(r.min.x + 28.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::t(d.label()), Tokens::ui(12.5), t.text);
        let word = row.connection.word();
        let col = match row.connection {
            Connection::NotNeeded => t.text_dim,
            Connection::Connected => t.render_green,
            Connection::NotAvailable | Connection::NotConnected => t.text_faint,
        };
        if !word.is_empty() {
            p.text(pos2(r.max.x - 8.0, r.center().y), Align2::RIGHT_CENTER, word, Tokens::ui(11.0), col);
        }
        app.auto.add(&format!("export.destination.{}", d.id()), r, &row.label);
        if resp.clicked() {
            clicked = Some(d);
        }
        y = r.max.y + 2.0;
    }
    if let Some(d) = clicked {
        app.ui.export.publishing.pick(d);
    }
    y
}

/// What the user did in the form this frame (run after the widgets).
enum Click {
    Connect,
    Check,
    Fix,
    Publish,
}

/// A job's line under its button: its status while it runs, else its error.
fn job_line(ui: &mut egui::Ui, t: &Tokens, line: &JobLine) {
    if !line.text.is_empty() {
        ui.label(egui::RichText::new(&line.text).size(11.0).color(if line.running { t.accent } else { t.danger }));
    }
}

/// The form of a platform destination, in the middle column.
pub fn form(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let f = model::form(&app.session, &mut app.ui.export.publishing);
    let d = f.destination;
    let mut click: Option<Click> = None;
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(14.0, 10.0))).id_salt("export-destination-form"));
    egui::ScrollArea::vertical().id_salt("export-destination-scroll").auto_shrink([false, false]).show(&mut child, |ui| {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
            crate::icons::paint(ui.painter(), r, icon(d), t.icon_active);
            ui.label(egui::RichText::new(crate::i18n::t(d.label())).strong().size(14.0));
        });
        ui.add_space(6.0);
        // the account
        ui.horizontal_wrapped(|ui| {
            let r = ui.add(
                egui::Label::new(egui::RichText::new(&f.account).size(11.5).color(if f.ready { t.render_green } else { t.text_dim }))
                    .wrap_mode(egui::TextWrapMode::Wrap),
            );
            app.auto.add("export.publish.account", r.rect, &f.account);
        });
        if let Some(c) = &f.connect {
            let b = ui.add_enabled(c.enabled, egui::Button::new(c.label()));
            let b = if c.why.is_empty() { b } else { b.on_disabled_hover_text(&c.why) };
            app.auto.add_response("export.publish.connect", &b, if c.why.is_empty() { tl!("Connect") } else { &c.why });
            if b.clicked() {
                click = Some(Click::Connect);
            }
            if let Some(line) = &f.connect_line {
                job_line(ui, &t, line);
            }
        }
        ui.add_space(8.0);
        // the metadata
        let session = &app.session;
        let auto = &mut app.auto;
        let form = &mut app.ui.export.publishing.form;
        match d {
            Destination::InstagramReel => {
                ui.label(egui::RichText::new(tl!("Caption")).color(t.text_dim).size(12.0));
                let r = ui.add(egui::TextEdit::multiline(&mut form.caption).desired_rows(4).desired_width(f32::INFINITY));
                auto.add("export.publish.caption", r.rect, tl!("Caption"));
                let (count, over) = model::caption_count(&form.caption);
                let r = ui.label(egui::RichText::new(&count).size(11.0).color(if over { t.danger } else { t.text_faint }));
                auto.add("export.publish.captionCount", r.rect, &count);
                let r = ui.checkbox(&mut form.share_to_feed, tl!("Also show it in the profile grid"));
                auto.add("export.publish.shareToFeed", r.rect, tl!("Share to feed"));
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(tl!("Cover frame at")).color(t.text_dim).size(12.0));
                    let r = ui.add(egui::DragValue::new(&mut form.cover_seconds).range(0.0..=model::MAX_COVER_SECONDS).speed(0.1).suffix(" s"));
                    auto.add("export.publish.coverSeconds", r.rect, tl!("Cover frame at"));
                });
            }
            _ => {
                ui.label(egui::RichText::new(tl!("Title")).color(t.text_dim).size(12.0));
                let r = ui.add(egui::TextEdit::singleline(&mut form.title).hint_text(tl!("The file's name")).desired_width(f32::INFINITY));
                auto.add("export.publish.title", r.rect, tl!("Title"));
                ui.label(egui::RichText::new(tl!("Description")).color(t.text_dim).size(12.0));
                let r = ui.add(egui::TextEdit::multiline(&mut form.description).desired_rows(3).desired_width(f32::INFINITY));
                auto.add("export.publish.description", r.rect, tl!("Description"));
                ui.label(egui::RichText::new(tl!("Tags")).color(t.text_dim).size(12.0));
                let r = ui.add(egui::TextEdit::singleline(&mut form.tags).hint_text(tl!("robots, expo")).desired_width(f32::INFINITY));
                auto.add("export.publish.tags", r.rect, tl!("Tags"));
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(tl!("Privacy")).color(t.text_dim).size(12.0));
                    let r = egui::ComboBox::from_id_salt("export.publish.privacy").selected_text(crate::i18n::t(&form.privacy)).show_ui(ui, |ui| {
                        for p in model::PRIVACY {
                            ui.selectable_value(&mut form.privacy, p.to_string(), crate::i18n::t(p));
                        }
                    });
                    auto.add("export.publish.privacy", r.response.rect, &form.privacy);
                });
                // the channel: the connected ones, read only while the list is open
                if model::has_youtube(session) {
                    let selected = form.channel_shown();
                    let mut picked: Option<(String, String)> = None;
                    let r = egui::ComboBox::from_id_salt("export.publish.channel").selected_text(&selected).width(220.0).show_ui(ui, |ui| {
                        if ui.selectable_label(form.channel.is_empty(), tl!("Default channel")).clicked() {
                            picked = Some((String::new(), String::new()));
                        }
                        for (i, c) in model::channels(session).into_iter().enumerate() {
                            let resp = ui.selectable_label(form.channel == c.id, &c.title);
                            auto.add(&format!("export.publish.channel.option.{i}"), resp.rect, &c.title);
                            if resp.clicked() {
                                picked = Some((c.id, c.title));
                            }
                        }
                    });
                    auto.add("export.publish.channel", r.response.rect, &selected);
                    if let Some((id, label)) = picked {
                        form.pick_channel(id, label);
                    }
                }
            }
        }
        ui.add_space(8.0);
        // the file
        ui.label(egui::RichText::new(tl!("File to publish")).color(t.text_dim).size(12.0));
        let r = ui.add(
            egui::TextEdit::singleline(&mut form.path)
                .hint_text(f.last_export.clone().unwrap_or_else(|| tl!("Export first, or type the path of a video").to_string()))
                .desired_width(f32::INFINITY),
        );
        auto.add("export.publish.path", r.rect, f.file.as_deref().unwrap_or_default());
        if let Some(last) = f.last_export.as_deref().filter(|last| !form.path.is_empty() && form.path != *last) {
            let b = ui.small_button(tl!("Use the last export"));
            auto.add_response("export.publish.useExport", &b, last);
            if b.clicked() {
                form.use_last_export();
            }
        }
        ui.add_space(8.0);
        // the pre-flight
        ui.horizontal(|ui| {
            let b = ui.add_enabled(f.can_check(), egui::Button::new(tl!("Check")));
            auto.add_response("export.publish.check", &b, tl!("Check"));
            if b.clicked() {
                click = Some(Click::Check);
            }
            // offered only when a copy can mend every failure (not a length or a shape)
            if f.fix_offered {
                let b = ui.add_enabled(f.can_fix(), egui::Button::new(tl!("Export a Fixed Copy")));
                auto.add_response("export.publish.fix", &b, tl!("Export a Fixed Copy"));
                if b.clicked() && f.file.is_some() {
                    click = Some(Click::Fix);
                }
            }
        });
        if let Some(line) = &f.fix_line {
            if line.running {
                ui.add(egui::ProgressBar::new(line.fraction).desired_height(6.0));
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
            }
            job_line(ui, &t, line);
        }
        if let Some(pre) = &f.preflight {
            checklist(auto, &t, ui, pre);
        }
        ui.add_space(10.0);
        // publish
        let label = f.run_label();
        let b = ui.add_enabled(f.why_not.is_none(), egui::Button::new(label).min_size(vec2(140.0, 28.0)));
        let b = match &f.why_not {
            Some(w) => b.on_disabled_hover_text(w.as_str()),
            None => b,
        };
        auto.add_response("export.publish.run", &b, f.why_not.as_deref().unwrap_or(label));
        if b.clicked() && f.file.is_some() {
            click = Some(Click::Publish);
        }
        // its progress and outcome
        if let Some(line) = &f.publish_line {
            if let Some(fraction) = line.progress {
                ui.add(egui::ProgressBar::new(fraction).desired_height(6.0));
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
            }
            if !line.text.is_empty() {
                let col = match line.tone {
                    Tone::Busy => t.accent,
                    Tone::Failed => t.danger,
                    Tone::Done | Tone::Faint => t.render_green,
                };
                let r = ui.add(egui::Label::new(egui::RichText::new(&line.text).size(11.0).color(col)).wrap_mode(egui::TextWrapMode::Wrap));
                auto.add("export.publish.status", r.rect, &line.text);
            }
            if let Some(url) = &line.link {
                let r = ui.link(tl!("Open it"));
                auto.add_response("export.publish.open", &r, url);
                if r.clicked() {
                    let ctx = ui.ctx().clone();
                    crate::links::open(app, &ctx, url);
                }
            }
        }
    });
    let publishing = &mut app.ui.export.publishing;
    let status = match click {
        Some(Click::Connect) => model::connect(&mut app.session, publishing, &f),
        Some(Click::Check) => model::check(&mut app.session, publishing, &f),
        Some(Click::Fix) => model::fix_copy(&mut app.session, publishing, &f),
        Some(Click::Publish) => model::publish(&mut app.session, publishing, &f),
        None => None,
    };
    if let Some(s) = status {
        app.ui.status = s;
    }
    if f.wants_repaint() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
}

/// The pre-flight's checks: a coloured dot, what the file has, what the destination takes, the fix.
fn checklist(auto: &mut crate::automation::Registry, t: &Tokens, ui: &mut egui::Ui, pre: &Value) {
    let list = model::checklist(pre);
    let col = |s: CheckStatus| match s {
        CheckStatus::Pass => t.render_green,
        CheckStatus::Warn => t.render_yellow,
        CheckStatus::Fail => t.danger,
        CheckStatus::Info => t.text_faint,
    };
    ui.add_space(4.0);
    let r = ui.label(egui::RichText::new(&list.summary).size(12.0).color(col(list.status)));
    auto.add("export.publish.summary", r.rect, &list.summary);
    for c in &list.checks {
        let resp = ui
            .horizontal_wrapped(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 14.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 3.5, col(c.status));
                ui.label(egui::RichText::new(&c.line).size(11.5).color(t.text));
                if let Some(need) = &c.need {
                    ui.label(egui::RichText::new(format!("({need})")).size(11.0).color(t.text_dim));
                }
            })
            .response;
        auto.add(&format!("export.publish.check.{}", c.id), resp.rect, &c.label);
        if let Some(fix) = &c.fix {
            ui.add(egui::Label::new(egui::RichText::new(fix).size(11.0).color(t.text_dim)).wrap_mode(egui::TextWrapMode::Wrap));
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    /// AutoCut's export state is flattened into Export mode's: its serde names are where they were
    /// (`ui.set {"export": {"destination": …, "publish": {…}, "uploadJob": …}}`).
    #[test]
    fn export_state_keeps_its_serde_names() {
        let ex = crate::panels::export_mode::ExportUi::default();
        let v = serde_json::to_value(&ex).unwrap();
        assert_eq!(v["destination"], "mediaFile");
        assert_eq!(v["publish"]["privacy"], "private");
        for k in ["uploadJob", "uploadPath", "youtubeJob", "youtubePath", "youtubeChannel", "youtubeChannelLabel", "youtubeConnectJob", "preset", "settings"] {
            assert!(v.get(k).is_some(), "{k}");
        }
        assert!(v.get("publishing").is_none(), "no nesting");
        let mut patched = v.clone();
        crate::models::merge(
            &mut patched,
            &json!({"destination": "youtubeShort", "uploadJob": 7, "publish": {"title": "Robots", "coverSeconds": 2}, "range": "inOut"}),
        );
        let back: crate::panels::export_mode::ExportUi = serde_json::from_value(patched).unwrap();
        assert_eq!(back.publishing.destination(), filmcraft_engine::publish::Destination::YoutubeShort);
        assert_eq!((back.publishing.upload_job, back.publishing.form.title.as_str(), back.publishing.form.cover_seconds), (Some(7), "Robots", 2.0));
        assert_eq!(back.range, "inOut");
        // a state without them (an older one) takes the defaults
        let old: crate::panels::export_mode::ExportUi = serde_json::from_value(json!({"range": "workArea"})).unwrap();
        assert_eq!((old.publishing.destination.as_str(), old.range.as_str()), ("mediaFile", "workArea"));
    }
}
