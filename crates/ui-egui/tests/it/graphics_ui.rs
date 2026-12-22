//! Graphics UI, driven headless through the control channel (like `scripted.rs`): the Type tool
//! creates a text layer on the Program monitor, typing and keys edit it, the Properties panel's
//! controls style it, the Selection tool moves it.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the test also renders the UI with wgpu (works without a
//! window or an unlocked screen) and writes PNGs there for review.

use std::sync::mpsc::{Sender, channel};

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

use crate::support::{AppHarness, Drive, builder, demo_session};

struct Driver {
    harness: Harness<'static, FilmcraftApp>,
    tx: Sender<ControlRequest>,
    shots: Option<std::path::PathBuf>,
}

impl Drive for Driver {
    fn harness(&mut self) -> &mut AppHarness {
        &mut self.harness
    }

    fn sender(&self) -> &Sender<ControlRequest> {
        &self.tx
    }
}

impl Driver {
    fn demo() -> Self {
        let session = demo_session();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session).with_control(rx);
        let shots = std::env::var_os("FILMCRAFT_UI_SHOTS").map(std::path::PathBuf::from);
        let mut b = builder();
        if shots.is_some() {
            b = b.wgpu().with_pixels_per_point(1.0);
        }
        let harness = b.build_eframe(move |_cc| app);
        let mut d = Driver { harness, tx, shots };
        d.frames(4);
        d
    }
    fn rect(&mut self, id: &str) -> [f64; 4] {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == id).unwrap_or_else(|| panic!("no element {id}: {v}")).clone();
        let r: Vec<f64> = e["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        [r[0], r[1], r[2], r[3]]
    }
    fn shot(&mut self, name: &str) {
        let Some(dir) = self.shots.clone() else { return };
        self.frames(8);
        let img = self.harness.render().expect("wgpu render");
        std::fs::create_dir_all(&dir).unwrap();
        img.save(dir.join(format!("{name}.png"))).unwrap();
    }
}

