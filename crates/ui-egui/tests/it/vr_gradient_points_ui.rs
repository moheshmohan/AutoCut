//! VR Color Gradients' Point Count in Effect Controls (upstream FilmCraft cf594e629, #6336): only
//! the points the count draws have rows, a point beyond it keeps its values and keys (left out of
//! Select All), and a gradient saved before Point Count existed shows the control without the saved
//! clip being rewritten.
//!
//! Driven headless through the control channel, like the other UI tests.

use std::sync::mpsc::Sender;

use filmcraft_project::{ClipId, Keyframe, ParamValue};
use filmcraft_time::Tick;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::json;

use crate::support::{AppHarness, Drive, builder, demo_session, launch};

struct Driver {
    harness: egui_kittest::Harness<'static, FilmcraftApp>,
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

const FX: &str = "vr_color_gradients";

impl Driver {
    /// The demo project with a VR Color Gradients on its first video clip, the clip selected and
    /// Effect Controls showing.
    fn demo() -> (Self, u64) {
        let (harness, tx) = launch(demo_session(), builder());
        let mut d = Driver { harness, tx };
        d.frames(4);
        let seq = d.exec("sequence.inspect", json!({}));
        let clip = seq["video"][0]["items"][0]["clip"].as_u64().expect("a clip in the demo sequence");
        d.exec("effects.apply", json!({"clips": [clip], "effect": FX}));
        d.exec("timeline.select", json!({"clips": [clip]}));
        d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
        d.frames(3);
        (d, clip)
    }
    /// Whether Effect Controls has a row for the gradient's parameter `param`.
    fn shown(&mut self, param: &str) -> bool {
        self.frames(2);
        let kind = if param == "point_count" {
            "choice"
        } else if param.starts_with('c') {
            "swatch"
        } else {
            "stopwatch"
        };
        let id = format!("effectControls.{FX}.{param}.{kind}");
        let v = self.ok("ui.elements", json!({"prefix": id}));
        v.as_array().unwrap().iter().any(|e| e["id"] == id.as_str())
    }
    fn count(&mut self, clip: u64, value: serde_json::Value) {
        self.exec("effects.setParam", json!({"clip": clip, "effect": FX, "param": "point_count", "value": value}));
    }
    fn effect(&self, clip: u64) -> filmcraft_project::EffectInstance {
        let s = &self.harness.state().session;
        s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects.iter().find(|e| e.effect == FX).unwrap().clone()
    }
}

#[test]
fn rows_follow_the_point_count_and_hidden_points_keep_their_keys() {
    let (mut d, clip) = Driver::demo();
    // a new gradient: three points, as before
    assert!(d.shown("point_count"), "Point Count has a row with an automation id");
    assert!(d.shown("c3") && d.shown("p3_lon") && d.shown("p3_lat"));
    assert!(!d.shown("c4") && !d.shown("p4_lon") && !d.shown("p8_lat"));
    d.count(clip, json!("8"));
    assert!(d.shown("p8_lon") && d.shown("c8"));
    // keys on point 8, then the count drops to one: its rows go, its keys stay and Select All leaves them alone
    for (frame, value) in [(0, 20.0), (25, 80.0)] {
        d.exec("effects.setParam", json!({"clip": clip, "effect": FX, "param": "p8_lon", "value": value, "keyframe": true, "frame": frame}));
    }
    assert_eq!(d.effect(clip).param("p8_lon").unwrap().keyframes.len(), 2);
    let selected = |d: &mut Driver, param: &str| {
        d.ok("ui.set", json!({"focused": "EffectControls"}));
        d.ok("ui.key", json!({"key": "Cmd+A"}));
        d.frames(2);
        let inspect = d.ok("ui.inspect", json!({}));
        inspect["ui"]["keyframe_selection"].as_array().map_or(0, |a| a.iter().filter(|k| k["param"] == param).count())
    };
    assert_eq!(selected(&mut d, "p8_lon"), 2, "Select All takes a shown point's keys");
    d.count(clip, json!(0));
    assert!(d.shown("p1_lat") && !d.shown("c2") && !d.shown("p8_lon"));
    assert_eq!(d.effect(clip).param("p8_lon").unwrap().keyframes.len(), 2, "the hidden point keeps its keys");
    assert_eq!(selected(&mut d, "p8_lon"), 0, "Select All picked the hidden point's keys");
    d.count(clip, json!(7));
    assert!(d.shown("p8_lon"));
    assert_eq!(d.effect(clip).param("p8_lon").unwrap().keyframes.len(), 2);
}

/// A gradient saved before Point Count existed (no Point Count, no points 4 to 8) draws three points;
/// Effect Controls shows Point Count and those three, without writing anything to the clip.
#[test]
fn a_saved_gradient_shows_point_count_without_being_rewritten() {
    let (mut d, clip) = Driver::demo();
    {
        let s = &mut d.harness.state_mut().session;
        let seq = s.state.active_sequence.unwrap();
        let p = std::sync::Arc::make_mut(&mut s.project);
        let (_, it) = p.sequence_mut(seq).unwrap().find_item_mut(ClipId(clip)).unwrap();
        let e = it.effects.iter_mut().find(|e| e.effect == FX).unwrap();
        e.params.remove("point_count");
        for ids in &filmcraft_project::effect::VR_GRADIENT_POINTS[3..] {
            for id in ids {
                e.params.remove(*id);
            }
        }
        // a key the saved file holds on point 3 stays where it is
        e.params.get_mut("p3_lon").unwrap().keyframes = vec![Keyframe::new(Tick::ZERO, ParamValue::Float(10.0))];
    }
    crate::support::step_repaint(&mut d.harness);
    assert!(d.shown("point_count") && d.shown("p3_lon"));
    assert!(!d.shown("p4_lon"));
    let saved = d.effect(clip);
    assert!(saved.param("point_count").is_none() && saved.param("c4").is_none(), "showing the controls rewrote the clip");
    assert_eq!(saved.vr_gradient_point_count(), 3);
    // the first edit stores the parameter
    d.count(clip, json!("5"));
    assert_eq!(d.effect(clip).vr_gradient_point_count(), 5);
    assert!(d.shown("p5_lat"));
}
