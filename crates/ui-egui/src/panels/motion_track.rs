//! Motion tracking on the Program monitor: the Track tool (CapCut-style).
//!
//! The Program monitor's transport has a Track Object button (`track.tool`). With it on, dragging
//! on the picture draws a box around the object at the playhead; Track backward / both ways /
//! forward runs `track.create` on the clip under it (`subject` or `points`, picked on the tool's
//! bar) as a background job, its progress shown on the bar and on the clip in the timeline. The
//! track's path is drawn on the picture (dim where the object was lost) with the object's box at
//! the playhead; Attach adds what follows it — a text callout, the selected clip as a sticker, a
//! blur, a mosaic, a spotlight (`track.add`), an effect's point or a mask (`track.attach`). Escape
//! or Done closes the tool.
//!
//! This file draws; the tool's state, the commands it runs and the job it follows are its model's
//! (`models::motion_track`).
//!
//! Automation ids: `program.transport.track.tool` (the button), `program.track.picture` (where the
//! box is drawn), `program.track.box`, `program.track.method.subject`, `program.track.method.points`,
//! `program.track.backward`, `program.track.both`, `program.track.forward`, `program.track.progress`,
//! `program.track.cancel`, `program.track.path`, `program.track.object`, `program.track.select`
//! (the shown track) and its rows `program.track.select.<id>`, `program.track.attach` and its rows
//! `program.track.attach.{text,sticker,blur,mosaic,spotlight}`,
//! `program.track.attach.point.<effect>.<param>`, `program.track.attach.mask.<effect>.<mask>`,
//! `program.track.done`; in the timeline `timeline.clip.<id>.tracking` while a job tracks the clip.