#[test]
fn type_tool_edit_style_and_move() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.exec("playhead.set", json!({"seconds": 2}));
    d.ok("ui.set", json!({"tool": "Type"}));
    d.frames(3);
    let pic = d.rect("program.picture");
    let (px, py) = (pic[0] + pic[2] * 0.2, pic[1] + pic[3] * 0.35);
    d.ok("ui.click", json!({"x": px, "y": py}));
    d.ok("ui.type", json!({"text": "Night Drive"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.ok("ui.type", json!({"text": "through the city"}));
    let list = d.exec("graphics.list", json!({}));
    assert_eq!(list["layers"][0]["text"], "Night Drive\nthrough the city", "{list}");
    // caret editing: Backspace ×4, select the word "Drive" with Shift+arrows… then retype
    for _ in 0..4 {
        d.ok("ui.key", json!({"key": "Backspace"}));
    }
    d.ok("ui.type", json!({"text": "town"}));
    d.ok("ui.key", json!({"key": "ArrowUp"}));
    d.ok("ui.key", json!({"key": "End"}));
    for _ in 0..5 {
        d.ok("ui.key", json!({"key": "Shift+ArrowLeft"}));
    }
    d.ok("ui.type", json!({"text": "Ride"}));
    let list = d.exec("graphics.list", json!({}));
    assert_eq!(list["layers"][0]["text"], "Night Ride\nthrough the town", "{list}");
    // one undo step for the whole typing session (after "New Graphic")
    let hist = d.exec("history.list", json!({}));
    let undo: Vec<&str> = hist["undo"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(&undo[undo.len() - 2..], ["New Graphic", "Edit Text"], "{undo:?}");
    d.shot("type-tool-editing");

    // style through the Properties panel controls
    d.ok("ui.key", json!({"key": "Escape"}));
    d.ok("ui.set", json!({"tool": "Selection"}));
    d.ok("ui.click", json!({"id": "graphics.prop.faux_bold"}));
    d.ok("ui.click", json!({"id": "graphics.prop.align.1"}));
    d.ok("ui.click", json!({"id": "graphics.prop.stroke"}));
    d.ok("ui.click", json!({"id": "graphics.prop.shadow"}));
    let clip = list["clip"].as_u64().unwrap();
    d.exec("graphics.set", json!({"clip": clip, "props": {"font_style": "Bold", "fill_color": "#ffd23f", "size": 120}}));
    let seq = d.exec("sequence.inspect", json!({}));
    let s = seq.to_string();
    assert!(s.contains("graphic_text"), "graphic layer in the sequence");
    let list2 = d.exec("graphics.list", json!({"clip": clip}));
    let q0 = list2["layers"][0]["quad"][0][0].as_f64().unwrap();
    // selection-tool drag moves the layer
    let lr = d.rect(&format!("program.layer.{clip}.0"));
    let pic = d.rect("program.picture");
    // a point on the layer that is inside the picture
    let x0 = lr[0].max(pic[0]);
    let x1 = (lr[0] + lr[2]).min(pic[0] + pic[2]);
    let (cx, cy) = ((x0 + x1) / 2.0, lr[1] + lr[3] * 0.3);
    let from = json!({"x": cx, "y": cy});
    let to = json!({"x": cx + 60.0, "y": cy + 20.0});
    d.ok("ui.drag", json!({"from": from, "to": to, "steps": 6}));
    let list3 = d.exec("graphics.list", json!({"clip": clip}));
    let q1 = list3["layers"][0]["quad"][0][0].as_f64().unwrap();
    assert!(q1 > q0 + 20.0, "moved right: {q0} → {q1}");
    d.shot("properties-styled");

    // shapes: rectangle tool drag
    d.ok("ui.set", json!({"tool": "Rectangle"}));
    let pic = d.rect("program.picture");
    d.ok("ui.drag", json!({"from": {"x": pic[0] + pic[2] * 0.15, "y": pic[1] + pic[3] * 0.75}, "to": {"x": pic[0] + pic[2] * 0.85, "y": pic[1] + pic[3] * 0.9}, "steps": 5}));
    let list4 = d.exec("graphics.list", json!({"clip": clip}));
    assert_eq!(list4["layers"].as_array().unwrap().len(), 2, "{list4}");
    assert_eq!(list4["layers"][1]["kind"], "Rectangle");
    d.exec("graphics.arrangeLayer", json!({"clip": clip, "layer": 1, "to": "back"}));
    d.ok("ui.set", json!({"tool": "Selection"}));
    d.shot("shape-layer");
}

/// The value of `param` on the text layer of graphic clip `clip`, at its first frame.
fn text_param(d: &mut Driver, clip: u64, param: &str) -> Option<filmcraft_project::ParamValue> {
    let s = &d.harness.state().session;
    let (_, it) = s.active_sequence()?.find_item(filmcraft_project::ClipId(clip))?;
    let e = it.effects.iter().find(|e| e.effect == "graphic_text")?;
    Some(e.param(param)?.value_at(filmcraft_time::Tick::ZERO))
}

/// A drag of a property in the Properties panel is one undo step, so one Cmd+Z restores the
/// original value (a drag was committing one undo step per frame, so undo only stepped back one
/// frame's worth; the shadow color picker showed it as "sometimes undo works, sometimes not").
#[test]
fn a_property_drag_is_one_undo_step() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let r = d.exec("graphics.newText", json!({"text": "Title"}));
    let clip = r["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    // the layer's Opacity number (visible in the Align and Transform section)
    d.exec("graphics.set", json!({"clip": clip, "layer": 0, "props": {"opacity": 50}}));
    d.frames(2);
    let opacity = |d: &mut Driver| -> f64 { text_param(d, clip, "opacity").and_then(|v| v.as_f64()).unwrap() };
    let before = opacity(&mut d);
    let undo0 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    // drag the Opacity number to the left: several move frames, one undo step
    let n = d.rect("graphics.prop.opacity");
    let (cx, cy) = (n[0] + n[2] / 2.0, n[1] + n[3] / 2.0);
    d.ok("ui.drag", json!({"from": {"x": cx, "y": cy}, "to": {"x": cx - 60.0, "y": cy}, "steps": 6}));
    d.frames(4);
    let after = opacity(&mut d);
    assert!(after < before - 5.0, "the drag changed the opacity: {before} -> {after}");
    let undo1 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    assert_eq!(undo1, undo0 + 1, "a property drag is one undo step");
    d.exec("edit.undo", json!({}));
    assert_eq!(opacity(&mut d), before, "one undo restores the original value");
}

/// The shadow color picker popup: a drag in the 2D picker is one undo step, so one Cmd+Z
/// restores the original color (a drag was committing one undo step per frame, so undo only
/// stepped back one frame's worth — the reported "sometimes undo works, sometimes not").
#[test]
fn shadow_color_drag_is_one_undo_step() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let r = d.exec("graphics.newText", json!({"text": "Title"}));
    let clip = r["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    let color = |d: &mut Driver| text_param(d, clip, "shadow_color").and_then(|v| v.as_color());
    // scroll the properties panel so the shadow row is visible, then open the picker
    d.ok("ui.scroll", json!({"x": 1400.0, "y": 500.0, "dx": 0.0, "dy": -400.0}));
    d.frames(3);
    let sw = d.rect("graphics.prop.shadow_color");
    d.ok("ui.click", json!({"x": sw[0] + sw[2] / 2.0, "y": sw[1] + sw[3] / 2.0}));
    d.frames(3);
    // the popup opens below the swatch, or flips above it where it does not fit (and leftwards
    // near the panel's right edge); find a point in its 2D picker
    let undo0 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    let mut hit = None;
    let mut points = Vec::new();
    for dy in [80.0, 160.0, 240.0] {
        for dx in [-150.0, -60.0, 30.0] {
            points.push((sw[0] + dx, sw[1] - dy));
            points.push((sw[0] + dx, sw[1] + sw[3] + dy));
        }
    }
    for (px, py) in points {
        let before = color(&mut d);
        d.ok("ui.drag", json!({"from": {"x": px, "y": py}, "to": {"x": px + 30.0, "y": py + 20.0}, "steps": 4}));
        d.frames(3);
        let after = color(&mut d);
        if after != before {
            hit = Some((before, after));
            break;
        }
    }
    let (before, after) = hit.expect("no drag point hit the color picker");
    assert_ne!(after, before, "the drag changed the shadow color");
    let undo1 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    assert_eq!(undo1, undo0 + 1, "a color drag is one undo step");
    d.exec("edit.undo", json!({}));
    assert_eq!(color(&mut d), before, "one undo restores the original color");
}

/// Character ranges use setCharStyle, but must share the same one-gesture undo rule as a layer.
#[test]
fn selected_character_size_drag_is_one_undo_step() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace":"Captions and Graphics","tool":"Type"}));
    d.exec("playhead.set", json!({"seconds":2}));
    d.frames(3);
    let p = d.rect("program.picture");
    d.ok("ui.click", json!({"x":p[0]+p[2]*0.2,"y":p[1]+p[3]*0.35}));
    d.ok("ui.type", json!({"text":"Undo drag test"}));
    d.ok("ui.key", json!({"key":"Cmd+A"}));
    d.frames(3);
    let before = d.harness.state().session.project.clone();
    let n = d.harness.state().session.history.undo.len();
    let r = d.rect("graphics.prop.size");
    d.ok("ui.drag", json!({"from":{"x":r[0]+r[2]/2.0,"y":r[1]+r[3]/2.0},"to":{"x":r[0]+r[2]/2.0+80.0,"y":r[1]+r[3]/2.0},"steps":8}));
    d.frames(3);
    assert_eq!(d.harness.state().session.history.undo.len(), n + 1);
    let after = d.harness.state().session.project.clone();
    assert_ne!(*after, *before);
    d.exec("edit.undo", json!({}));
    assert_eq!(*d.harness.state().session.project, *before);
    d.exec("edit.redo", json!({}));
    assert_eq!(*d.harness.state().session.project, *after);
}

/// The Properties panel's stopwatches animate a layer property (#2358): Tracking (letter
/// spacing) gets keyframes from the Essential Graphics panel itself, a change at another time
/// adds a keyframe there instead of changing the value everywhere, and the stopwatch turns
/// keyframing off again.
#[test]
fn the_tracking_stopwatch_animates_letter_spacing() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.exec("playhead.set", json!({"seconds": 0.0}));
    let r = d.exec("graphics.newText", json!({"text": "Title", "seconds": 4}));
    let clip = r["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    for _ in 0..20 {
        if d.rect("graphics.prop.tracking")[1] < 800.0 {
            break;
        }
        d.ok("ui.scroll", json!({"id": "graphics.prop.scale", "dy": -200.0}));
        d.frames(2);
    }
    let keys = |d: &mut Driver| -> Vec<(i64, f64)> {
        let s = &d.harness.state().session;
        let (_, it) = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap();
        let e = it.effects.iter().find(|e| e.effect == "graphic_text").unwrap();
        e.params.get("tracking").map(|p| p.keyframes.iter().map(|k| (k.time.0, k.value.as_f64().unwrap())).collect()).unwrap_or_default()
    };
    assert!(keys(&mut d).is_empty());
    d.ok("ui.click", json!({"id": "graphics.prop.tracking.stopwatch"}));
    d.frames(2);
    assert_eq!(keys(&mut d).len(), 1, "the stopwatch sets a keyframe at the playhead");
    // two seconds later, drag the Tracking number: a second keyframe, the first stays
    d.exec("playhead.set", json!({"seconds": 2.0}));
    d.frames(2);
    let n = d.rect("graphics.prop.tracking");
    let (cx, cy) = (n[0] + n[2] / 2.0, n[1] + n[3] / 2.0);
    d.ok("ui.drag", json!({"from": {"x": cx, "y": cy}, "to": {"x": cx + 60.0, "y": cy}, "steps": 6}));
    d.frames(4);
    let k = keys(&mut d);
    assert_eq!(k.len(), 2, "{k:?}");
    // the clip starts at 0, where the first keyframe was set, so the second one sits at the playhead
    let playhead = d.harness.state().session.playhead().0;
    assert_eq!((k[0].0, k[1].0), (0, playhead), "the keyframes are where the playhead was: {k:?}");
    assert_eq!(k[0].1, 0.0, "the first keyframe keeps its value: {k:?}");
    assert!(k[1].1 > 10.0, "the new keyframe has the dragged value: {k:?}");
    // letter spacing now animates: halfway between the keyframes the value is in between
    let mid = {
        let s = &d.harness.state().session;
        let (_, it) = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap();
        let e = it.effects.iter().find(|e| e.effect == "graphic_text").unwrap();
        e.param("tracking").unwrap().value_at(filmcraft_time::Tick((k[0].0 + k[1].0) / 2)).as_f64().unwrap()
    };
    assert!(mid > 0.0 && mid < k[1].1, "{mid} between 0 and {}", k[1].1);
    d.ok("ui.click", json!({"id": "graphics.prop.tracking.stopwatch"}));
    d.frames(2);
    assert!(keys(&mut d).is_empty(), "the stopwatch turns keyframing off");
    d.shot("tracking-stopwatch");
}

/// Text panel ▸ Graphics (#1487): the text of every text layer in the sequence, in timeline
/// order, searchable; the timecode goes to the clip and selects the layer, and the text edits in
/// place as one undo step.
#[test]
fn the_text_panels_graphics_tab_lists_and_edits_graphic_text() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let mut clips = Vec::new();
    for (sec, text) in [(6.0, "Closing credits"), (1.0, "Opening title")] {
        d.exec("playhead.set", json!({"seconds": sec}));
        let r = d.exec("graphics.newText", json!({"text": text, "seconds": 2}));
        clips.push(r["clip"].as_u64().unwrap());
    }
    let (credits, title) = (clips[0], clips[1]);
    d.exec("playhead.set", json!({"seconds": 10.0}));
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    d.frames(3);
    let rows = |d: &mut Driver| -> Vec<String> {
        let v = d.ok("ui.elements", json!({"prefix": "text.graphics."}));
        v.as_array().unwrap().iter().filter(|e| e["id"].as_str().unwrap().ends_with(".row")).map(|e| e["label"].as_str().unwrap_or("").to_string()).collect()
    };
    assert_eq!(rows(&mut d), ["Opening title", "Closing credits"], "in timeline order");
    // search
    d.ok("ui.click", json!({"id": "text.graphics.search"}));
    d.ok("ui.type", json!({"text": "CRED"}));
    d.frames(3);
    assert_eq!(rows(&mut d), ["Closing credits"]);
    d.ok("ui.key", json!({"key": "A", "command": true}));
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(3);
    assert_eq!(rows(&mut d).len(), 2);
    // the timecode goes to the clip and selects its layer
    d.ok("ui.click", json!({"id": format!("text.graphics.{credits}.0.goto")}));
    d.frames(3);
    let start = d.harness.state().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(credits)).unwrap().1.start;
    assert_eq!(d.harness.state().session.playhead(), start);
    assert_eq!(d.harness.state().session.state.selection, vec![filmcraft_project::ClipId(credits)]);
    assert_eq!(d.harness.state().session.state.graphic_layers, vec![0]);
    // edit the title's text in place
    let undo0 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    d.ok("ui.click", json!({"id": format!("text.graphics.{title}.0.text")}));
    d.ok("ui.key", json!({"key": "A", "command": true}));
    d.ok("ui.type", json!({"text": "Night Drive"}));
    d.ok("ui.click", json!({"id": "text.graphics.search"}));
    d.frames(3);
    let text = text_param(&mut d, title, "text");
    assert_eq!(text, Some(filmcraft_project::ParamValue::Text("Night Drive".into())));
    assert_eq!(d.exec("history.list", json!({}))["undo"].as_array().unwrap().len(), undo0 + 1, "one undo step");
    assert_eq!(rows(&mut d), ["Night Drive", "Closing credits"]);
    d.shot("text-panel-graphics");
}

