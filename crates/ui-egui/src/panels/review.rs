//! The Program monitor's Comment tool (PX8): a review comment pinned to a frame, for an agent to
//! look at and fix (`review.comment`, `review.inbox`, `review.look`, `review.done`; the inbox is
//! `build/review/inbox.jsonl` beside the saved project).
//!
//! The transport's Comment on Frame button turns the tool on (the project must be saved: the
//! inbox lives beside it). With it on, a click on the picture points at a spot and a drag draws a
//! box; the clip under it and the playhead's frame go with the comment. The bar along the top of
//! the picture takes the text; Enter or Save runs `review.comment` with author "user", and the
//! tool stays on for the next one. Moving to another frame drops the box (the text stays).
//! Escape drops the box and the text, or closes the tool when there are none; Done closes it.
//! Previous and Next move the playhead to the open comments before and after it. The open
//! comments of the frame shown are drawn on the picture while the tool is on, and every open
//! comment is marked on the monitor's scrub bar, the tool on or off (read every few seconds).
//!
//! This file draws; the tool's state, the commands it runs and the comments it reads are its
//! model's (`models::review`).
//!
//! Automation ids: `program.transport.review.tool` (the button), `program.review.picture` (where
//! a click or a drag points), `program.review.box` (the box or point drawn), `program.review.text`,
//! `program.review.save`, `program.review.clear`, `program.review.done`, `program.review.prev`,
//! `program.review.next`, `program.review.comment.<id>` (an open comment on the frame shown) and
//! `program.review.mark.<id>` (its mark on the scrub bar).

use egui::{Color32, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, pos2, vec2};
use filmcraft_geom::{Affine, Vec2};
use filmcraft_time::Tick;

use crate::FilmcraftApp;
use crate::models::review::{self as model, ReviewToolState};

/// The colour of the comment being written and of the marks.
const COMMENT_COLOR: Color32 = Color32::from_rgb(0xff, 0xc4, 0x28);
/// Saved comments on the frame shown.
const SAVED_COLOR: Color32 = Color32::from_rgb(0x7f, 0xd1, 0xff);

/// The Comment on Frame button: turn the tool on, or off. On, it stops playback and closes the
/// Track tool: both tools own the picture.
pub fn toggle(app: &mut FilmcraftApp) -> Result<(), String> {
    if model::toggle(&app.session, &mut app.ui.review_tool, &mut app.ui.review_marks)? {
        app.stop();
        app.ui.track_tool = None;
    }
    Ok(())
}

/// Read the open comments again when they are older than a few seconds (or were never read).
/// `now` is the UI clock, seconds.
pub fn refresh(app: &mut FilmcraftApp, now: f64) {
    model::refresh(&app.session, &mut app.ui.review_marks, now);
}

/// The open comments as marks on the Program monitor's scrub bar `bar`, which shows `shown`.
pub fn scrub_marks(app: &mut FilmcraftApp, ui: &egui::Ui, bar: Rect, shown: (Tick, Tick)) {
    let p = ui.painter();
    for (m, at) in model::scrub_places(&app.session, &app.ui.review_marks, shown) {
        let x = bar.min.x + at as f32 * bar.width();
        // a little square bubble with a tail, at the top of the bar
        let body = Rect::from_min_size(pos2(x - 4.0, bar.min.y + 1.0), vec2(8.0, 5.5));
        p.rect_filled(body, 1.0, COMMENT_COLOR);
        p.add(Shape::convex_polygon(vec![pos2(x - 2.5, body.max.y), pos2(x + 0.5, body.max.y), pos2(x - 2.5, body.max.y + 2.5)], COMMENT_COLOR, Stroke::NONE));
        app.auto.add(&format!("program.review.mark.{}", m.id), body.expand(2.0), &model::mark_label(&m));
    }
}

fn vp(p: Pos2) -> Vec2 {
    Vec2::new(f64::from(p.x), f64::from(p.y))
}

