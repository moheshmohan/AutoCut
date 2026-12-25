//! Headless UI tests of the Edit Marker dialog (upstream #3023, #1435): double-clicking a marker
//! on the Timeline ruler opens it, Done applies the fields in one undo step, Cancel changes
//! nothing; Add Marker on a marker opens that marker instead of stacking another (upstream
//! 98d72eb35). The real `FilmcraftApp` under `egui_kittest`, driven over the control channel.

use std::sync::mpsc::{Sender, channel};

use egui_kittest::Harness;
use filmcraft_project::{ItemId, Label};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::json;

use crate::support::{AppHarness, Drive, demo_session};

struct Driver {
    harness: Harness<'static, FilmcraftApp>,
    tx: Sender<ControlRequest>,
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
        let harness = Harness::builder().with_size(egui::vec2(1600.0, 980.0)).with_step_dt(1.0 / 60.0).with_max_steps(10_000).build_eframe(move |_cc| app);
        let mut d = Driver { harness, tx };
        d.frames(4);
        d
    }

    /// Bind `keys` to `command`.
    fn bind(&mut self, command: &str, keys: &str) {
        self.exec("shortcuts.set", json!({"command": command, "keys": keys}));
        self.frames(2);
    }

    fn key(&mut self, key: &str) {
        self.ok("ui.key", json!({"key": key}));
        self.frames(3);
    }

    fn focus(&mut self, panel: &str) {
        self.ok("ui.set", json!({"focused": panel}));
        self.frames(2);
    }

    fn has_element(&mut self, id: &str) -> bool {
        self.ok("ui.elements", json!({"prefix": id})).as_array().is_some_and(|v| v.iter().any(|e| e["id"] == id))
    }

    fn marker(&self, id: u64) -> filmcraft_project::Marker {
        self.harness.state().session.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == id).unwrap().clone()
    }

    /// One new marker at 2 s (the demo has others), and the Timeline focused.
    fn setup(&mut self) -> u64 {
        self.ok("ui.set", json!({"focused": "Timeline"}));
        let id = self.exec("markers.add", json!({"time": filmcraft_time::Tick::from_seconds_f64(2.0).0, "name": "First"}))["marker"].as_u64().unwrap();
        self.frames(4);
        id
    }

    fn click(&mut self, id: &str, count: u64) {
        self.ok("ui.click", json!({"id": id, "count": count}));
        self.frames(2);
    }

    fn type_into(&mut self, id: &str, text: &str) {
        self.click(id, 3);
        self.ok("ui.type", json!({"text": text}));
        self.frames(2);
    }
}

#[test]
fn double_clicking_a_marker_opens_the_dialog_and_ok_applies_the_fields() {
    let mut d = Driver::demo();
    let id = d.setup();
    let undo_before = d.harness.state().session.history.undo.len();
    assert!(!d.has_element("markerProperties.apply"), "no dialog before the double-click");
    d.click(&format!("timeline.marker.{id}"), 1);
    assert!(!d.has_element("markerProperties.apply"), "one click only moves the playhead");
    d.click(&format!("timeline.marker.{id}"), 2);
    assert!(d.has_element("markerProperties.apply"), "a double-click opens Edit Marker");
    d.type_into("markerProperties.name", "Renamed");
    d.type_into("markerProperties.comment", "A note");
    d.click("markerProperties.apply", 1);
    assert!(!d.has_element("markerProperties.apply"), "Done closes the dialog");
    let m = d.marker(id);
    assert_eq!((m.name.as_str(), m.comment.as_str()), ("Renamed", "A note"));
    assert_eq!(d.harness.state().session.history.undo.len(), undo_before + 1, "one Done is one undo step");
}

#[test]
fn cancel_leaves_the_marker_alone() {
    let mut d = Driver::demo();
    let id = d.setup();
    let before = d.marker(id);
    d.click(&format!("timeline.marker.{id}"), 2);
    d.type_into("markerProperties.name", "Nope");
    d.click("markerProperties.cancel", 1);
    assert!(!d.has_element("markerProperties.cancel"));
    assert_eq!(d.marker(id), before);
}

/// Renaming a marker keeps a duration the dialog cannot show exactly: one that is not a whole number
/// of frames, and one beyond the duration control's range.
#[test]
fn ok_keeps_a_duration_that_was_not_edited() {
    for ticks in [|frame: i64| frame * 10 + 1, |frame: i64| frame * 20_000_000] {
        let mut d = Driver::demo();
        let id = d.setup();
        let frame = d.harness.state().session.sequence_rate().tick_of(1).0;
        let want = filmcraft_time::Tick(ticks(frame));
        d.harness
            .state_mut()
            .session
            .edit_sequence("Set duration", |q, _, _| {
                q.markers.iter_mut().filter(|m| m.id.0 == id).for_each(|m| m.duration = want);
                Ok(())
            })
            .expect("set the duration");
        d.click(&format!("timeline.marker.{id}"), 2);
        d.type_into("markerProperties.name", "Renamed");
        d.click("markerProperties.apply", 1);
        let m = d.marker(id);
        assert_eq!((m.name.as_str(), m.duration), ("Renamed", want), "only the name changed");
    }
}