/// Lets go of the focused field, as leaving it with the mouse or Tab does.
fn release_focus(d: &mut Driver) {
    let focused = d.harness.ctx.memory(|m| m.focused()).expect("a field has the keyboard");
    d.harness.ctx.memory_mut(|m| m.surrender_focus(focused));
    assert_eq!(d.harness.ctx.memory(|m| m.focused()), None, "the field let go");
}

/// Twenty-four one-line titles on the demo sequence, half a second long, one a second.
fn add_titles(d: &mut Driver) -> Vec<u64> {
    let mut clips = Vec::new();
    for i in 0..24 {
        d.exec("playhead.set", json!({"seconds": i}));
        clips.push(d.exec("graphics.newText", json!({"text": format!("Title {i}"), "seconds": 0.5}))["clip"].as_u64().unwrap());
    }
    d.exec("playhead.set", json!({"seconds": 0.0}));
    clips
}

/// [`add_titles`] with the Graphics tab open and the first title selected.
fn many_titles(d: &mut Driver) -> Vec<u64> {
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let clips = add_titles(d);
    d.exec("graphics.selectLayer", json!({"clip": clips[0], "layers": []}));
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    d.frames(30);
    clips
}

/// Where the row of `clip`'s first layer is: above the list (-1), in view (0) or below it (1).
fn row_place(d: &mut Driver, clip: u64) -> i32 {
    let (panel, search) = (d.rect("panel.Text"), d.rect("text.graphics.search"));
    let (top, bottom) = (search[1] + search[3], panel[1] + panel[3]);
    let row = d.rect(&format!("text.graphics.{clip}.0.row"));
    let center = row[1] + row[3] / 2.0;
    if center < top { -1 } else { i32::from(center >= bottom) }
}