/// The clip a point on the picture is on: a graphic's layer under it, else the top-most picture
/// under it where the render places it (the model's [`model::picture_clip_at`]).
fn clip_at(app: &FilmcraftApp, pic: Rect, frame: (u32, u32), p: Pos2) -> Option<u64> {
    if let Some(v) = crate::panels::graphics::visible_layers(app, pic, frame).iter().find(|v| v.hit(p)) {
        return Some(v.clip.0);
    }
    model::picture_clip_at(&app.session, &crate::panels::graphics::frame_to_screen(pic, frame), frame, vp(p))
}

fn sp(m: &Affine, x: f64, y: f64) -> Pos2 {
    let q = m.apply(Vec2::new(x, y));
    pos2(q.x as f32, q.y as f32)
}

/// A box (or a point, when it has no size) in sequence pixels, drawn on the picture: its screen
/// rect.
fn draw_area(painter: &egui::Painter, m: &Affine, b: [f64; 4], color: Color32, width: f32) -> Rect {
    let r = Rect::from_two_pos(sp(m, b[0], b[1]), sp(m, b[0] + b[2], b[1] + b[3]));
    if r.width() < 2.0 && r.height() < 2.0 {
        let c = r.center();
        painter.circle_stroke(c, 9.0, Stroke::new(width + 2.0, Color32::from_black_alpha(160)));
        painter.circle_stroke(c, 9.0, Stroke::new(width, color));
        painter.line_segment([c - vec2(5.0, 0.0), c + vec2(5.0, 0.0)], Stroke::new(1.5, color));
        painter.line_segment([c - vec2(0.0, 5.0), c + vec2(0.0, 5.0)], Stroke::new(1.5, color));
        return Rect::from_center_size(c, vec2(20.0, 20.0));
    }
    painter.rect_stroke(r, 0.0, Stroke::new(width + 2.0, Color32::from_black_alpha(160)), StrokeKind::Middle);
    painter.rect_stroke(r, 0.0, Stroke::new(width, color), StrokeKind::Middle);
    r
}

enum Action {
    Save,
    Seek(i64),
}