use egui::{Color32, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use filmcraft_geom::{Affine, Vec2};
use filmcraft_project::ClipId;
use serde_json::Value;

use crate::FilmcraftApp;
use crate::models::motion_track::{self as model, Attach};

/// The colour of the box and the path.
const TRACK_COLOR: Color32 = Color32::from_rgb(0xff, 0xc8, 0x2e);
const LOST_COLOR: Color32 = Color32::from_rgb(0xe0, 0x50, 0x50);

/// The Track Object button: open the tool on the clip to track, or close it. Open, the Comment
/// tool is off: both tools own the picture.
pub fn toggle(app: &mut FilmcraftApp) -> Result<(), String> {
    if model::toggle(&app.session, &mut app.ui.track_tool)? {
        app.ui.review_tool = None;
    }
    Ok(())
}

/// The progress (0..1) of a tracking job on `clip`, drawn as a bar along the bottom of its body
/// in the timeline.
pub fn clip_progress(app: &mut FilmcraftApp, painter: &egui::Painter, body: Rect, clip: ClipId) {
    let Some(f) = model::clip_progress(&app.session, clip) else { return };
    let bar = Rect::from_min_max(pos2(body.min.x, body.max.y - 4.0), body.max);
    painter.rect_filled(bar, 0.0, Color32::from_black_alpha(140));
    painter.rect_filled(Rect::from_min_max(bar.min, pos2(bar.min.x + bar.width() * f, bar.max.y)), 0.0, TRACK_COLOR);
    app.auto.add(&format!("timeline.clip.{}.tracking", clip.0), bar, &model::tracking_label(f));
}

fn to_screen(pic: Rect, frame: (u32, u32)) -> Affine {
    Affine::translate(f64::from(pic.min.x), f64::from(pic.min.y))
        .then_apply(&Affine::scale(f64::from(pic.width()) / f64::from(frame.0.max(1)), f64::from(pic.height()) / f64::from(frame.1.max(1))))
}

fn vp(p: Pos2) -> Vec2 {
    Vec2::new(f64::from(p.x), f64::from(p.y))
}

fn pt(v: Vec2) -> Pos2 {
    pos2(v.x as f32, v.y as f32)
}

/// The tool on the Program monitor picture `pic` of a `frame`-sized sequence.
pub fn monitor_overlay(app: &mut FilmcraftApp, ui: &mut egui::Ui, pic: Rect, frame: (u32, u32)) {
    let Some(mut st) = app.ui.track_tool.clone() else { return };
    let Some(it) = model::clip(&app.session, &st) else {
        app.ui.track_tool = None;
        return;
    };
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.ui.track_tool = None;
        return;
    }
    let ph = app.session.playhead();
    let m = to_screen(pic, frame);
    let painter = ui.painter().with_clip_rect(pic);
    // ---- a finished job: show its track
    if let Some(e) = model::poll(&app.session, &mut st) {
        app.ui.status = e;
    }
    // ---- drawing the box
    let draw = ui.interact(pic, egui::Id::new("track-tool-draw"), Sense::click_and_drag());
    app.auto.add("program.track.picture", pic, tl!("Draw a box around the object to track"));
    if draw.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    let start_id = egui::Id::new("track-tool-start");
    if draw.drag_started_by(egui::PointerButton::Primary)
        && let Some(p) = ui.input(|i| i.pointer.press_origin()).or(draw.interact_pointer_pos())
    {
        ui.data_mut(|d| d.insert_temp(start_id, p));
    }
    if draw.dragged_by(egui::PointerButton::Primary)
        && let (Some(a), Some(b)) = (ui.data(|d| d.get_temp::<Pos2>(start_id)), draw.interact_pointer_pos())
        && let Some(r) = model::drag_box(&m, frame, vp(a), vp(b))
    {
        st.rect = Some(r);
    }
    if let Some(b) = st.rect {
        let (p, q) = model::box_corners(&m, frame, b);
        let r = Rect::from_two_pos(pt(p), pt(q));
        painter.rect_stroke(r, 0.0, Stroke::new(1.5, TRACK_COLOR), StrokeKind::Middle);
        for c in [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()] {
            painter.rect_filled(Rect::from_center_size(c, vec2(5.0, 5.0)), 0.0, TRACK_COLOR);
        }
        app.auto.add("program.track.box", r, tl!("Box to track"));
    }
    // ---- the shown track: its path and the object at the playhead
    let track = model::shown_track(&app.session, &mut st);
    if let Some(t) = &track {
        let pts: Vec<(Pos2, bool)> = model::path_on_screen(&app.session, t, &m).into_iter().map(|(p, lost)| (pt(p), lost)).collect();
        for w in pts.windows(2) {
            let (a, b) = (w[0], w[1]);
            let c = if a.1 || b.1 { LOST_COLOR.gamma_multiply(0.7) } else { TRACK_COLOR.gamma_multiply(0.85) };
            painter.line_segment([a.0, b.0], Stroke::new(1.5, c));
        }
        if let Some(bounds) = (!pts.is_empty()).then(|| Rect::from_points(&pts.iter().map(|p| p.0).collect::<Vec<_>>())) {
            app.auto.add("program.track.path", bounds.expand(2.0).intersect(pic), &t.name);
        }
        if let Some(o) = model::object_on_screen(&app.session, t, ph, &m) {
            let q: Vec<Pos2> = o.corners.into_iter().map(pt).collect();
            let col = if o.lost { LOST_COLOR } else { TRACK_COLOR };
            painter.add(egui::Shape::closed_line(q.clone(), Stroke::new(2.0, col)));
            painter.circle_filled(pt(o.centre), 3.5, col);
            app.auto.add("program.track.object", Rect::from_points(&q), if o.lost { tl!("Object lost here") } else { tl!("Tracked object") });
        }
    }
    // ---- the bars: the method and the tracking; the track shown, Attach and Done below
    let width = (pic.width() - 12.0).max(40.0);
    let bar = Rect::from_min_size(pic.min + vec2(6.0, 6.0), vec2(width, 26.0));
    let bar2 = bar.translate(vec2(0.0, 30.0));
    painter.rect_filled(bar, 4.0, Color32::from_black_alpha(170));
    let running = model::running(&app.session, &st);
    let mut close = false;
    let mut actions: Vec<(&'static str, Value)> = Vec::new();
    ui.scope_builder(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(4.0, 2.0))), |ui| {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (key, label) in model::METHODS.into_iter().zip([tl!("Subject"), tl!("Points")]) {
                let r = ui.selectable_label(st.method == key, label);
                app.auto.add_response(&format!("program.track.method.{key}"), &r, label);
                if r.clicked() {
                    model::choose_method(&mut st, key);
                }
            }
            ui.separator();
            let can_track = model::can_track(&st, running);
            for (key, (icon, label)) in
                model::DIRECTIONS.into_iter().zip([("◀", tl!("Track backward")), ("◀ ▶", tl!("Track both ways")), ("▶", tl!("Track forward"))])
            {
                let r = ui.add_enabled(can_track, egui::Button::new(icon).min_size(vec2(28.0, 0.0))).on_hover_text(label);
                r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, can_track, label));
                app.auto.add_response(&format!("program.track.{key}"), &r, label);
                if r.clicked()
                    && let Some(p) = model::create_params(&st, ph, key)
                {
                    actions.push((model::CREATE, p));
                }
            }
            if let Some(f) = running {
                let label = model::tracking_label(f);
                let r = ui.add(egui::ProgressBar::new(f).desired_width(110.0).text(label.clone()));
                app.auto.add_response("program.track.progress", &r, &label);
                let c = ui.small_button(tl!("Cancel"));
                app.auto.add_response("program.track.cancel", &c, tl!("Cancel"));
                if c.clicked()
                    && let Some(p) = model::cancel_params(&st)
                {
                    actions.push(("jobs.cancel", p));
                }
            }
        });
    });
    // the tracks of this clip, to show and attach to
    let tracks = model::tracks_of(&app.session, it.id);
    painter.rect_filled(bar2, 4.0, Color32::from_black_alpha(170));
    ui.scope_builder(egui::UiBuilder::new().max_rect(bar2.shrink2(vec2(4.0, 2.0))), |ui| {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if !tracks.is_empty() {
                let r = ui.menu_button(model::shown_name(&st, &tracks), |ui| {
                    for (id, name) in &tracks {
                        let row = ui.selectable_label(st.track == Some(*id), name);
                        app.auto.add_response(&format!("program.track.select.{id}"), &row, name);
                        if row.clicked() {
                            st.track = Some(*id);
                            ui.close();
                        }
                    }
                });
                app.auto.add_response("program.track.select", &r.response, tl!("Motion track"));
            }
            if let Some(t) = &track {
                let menu = model::attach_menu(&app.session, t, &it);
                attach_menu(app, ui, &menu, &mut actions);
            }
            let d = ui.small_button(tl!("Done"));
            app.auto.add_response("program.track.done", &d, tl!("Done"));
            if d.clicked() {
                close = true;
            }
        });
    });
    if !model::over_clip(&it, ph) {
        painter.text(
            bar2.left_bottom() + vec2(2.0, 6.0),
            egui::Align2::LEFT_TOP,
            tl!("Move the playhead over the clip to track"),
            egui::FontId::proportional(11.0),
            TRACK_COLOR,
        );
    }
    for (cmd, p) in actions {
        app.ui.status = model::run(&mut app.session, &mut st, cmd, p);
    }
    app.ui.track_tool = if close { None } else { Some(st) };
}