/// Scroll the list with the wheel, far enough to reach its end.
fn scroll_list(d: &mut Driver, dy: f64) {
    let (panel, search) = (d.rect("panel.Text"), d.rect("text.graphics.search"));
    let y = (search[1] + search[3] + panel[1] + panel[3]) / 2.0;
    d.ok("ui.scroll", json!({"x": search[0] + 30.0, "y": y, "dy": dy}));
    d.frames(30);
}

/// Whether the row of `clip`'s layer `layer` is reported as selected (its timecode button is on).
fn row_on(d: &mut Driver, clip: u64, layer: u64) -> bool {
    let r = d.rect(&format!("text.graphics.{clip}.{layer}.goto"));
    let toggled = d
        .harness
        .query_all_by_role(Role::Button)
        .find(|node| node.accesskit_node().toggled().is_some() && (r[1]..r[1] + r[3]).contains(&f64::from(node.rect().center().y)))
        .expect("the layer's timecode button")
        .accesskit_node()
        .toggled();
    toggled == Some(egui::accesskit::Toggled::True)
}

/// Upstream #5537: a graphic that joins the timeline selection is scrolled into view once, without
/// moving the playhead, the keyboard focus or the layer selection.
#[test]
fn graphics_list_reveals_timeline_selection_once_without_moving_focus() {
    let mut d = Driver::demo();
    let clips = many_titles(&mut d);
    let last = clips[23];
    assert_eq!(row_place(&mut d, last), 1, "the last title starts below the list");
    let playhead = d.app().session.playhead();
    let focus = d.harness.ctx.memory(|m| m.focused());
    d.exec("timeline.select", json!({"clips": [last], "add": true}));
    d.frames(30);
    assert_eq!(row_place(&mut d, last), 0, "selection brings the last title into view");
    assert_eq!(d.app().session.playhead(), playhead);
    assert_eq!(d.harness.ctx.memory(|m| m.focused()), focus, "following leaves keyboard focus alone");
    assert!(d.app().session.state.graphic_layers.is_empty(), "following a clip does not select a layer");
    assert!(row_on(&mut d, last, 0));
    scroll_list(&mut d, 2000.0);
    assert_eq!(row_place(&mut d, last), 1, "manual scrolling stays put while selection is unchanged");
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": [last]}));
    d.frames(30);
    assert_eq!(row_place(&mut d, last), 0, "selected again after a deselection, it comes into view again");
}