fn sequence_markers(d: &Driver) -> usize {
    d.harness.state().session.active_sequence().unwrap().markers.len()
}

/// Add Marker on the frame of a marker opens that marker's Edit Marker dialog instead of putting a
/// second marker on top of it (upstream 98d72eb35): from the key, the Timeline's button and the
/// Program monitor's.
#[test]
fn add_marker_on_a_marker_opens_its_dialog() {
    let mut d = Driver::demo();
    let id = d.setup();
    let before = sequence_markers(&d);
    for how in ["key", "timeline.toggle.marker", "program.transport.markers.add"] {
        let at = d.marker(id).start;
        d.harness.state_mut().session.set_playhead(at);
        d.ok("ui.set", json!({"focused": "Timeline"}));
        if how == "key" {
            d.ok("ui.key", json!({"key": "M"}));
            d.frames(2);
        } else {
            d.click(how, 1);
        }
        assert_eq!(d.harness.state().ui.marker_properties.as_ref().map(|m| m.marker), Some(id), "{how}: the marker's dialog");
        assert_eq!(sequence_markers(&d), before, "{how}: no second marker");
        d.harness.state_mut().ui.marker_properties = None;
        d.frames(2);
    }
    // a null time is no time to Add Marker, so the playhead's marker opens, and the reply names it
    let at = d.marker(id).start;
    d.harness.state_mut().session.set_playhead(at);
    let reply = d.ok("ui.menu.invoke", json!({"command": "markers.add", "params": {"time": null}}));
    d.frames(2);
    assert_eq!(reply, json!({"dialog": "editMarker", "marker": id}));
    assert_eq!(d.harness.state().ui.marker_properties.as_ref().map(|m| m.marker), Some(id));
    assert_eq!(sequence_markers(&d), before, "no second marker");
    d.harness.state_mut().ui.marker_properties = None;
    d.frames(2);
    // a script's markers.add is not a key or a button: it adds the marker it asks for
    let reply = d.ok("engine.execute", json!({"command": "markers.add", "params": {"name": "Second"}}));
    d.frames(2);
    assert!(reply["marker"].as_u64().is_some_and(|m| m != id), "{reply}");
    assert!(d.harness.state().ui.marker_properties.is_none(), "no dialog");
    assert_eq!(sequence_markers(&d), before + 1);
}

/// Two markers already stacked on one frame: Add Marker opens the one drawn on top, the later one.
#[test]
fn add_marker_on_stacked_markers_opens_the_top_one() {
    let mut d = Driver::demo();
    let first = d.setup();
    let at = d.marker(first).start;
    let top = d.exec("markers.add", json!({"time": at.0, "name": "Top"}))["marker"].as_u64().unwrap();
    d.frames(2);
    let before = sequence_markers(&d);
    d.harness.state_mut().session.set_playhead(at);
    d.ok("ui.key", json!({"key": "M"}));
    d.frames(2);
    assert_eq!(d.harness.state().ui.marker_properties.as_ref().map(|m| m.marker), Some(top), "the marker drawn on top");
    assert_eq!(sequence_markers(&d), before, "no third marker");
}

/// Off a marker Add Marker adds one, and a time given to it always adds, even on a marker.
#[test]
fn add_marker_off_a_marker_or_with_a_time_adds_one() {
    let mut d = Driver::demo();
    let id = d.setup();
    let before = sequence_markers(&d);
    let at = d.marker(id).start;
    let rate = d.harness.state().session.sequence_rate();
    d.harness.state_mut().session.set_playhead(at + rate.frame_duration());
    d.ok("ui.key", json!({"key": "M"}));
    d.frames(2);
    assert_eq!(sequence_markers(&d), before + 1, "a frame later is off the marker");
    assert!(d.harness.state().ui.marker_properties.is_none());
    d.ok("ui.menu.invoke", json!({"command": "markers.add", "params": {"time": at.0}}));
    d.frames(2);
    assert_eq!(sequence_markers(&d), before + 2, "a time given adds");
    assert!(d.harness.state().ui.marker_properties.is_none());
}