/// The Attach menu: what can follow the track (`menu`, from the model).
fn attach_menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, menu: &model::AttachMenu, actions: &mut Vec<(&'static str, Value)>) {
    let r = ui.menu_button(tl!("Attach"), |ui| {
        let mut row = |ui: &mut egui::Ui, key: &str, label: &str, enabled: bool| -> bool {
            let r = ui.add_enabled(enabled, egui::Button::new(label));
            app.auto.add_response(&format!("program.track.attach.{key}"), &r, label);
            r.clicked()
        };
        if row(ui, "text", tl!("Text callout"), true) {
            actions.push(menu.command(&Attach::Text));
            ui.close();
        }
        if row(ui, "sticker", tl!("Selected clip (sticker)"), menu.sticker.is_some()) {
            if let Some(c) = menu.sticker {
                actions.push(menu.command(&Attach::Sticker(c)));
            }
            ui.close();
        }
        for (key, label, what) in
            [("blur", tl!("Blur"), Attach::Blur), ("mosaic", tl!("Mosaic"), Attach::Mosaic), ("spotlight", tl!("Spotlight"), Attach::Spotlight)]
        {
            if row(ui, key, label, true) {
                actions.push(menu.command(&what));
                ui.close();
            }
        }
        if !menu.points.is_empty() || !menu.masks.is_empty() {
            ui.separator();
        }
        for (e, p, label) in &menu.points {
            if row(ui, &format!("point.{e}.{p}"), label, true) {
                actions.push(menu.command(&Attach::Point(*e, p.clone())));
                ui.close();
            }
        }
        for (e, k, name) in &menu.masks {
            if row(ui, &format!("mask.{e}.{k}"), name, true) {
                actions.push(menu.command(&Attach::Mask(*e, *k)));
                ui.close();
            }
        }
    });
    app.auto.add_response("program.track.attach", &r.response, tl!("Attach"));
}