#[test]
fn graphics_list_follows_the_newest_selection_while_an_earlier_reveal_waits() {
    let mut d = Driver::demo();
    let clips = many_titles(&mut d);
    // a text field holds the keyboard, so the reveal has to wait
    d.ok("ui.click", json!({"id": "text.graphics.search"}));
    d.ok("ui.type", json!({"text": "Title"}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": [clips[5]], "add": true}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": [clips[23]], "add": true}));
    d.frames(30);
    assert_eq!(row_place(&mut d, clips[23]), 1, "nothing scrolls while the search field has the keyboard");
    release_focus(&mut d);
    d.frames(30);
    assert_eq!(row_place(&mut d, clips[23]), 0, "the newest title is in view once the field lets go");
}

#[test]
fn graphics_list_does_not_follow_a_row_chosen_by_editing_it() {
    let mut d = Driver::demo();
    let clips = many_titles(&mut d);
    d.ok("ui.click", json!({"id": format!("text.graphics.{}.0.text", clips[3])}));
    d.frames(5);
    assert_eq!(d.app().session.state.selection, vec![filmcraft_project::ClipId(clips[3])], "focusing the text selects its clip");
    scroll_list(&mut d, -2000.0);
    assert_eq!(row_place(&mut d, clips[3]), -1, "the edited row scrolled out above the list");
    release_focus(&mut d);
    d.frames(30);
    assert_eq!(row_place(&mut d, clips[3]), -1, "leaving the edited row does not scroll back to it");
}

