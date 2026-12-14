//! Aiming a 360° clip's camera by hand on the Program monitor (View ▸ Aim 360° Camera,
//! `view.aim360`): while it is on, a drag on the picture turns the view of the topmost 360° clip
//! under the playhead — the picture follows the pointer, as in a 360° player — and while the
//! sequence plays every turn is recorded as the camera's yaw and pitch keyframes (`clip.aim360`,
//! one drag one undo step), smoothed when the button is let go.
//!
//! This file draws and keeps the drag under way between frames; which clip turns, how, and the
//! commands that record it are its model's (`models::aim360`).
//!
//! Automation id: `program.aim360` (the picture while aiming).

use egui::{Align2, Color32, Pos2, Rect, Sense, Stroke, vec2};
use filmcraft_geom::Vec2;

use crate::FilmcraftApp;
use crate::models::aim360::{self as model, Aim};
use crate::theme::Tokens;

fn vp(p: Pos2) -> Vec2 {
    Vec2::new(f64::from(p.x), f64::from(p.y))
}

/// The overlay while aiming is on: `true` when it owns the picture (the other overlays then stay
/// off it).
pub fn monitor_overlay(app: &mut FilmcraftApp, ui: &mut egui::Ui, pic: Rect) -> bool {
    if !app.ui.program.aim360 {
        return false;
    }
    let id = egui::Id::new("program-aim360");
    let resp = ui.interact(pic, id, Sense::drag());
    app.auto.add("program.aim360", pic, tl!("Drag to aim the 360° camera"));
    let t = app.tokens;
    let Some(target) = model::target(&app.session) else {
        ui.painter().text(pic.center(), Align2::CENTER_CENTER, tl!("No 360° clip under the playhead"), Tokens::ui(12.0), t.text_dim);
        return true;
    };
    // what a drag does, and the middle of the view
    ui.painter().text(pic.min + vec2(8.0, 6.0), Align2::LEFT_TOP, tl!("Drag to aim the 360° camera"), Tokens::ui(11.0), Color32::from_white_alpha(200));
    let c = pic.center();
    let stroke = Stroke::new(1.5, Color32::from_white_alpha(170));
    ui.painter().line_segment([c - vec2(10.0, 0.0), c + vec2(10.0, 0.0)], stroke);
    ui.painter().line_segment([c - vec2(0.0, 10.0), c + vec2(0.0, 10.0)], stroke);
    let key = id.with("drag");
    if resp.drag_started() {
        let start = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()).unwrap_or(c);
        ui.data_mut(|d| d.insert_temp(key, Aim::new(target, vp(start))));
    }
    let aim: Option<Aim> = ui.data(|d| d.get_temp(key));
    let Some(mut a) = aim else { return true };
    if resp.dragged() {
        let p = resp.interact_pointer_pos().map_or(a.start, vp);
        let now = app.session.playhead().seconds();
        if let Some(params) = a.sample(p, f64::from(pic.width()), now)
            && let Err(e) = model::run(&mut app.session, params)
        {
            app.ui.status = e;
        }
        ui.data_mut(|d| d.insert_temp(key, a.clone()));
    }
    if resp.drag_stopped() {
        if let Some(params) = a.finish()
            && let Err(e) = model::run(&mut app.session, params)
        {
            app.ui.status = e;
        }
        ui.data_mut(|d| d.remove::<Aim>(key));
    }
    true
}
