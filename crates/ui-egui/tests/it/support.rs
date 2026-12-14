//! What the UI test modules shared by copying: the real `FilmcraftApp` headless under
//! `egui_kittest`, driven through the JSON control channel (`docs/control-protocol.md`).
//!
//! Each module keeps its own `Driver` (its fields and the helpers that are its own) and implements
//! [`Drive`] for it, naming its harness and its control channel; the frame stepping and the
//! request round trip live here once. A module whose `Driver` needs another version of one of the
//! shared methods writes it in its `impl Drive`, so the shared methods use that one too. Frames
//! are stepped as eframe does: synthetic input queued by `ui.click`/`ui.key` moves into the next
//! frame's `RawInput` through the app's own `raw_input_hook`.
//!
//! The separate binary `robustness_ui.rs` includes it too (`#[path = "it/support.rs"]`) and uses
//! only part of it.
#![allow(dead_code)]

use std::sync::mpsc::{Sender, channel};

use egui_kittest::{Harness, HarnessBuilder};
use filmcraft_engine::Session;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

/// The harness every scripted test drives.
pub type AppHarness = Harness<'static, FilmcraftApp>;

/// A fresh session with the demo project open.
pub fn demo_session() -> Session {
    let mut session = Session::default();
    session.execute("file.openDemoProject", json!({})).expect("demo project");
    session
}

/// The usual harness: a 1600×980 window that may take up to 10 000 steps to settle.
pub fn builder() -> HarnessBuilder<FilmcraftApp> {
    Harness::builder().with_size(egui::vec2(1600.0, 980.0)).with_max_steps(10_000)
}

/// The app on `session`, listening on a control channel, in a harness built by `b`; returns the
/// harness and the channel's sender.
pub fn launch(session: Session, b: HarnessBuilder<FilmcraftApp>) -> (AppHarness, Sender<ControlRequest>) {
    let (tx, rx) = channel();
    let app = FilmcraftApp::new(session).with_control(rx);
    (b.build_eframe(move |_cc| app), tx)
}

/// One frame, feeding queued synthetic input like eframe's `raw_input_hook`.
pub fn step(h: &mut AppHarness) {
    let ctx = h.ctx.clone();
    let mut raw = std::mem::take(h.input_mut());
    eframe::App::raw_input_hook(h.state_mut(), &ctx, &mut raw);
    *h.input_mut() = raw;
    h.step();
}

/// [`step`] with a repaint requested: direct engine edits in a harness do not wake the event loop.
pub fn step_repaint(h: &mut AppHarness) {
    let ctx = h.ctx.clone();
    let mut raw = std::mem::take(h.input_mut());
    eframe::App::raw_input_hook(h.state_mut(), &ctx, &mut raw);
    *h.input_mut() = raw;
    ctx.request_repaint();
    h.step();
}

/// A test module's driver: its harness and control channel, and the requests made through them.
pub trait Drive {
    /// The harness the app runs in.
    fn harness(&mut self) -> &mut AppHarness;

    /// The sender of the app's control channel.
    fn sender(&self) -> &Sender<ControlRequest>;

    /// Run `n` frames, feeding queued synthetic input like eframe's `raw_input_hook`.
    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            step(self.harness());
        }
    }

    /// Send a control request and run frames until it is answered (at most 600).
    fn call(&mut self, method: &str, params: Value) -> Value {
        let (req, reply) = ControlRequest::new(method, params.clone());
        self.sender().send(req).unwrap();
        for _ in 0..600 {
            self.frames(1);
            if let Ok(v) = reply.try_recv() {
                return v;
            }
        }
        panic!("no reply to {method} {params}");
    }

    /// [`Drive::call`] that must succeed; returns `result`.
    fn ok(&mut self, method: &str, params: Value) -> Value {
        let v = self.call(method, params.clone());
        assert_eq!(v["ok"], json!(true), "{method} {params} failed: {v}");
        v["result"].clone()
    }

    /// Run an engine command through the control channel (`engine.execute`); returns its result.
    fn exec(&mut self, command: &str, params: Value) -> Value {
        self.ok("engine.execute", json!({"command": command, "params": params}))
    }

    /// The app under test.
    fn app(&mut self) -> &mut FilmcraftApp {
        self.harness().state_mut()
    }

    /// The automation ids registered under `prefix` (`ui.elements`).
    fn ids(&mut self, prefix: &str) -> Vec<String> {
        let v = self.ok("ui.elements", json!({"prefix": prefix}));
        v.as_array().unwrap().iter().filter_map(|e| e["id"].as_str().map(str::to_string)).collect()
    }

    /// Whether a widget with automation id `id` is registered.
    fn has(&mut self, id: &str) -> bool {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        v.as_array().unwrap().iter().any(|e| e["id"] == json!(id))
    }
}