#[test]
fn graphics_list_reveals_a_clip_whose_selected_layer_is_a_shape() {
    let mut d = Driver::demo();
    let clips = many_titles(&mut d);
    let mixed = clips[23];
    let shape = d.exec("graphics.newShape", json!({"clip": mixed, "shape": "ellipse"}))["layer"].as_u64().unwrap() as usize;
    d.exec("graphics.selectLayer", json!({"clip": mixed, "layers": [shape]}));
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(30);
    scroll_list(&mut d, 2000.0);
    assert_eq!(row_place(&mut d, mixed), 1);
    d.exec("timeline.select", json!({"clips": [mixed]}));
    assert_eq!(d.app().session.state.graphic_layers, vec![shape], "the selected shape layer stays selected");
    d.frames(30);
    assert_eq!(row_place(&mut d, mixed), 0, "the clip is revealed although none of its text rows is selected");
}

#[test]
fn graphics_list_follows_what_changed_while_another_tab_was_shown() {
    let mut d = Driver::demo();
    let clips = many_titles(&mut d);
    let last = clips[23];
    d.exec("timeline.select", json!({"clips": [last]}));
    d.frames(30);
    scroll_list(&mut d, 2000.0);
    assert_eq!(row_place(&mut d, last), 1, "the selected title scrolled out below the list");
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    d.frames(30);
    assert_eq!(row_place(&mut d, last), 1, "returning with the same selection keeps the user's scroll position");
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": [last]}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    d.frames(30);
    assert_eq!(row_place(&mut d, last), 0, "the clip selected again while the tab was hidden is brought into view");
}