/// The Source monitor's Add Marker does the same with the clip's markers.
#[test]
fn add_marker_in_the_source_monitor_on_a_marker_opens_its_dialog() {
    use filmcraft_ui_egui::panels::marker_properties::Owner;
    let mut d = Driver::demo();
    d.exec("source.open", json!({"item": 5}));
    d.frames(4);
    let id = d.exec("markers.add", json!({"target": "source"}))["marker"].as_u64().unwrap();
    d.frames(2);
    let count = |d: &Driver| filmcraft_engine::clip_ops::source_view(&d.harness.state().session, filmcraft_project::ItemId(5)).unwrap().markers.len();
    let before = count(&d);
    d.click("source.transport.markers.add", 1);
    let draft = d.harness.state().ui.marker_properties.as_ref().map(|m| (m.marker, m.owner));
    assert_eq!(draft, Some((id, Owner::Source(5))), "the clip marker's dialog");
    assert_eq!(count(&d), before, "no second marker on the clip");
}

#[test]
fn a_bound_color_key_adds_its_marker_at_the_playhead_and_undo_takes_it_away() {
    let mut d = Driver::demo();
    d.bind("markers.add.mango", "Shift+F9");
    let playhead = d.harness.state().session.sequence_rate().tick_of(40);
    d.exec("playhead.set", json!({"time": playhead.0}));
    d.focus("Timeline");
    let before = d.harness.state().session.active_sequence().unwrap().markers.clone();
    d.key("Shift+F9");
    let after = d.harness.state().session.active_sequence().unwrap().markers.clone();
    assert_eq!(after.len(), before.len() + 1, "the key adds one marker");
    let added = after.iter().find(|m| !before.iter().any(|b| b.id == m.id)).unwrap();
    assert_eq!(added.color, Label::Mango);
    assert_eq!(added.start, d.harness.state().session.playhead());
    d.exec("edit.undo", json!({}));
    assert_eq!(d.harness.state().session.active_sequence().unwrap().markers, before, "Undo takes it away");
}

/// On a marker's frame a color key opens that marker's Edit Marker dialog, as M does, instead of
/// stacking a second marker there.
#[test]
fn a_bound_color_key_on_a_marker_opens_its_dialog_like_add_marker() {
    let mut d = Driver::demo();
    d.bind("markers.add.mango", "Shift+F9");
    let existing = d.exec("markers.add", json!({"frame": 30}))["marker"].as_u64().unwrap();
    let at = d.harness.state().session.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == existing).unwrap().start;
    d.harness.state_mut().session.set_playhead(at);
    d.focus("Timeline");
    let before = d.harness.state().session.active_sequence().unwrap().markers.clone();
    d.key("Shift+F9");
    assert_eq!(d.harness.state().ui.marker_properties.as_ref().map(|m| m.marker), Some(existing), "the marker's dialog opens");
    assert_eq!(d.harness.state().session.active_sequence().unwrap().markers, before, "no second marker");
    // a color command refuses a `color` of its own there too, instead of opening the dialog
    d.harness.state_mut().ui.marker_properties = None;
    d.frames(2);
    let reply = d.call("ui.menu.invoke", json!({"id": "markers.add.mango", "params": {"color": "Blue"}}));
    d.frames(2);
    assert_ne!(reply["ok"], json!(true), "{reply}");
    assert!(d.harness.state().ui.marker_properties.is_none(), "no dialog");
    assert_eq!(d.harness.state().session.active_sequence().unwrap().markers, before, "no marker");
}

#[test]
fn a_bound_color_key_marks_the_source_clip_when_source_has_focus() {
    let mut d = Driver::demo();
    d.bind("markers.add.teal", "Shift+F9");
    d.exec("source.open", json!({"item": 5}));
    d.focus("Source");
    let sequence = d.harness.state().session.active_sequence().unwrap().clone();
    let source_markers = |d: &Driver| filmcraft_engine::clip_ops::source_view(&d.harness.state().session, ItemId(5)).unwrap().markers;
    let before = source_markers(&d);
    d.key("Shift+F9");
    let after = source_markers(&d);
    assert_eq!(after.len(), before.len() + 1, "the Source clip gets the marker");
    assert!(after.iter().any(|m| m.color == Label::Teal && !before.iter().any(|b| b.id == m.id)));
    assert_eq!(d.harness.state().session.active_sequence().unwrap(), &sequence, "the sequence does not");
}

/// Markers ▸ Add Colored Marker shows the label names of Settings ▸ Labels.
#[test]
fn the_add_colored_marker_menu_shows_label_names_from_settings() {
    let mut d = Driver::demo();
    let item = |d: &Driver| {
        let items = filmcraft_ui_egui::menus::menu_items_for(&d.harness.state().session);
        items.into_iter().find(|i| i.id == "markers.add.rose").expect("Markers, Add Colored Marker, Rose")
    };
    assert_eq!(item(&d).label, "Rose");
    assert_eq!(item(&d).path, ["Markers", "Add Colored Marker"]);
    d.harness.state_mut().session.prefs.labels.colors.get_mut("rose").unwrap().name = "Hero shot".into();
    assert_eq!(item(&d).label, "Hero shot");
}
