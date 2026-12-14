//! The Audio Track Mixer's input meter while a voice-over records (AV352): once a frame the meters
//! take the input's peaks since the last frame (`voiceover::post_input_meter`), so with Meter
//! Input(s) Only the armed track's meter follows the microphone; before, nothing posted them and
//! it stayed at the floor. A stand-in input reports the peaks a device input measures
//! (`AudioInput::take_peaks`) and counts the looks.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;

use egui_kittest::Harness;
use filmcraft_engine::voiceover::{AudioInput, InputFormat, SyntheticInput};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use filmcraft_ui_egui::panels::mixer::INPUT_METER;
use serde_json::json;

use crate::support::{AppHarness, Drive, builder, demo_session, launch};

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
    /// The meters' state (`strip → [level, peak]` per channel, dBFS), as the Mixer keeps it.
    fn meters(&self) -> std::collections::HashMap<u64, Vec<[f32; 2]>> {
        let (_, meters): (u64, std::collections::HashMap<u64, Vec<[f32; 2]>>) =
            self.harness.ctx.data(|d| d.get_temp(egui::Id::new("mixer-meters"))).unwrap_or_default();
        meters
    }

    /// The label of the automation element `id` (a meter's reads `Meter <dB> / <dB> dB`).
    fn label(&mut self, id: &str) -> String {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == id).unwrap_or_else(|| panic!("no element {id}: {v}")).clone();
        e["label"].as_str().unwrap().to_string()
    }
}

/// The synthetic input, measuring fixed peaks as a device input measures its own.
struct Peaks {
    input: SyntheticInput,
    looks: Arc<AtomicUsize>,
}

impl AudioInput for Peaks {
    fn devices(&self) -> Vec<String> {
        self.input.devices()
    }
    fn channels(&self, device: &str) -> u16 {
        self.input.channels(device)
    }
    fn start(&mut self, device: &str, sample_rate: u32) -> Result<InputFormat, String> {
        self.input.start(device, sample_rate)
    }
    fn read(&mut self, frames: usize) -> Vec<Vec<f32>> {
        self.input.read(frames)
    }
    fn take_peaks(&mut self) -> Vec<f32> {
        self.looks.fetch_add(1, Ordering::SeqCst);
        vec![0.5, 0.25]
    }
    fn discard(&mut self) {
        self.input.discard()
    }
    fn stop(&mut self) {
        self.input.stop()
    }
}

#[test]
fn the_input_meter_follows_the_input_while_recording() {
    let (harness, tx) = launch(demo_session(), builder());
    let mut d = Driver { harness, tx };
    d.frames(4);
    d.ok("ui.set", json!({"workspace": "Audio"}));
    let looks = Arc::new(AtomicUsize::new(0));
    d.app().session.voiceover.input = Some(Box::new(Peaks { input: SyntheticInput::clicks(), looks: looks.clone() }));
    // Meter Input(s) Only, with A1 armed: A1's meter shows the recording input
    d.ok("ui.menu.invoke", json!({"id": "mixer.meterInputOnly", "params": {"on": true}}));
    d.exec("mixer.setStrip", json!({"strip": "A1", "recordArm": true}));
    d.frames(4);
    assert_eq!(looks.load(Ordering::SeqCst), 0, "not recording: the input's peaks are not taken");
    assert!(!d.meters().contains_key(&INPUT_METER), "{:?}", d.meters());
    assert!(d.label("mixer.A1.meter").contains("-90.0"), "idle: {}", d.label("mixer.A1.meter"));

    d.exec("audio.voiceover.start", json!({"track": "A1", "time": 0, "preroll": 0}));
    d.frames(4);
    let taken = looks.load(Ordering::SeqCst);
    assert!((3..=8).contains(&taken), "the peaks are taken once a frame: {taken} times in 4 frames");
    let input = d.meters().get(&INPUT_METER).cloned().unwrap_or_default();
    let level = |c: usize| input.get(c).map_or(-90.0, |m| m[0]);
    assert!((level(0) - 20.0 * 0.5f32.log10()).abs() < 0.05 && (level(1) - 20.0 * 0.25f32.log10()).abs() < 0.05, "the input meter: {input:?}");
    let label = d.label("mixer.A1.meter");
    assert!(label.contains("-6.0") && !label.contains("-90.0"), "the armed track's meter follows the input: {label}");

    let dir = std::env::temp_dir().join(format!("filmcraft-input-meter-ui-{}", std::process::id()));
    d.exec("audio.voiceover.stop", json!({"seconds": 1, "dir": dir, "discard": true}));
    let stopped = looks.load(Ordering::SeqCst);
    d.frames(4);
    assert_eq!(looks.load(Ordering::SeqCst), stopped, "stopped: the peaks are no longer taken");
    let _ = std::fs::remove_dir_all(&dir);
}