#[test]
fn graphics_list_follows_a_selection_made_before_the_text_panel_first_opened_on_captions() {
    let mut d = Driver::demo();
    let clips = add_titles(&mut d);
    d.exec("timeline.select", json!({"clips": [clips[23]]}));
    d.frames(3);
    // the Text panel opens for the first time, on its Captions tab
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    d.frames(30);
    assert_eq!(row_place(&mut d, clips[23]), 0);
}

/// A selected graphic clip is marked whole; selected layers narrow it to their own rows, and they
/// belong to the first selected graphic only.
#[test]
fn graphics_list_marks_the_selected_clip_or_its_selected_layers() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let shape = d.exec("graphics.newShape", json!({"shape": "rectangle"}))["clip"].as_u64().unwrap();
    let title = d.exec("graphics.newText", json!({"text": "First layer"}))["clip"].as_u64().unwrap();
    d.exec("graphics.newText", json!({"clip": title, "text": "Second layer"}));
    assert_eq!(d.exec("graphics.newShape", json!({"clip": title, "shape": "ellipse"}))["layer"].as_u64(), Some(2));
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    let rows = |d: &mut Driver| {
        d.frames(3);
        (row_on(d, title, 0), row_on(d, title, 1))
    };
    d.exec("graphics.selectLayer", json!({"clip": title, "layers": [1]}));
    assert_eq!(rows(&mut d), (false, true), "a selected text layer is its own row");
    d.exec("graphics.selectLayer", json!({"clip": title, "layers": []}));
    assert_eq!(rows(&mut d), (true, true), "the clip without a layer is all its rows");
    // a selected shape layer of the clip's own selects none of its text rows
    d.exec("graphics.selectLayer", json!({"clip": title, "layers": [2]}));
    assert_eq!(rows(&mut d), (false, false));
    // a shape-only clip selected first owns the layer selection; the text clip stays whole
    d.exec("graphics.selectLayer", json!({"clip": shape, "layers": [0]}));
    d.exec("timeline.select", json!({"clips": [title], "add": true}));
    assert_eq!(rows(&mut d), (true, true));
}

/// Keyframed text: the Graphics tab shows a clip's text at the clip's start when the playhead is
/// past the clip, and an edit is written there (not at the clip's last frame), so the value shown
/// is the one that changes.
#[test]
fn a_graphics_tab_edit_writes_keyframed_text_where_it_is_shown() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.exec("playhead.set", json!({"seconds": 1.0}));
    let clip = d.exec("graphics.newText", json!({"text": "Start", "seconds": 2}))["clip"].as_u64().unwrap();
    let it = d.harness.state().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
    // animate the text: "Start" at the clip's start, "End" near its end
    d.exec("effects.toggleAnimation", json!({"clip": clip, "effect": "graphic_text", "param": "text"}));
    let late = it.start.0 + (it.duration.0 * 9) / 10;
    d.exec("graphics.set", json!({"clip": clip, "layer": 0, "props": {"text": "End"}, "time": late}));
    // the playhead past the clip: the row shows the start's text
    d.exec("playhead.set", json!({"seconds": 10.0}));
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": format!("text.graphics.{clip}.0.text")}));
    d.ok("ui.key", json!({"key": "A", "command": true}));
    d.ok("ui.type", json!({"text": "Edited"}));
    d.ok("ui.click", json!({"id": "text.graphics.search"}));
    d.frames(3);
    let at = |d: &mut Driver, t: i64| {
        let it = d.harness.state().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
        let mt = it.effect_time_at(filmcraft_time::Tick(t));
        it.effects.iter().find(|e| e.effect == "graphic_text").unwrap().param("text").unwrap().value_at(mt)
    };
    assert_eq!(at(&mut d, it.start.0), filmcraft_project::ParamValue::Text("Edited".into()), "the shown (start) value changed");
    assert_eq!(at(&mut d, late), filmcraft_project::ParamValue::Text("End".into()), "the end keeps its own");
}

