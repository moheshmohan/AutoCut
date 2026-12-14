//! The Properties panel scrolls (#1322): with a short panel the Audio section and the speed button
//! sit below the fold, and the mouse wheel has to bring them into view.

use std::sync::mpsc::{Sender, channel};

use egui_kittest::Harness;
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
    fn top(&mut self, id: &str) -> Option<f64> {
        self.frames(2);
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array()?.iter().find(|e| e["id"] == id)?;
        e["rect"].as_array()?.get(1)?.as_f64()
    }
}

#[test]
fn properties_panel_scrolls_to_its_lower_sections() {
    let session = demo_session();
    let (tx, rx) = channel();
    let app = FilmcraftApp::new(session).with_control(rx);
    let harness = Harness::builder().with_size(egui::vec2(1600.0, 560.0)).with_max_steps(10_000).build_eframe(move |_cc| app);
    let mut d = Driver { harness, tx };
    d.frames(4);
    let seq = d.ok("engine.execute", json!({"command": "sequence.inspect", "params": {}}));
    let clip = seq["video"][0]["items"][0]["clip"].as_u64().expect("first video clip");
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [clip]}}));
    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    d.frames(3);
    let before = d.top("properties.speed").expect("the speed button is laid out");
    d.ok("ui.scroll", json!({"id": "panel.Properties", "dy": -2000.0}));
    d.frames(3);
    let after = d.top("properties.speed").expect("the speed button is still laid out");
    assert!(after < before - 20.0, "the wheel scrolls the panel: {before} -> {after}");
}