/// The tool on the Program monitor picture `pic` of a `frame`-sized sequence.
pub fn monitor_overlay(app: &mut FilmcraftApp, ui: &mut egui::Ui, pic: Rect, frame: (u32, u32)) {
    let Some(mut st) = app.ui.review_tool.clone() else { return };
    let Some(rate) = model::rate(&app.session) else {
        app.ui.review_tool = None;
        return;
    };
    let ph = app.session.playhead();
    let text_id = egui::Id::new("review-tool-text");
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) && model::escape(&mut st) {
        app.ui.review_tool = None;
        return;
    }
    // a box drawn on another frame is not this frame's
    model::keep_to_frame(&mut st, rate, ph);
    let m = crate::panels::graphics::frame_to_screen(pic, frame);
    let painter = ui.painter().with_clip_rect(pic);
    // ---- pointing: a click is a point, a drag a box
    let draw = ui.interact(pic, egui::Id::new("review-tool-draw"), Sense::click_and_drag());
    app.auto.add("program.review.picture", pic, tl!("Click or drag a box on the picture to comment on it"));
    if draw.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    let start_id = egui::Id::new("review-tool-start");
    if draw.drag_started_by(egui::PointerButton::Primary)
        && let Some(p) = ui.input(|i| i.pointer.press_origin()).or(draw.interact_pointer_pos())
    {
        ui.data_mut(|d| d.insert_temp(start_id, p));
    }
    if draw.dragged_by(egui::PointerButton::Primary)
        && let (Some(a), Some(b)) = (ui.data(|d| d.get_temp::<Pos2>(start_id)), draw.interact_pointer_pos())
        && let Some(area) = model::drag_area(&m, frame, vp(a), vp(b))
    {
        let clip = clip_at(app, pic, frame, pos2((a.x + b.x) / 2.0, (a.y + b.y) / 2.0));
        model::point_at(&mut st, area, clip, ph);
    }
    if draw.drag_stopped() && st.area.is_some() {
        st.focus = true;
    }
    if draw.clicked()
        && let Some(p) = draw.interact_pointer_pos()
        && let Some((x, y)) = model::to_frame(&m, frame, vp(p))
    {
        let clip = clip_at(app, pic, frame, p);
        model::point_at(&mut st, [x, y, 0.0, 0.0], clip, ph);
        st.focus = true;
    }
    // ---- the open comments of this frame, then the one being written
    let here = model::on_frame(&app.session, &app.ui.review_marks, rate, ph);
    let mut stack = pic.left_bottom() + vec2(8.0, -8.0);
    for c in &here {
        let label = model::frame_label(c);
        let r = match c.area {
            Some(b) => {
                let r = draw_area(&painter, &m, b, SAVED_COLOR, 1.5);
                painter.text(r.left_top() + vec2(0.0, -3.0), egui::Align2::LEFT_BOTTOM, &label, egui::FontId::proportional(11.0), SAVED_COLOR);
                r
            }
            None => {
                let g = painter.text(stack, egui::Align2::LEFT_BOTTOM, &label, egui::FontId::proportional(11.0), SAVED_COLOR);
                stack.y -= 15.0;
                g
            }
        };
        app.auto.add(&format!("program.review.comment.{}", c.id), r, &model::mark_label(c));
    }
    if let Some(b) = st.area {
        let r = draw_area(&painter, &m, b, COMMENT_COLOR, 2.0);
        app.auto.add("program.review.box", r, tl!("What the comment points at"));
    }
    // ---- the bar: previous / next, the text, Save, Clear, Done
    let width = (pic.width() - 12.0).max(60.0);
    let bar = Rect::from_min_size(pic.min + vec2(6.0, 6.0), vec2(width, 28.0));
    painter.rect_filled(bar, 4.0, Color32::from_black_alpha(185));
    let all = model::marks(&app.session, &app.ui.review_marks);
    let (prev, next) = model::neighbours(&all, rate, ph);
    let mut actions = Vec::new();
    let mut close = false;
    ui.scope_builder(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(4.0, 2.0))), |ui| {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (key, glyph, label, to) in [("prev", "◀", tl!("Previous comment"), prev), ("next", "▶", tl!("Next comment"), next)] {
                let r = ui.add_enabled(to.is_some(), egui::Button::new(glyph).min_size(vec2(24.0, 0.0))).on_hover_text(label);
                r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, to.is_some(), label));
                app.auto.add_response(&format!("program.review.{key}"), &r, label);
                if r.clicked()
                    && let Some(t) = to
                {
                    actions.push(Action::Seek(t));
                }
            }
            let room = (ui.available_width() - 160.0).max(80.0);
            let edit = egui::TextEdit::singleline(&mut st.text)
                .id(text_id)
                .hint_text(tl!("Comment on this frame…"))
                .char_limit(filmcraft_engine::review::MAX_TEXT)
                .desired_width(room);
            let r = ui.add(edit);
            app.auto.add_response("program.review.text", &r, tl!("Comment"));
            if std::mem::take(&mut st.focus) {
                r.request_focus();
            }
            let entered = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let can = model::can_save(&st);
            let save = ui.add_enabled(can, egui::Button::new(tl!("Save")));
            app.auto.add_response("program.review.save", &save, tl!("Save"));
            if can && (save.clicked() || entered) {
                actions.push(Action::Save);
            }
            let clear = ui.add_enabled(model::dirty(&st), egui::Button::new(tl!("Clear")).small());
            app.auto.add_response("program.review.clear", &clear, tl!("Clear"));
            if clear.clicked() {
                st = ReviewToolState::default();
            }
            let done = ui.small_button(tl!("Done"));
            app.auto.add_response("program.review.done", &done, tl!("Done"));
            if done.clicked() {
                close = true;
            }
        });
    });
    // what the comment will point at
    let line = model::status_line(&app.session, &st, all.len());
    painter.text(bar.left_bottom() + vec2(2.0, 6.0), egui::Align2::LEFT_TOP, line, egui::FontId::proportional(11.0), COMMENT_COLOR);
    for a in actions {
        match a {
            Action::Seek(t) => {
                app.stop();
                model::seek(&mut app.session, &mut st, t);
            }
            Action::Save => app.ui.status = model::save(&mut app.session, &mut st, &mut app.ui.review_marks),
        }
    }
    app.ui.review_tool = if close { None } else { Some(st) };
}