/// Click the entry labelled `label` of an open drop-down.
fn pick(d: &mut Driver, label: &str) {
    use egui_kittest::kittest::Queryable;
    let r = d.harness.get_by_label(label).rect();
    d.ok("ui.click", json!({"x": (r.min.x + r.max.x) / 2.0, "y": (r.min.y + r.max.y) / 2.0}));
    d.frames(3);
}

/// Upstream #4625: with several text clips selected, a text property changed in the Properties
/// panel (Font Size, Font) is set on every selected text clip, not only the first one shown
/// there. A clip on a locked track keeps its value, and one undo restores each clip's own size.
#[test]
fn a_text_property_change_applies_to_every_selected_text_clip() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let clips: Vec<u64> = (0..3).map(|i| d.exec("graphics.newText", json!({"text": format!("Title {i}")}))["clip"].as_u64().unwrap()).collect();
    for (clip, size) in clips.iter().zip([60, 80, 90]) {
        d.exec("graphics.set", json!({"clip": clip, "layer": 0, "props": {"size": size}}));
    }
    let locked_track = {
        let q = d.harness.state().session.active_sequence().unwrap();
        q.video_tracks.iter().position(|t| t.items.iter().any(|it| it.id.0 == clips[2])).unwrap()
    };
    d.exec("timeline.setTrack", json!({"track": format!("V{}", locked_track + 1), "locked": true}));
    d.exec("timeline.select", json!({"clips": clips, "linked": false}));
    d.frames(4);
    let size = |d: &mut Driver, clip: u64| text_param(d, clip, "size").and_then(|v| v.as_f64()).unwrap();
    let before = d.harness.state().session.project.clone();
    let n = d.harness.state().session.history.undo.len();
    let r = d.rect("graphics.prop.size");
    d.ok(
        "ui.drag",
        json!({"from": {"x": r[0] + r[2] / 2.0, "y": r[1] + r[3] / 2.0}, "to": {"x": r[0] + r[2] / 2.0 + 80.0, "y": r[1] + r[3] / 2.0}, "steps": 8}),
    );
    d.frames(3);
    let first = size(&mut d, clips[0]);
    assert_ne!(first, 60.0, "the drag changed the size shown in the panel");
    assert_eq!(size(&mut d, clips[1]), first, "the other selected text clip gets the same size");
    assert_eq!(size(&mut d, clips[2]), 90.0, "a clip on a locked track keeps its size");
    assert_eq!(d.harness.state().session.history.undo.len(), n + 1, "the drag is one undo step for every clip");
    d.exec("edit.undo", json!({}));
    assert_eq!(*d.harness.state().session.project, *before, "one undo restores every clip's own size");
    // Font: picking a family in the drop-down sets it on every selected text clip
    let fam = filmcraft_text::families()
        .into_iter()
        .map(|(f, _)| f)
        .find(|f| Some(filmcraft_project::ParamValue::Text(f.clone())) != text_param(&mut d, clips[0], "font"))
        .expect("another family");
    d.ok("ui.click", json!({"id": "graphics.prop.font"}));
    d.frames(3);
    pick(&mut d, &fam);
    for clip in &clips[..2] {
        assert_eq!(text_param(&mut d, *clip, "font"), Some(filmcraft_project::ParamValue::Text(fam.clone())), "clip {clip} has the picked family");
    }
    assert_ne!(text_param(&mut d, clips[2], "font"), Some(filmcraft_project::ParamValue::Text(fam.clone())), "the locked clip keeps its family");
}
