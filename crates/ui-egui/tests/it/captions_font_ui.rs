//! Headless UI test of the caption track style strip in the Text panel's Captions tab: picking a
//! family sets the track style's font, and macOS-private (`.`-prefixed) faces are not offered; the
//! Style menu copies a track's style and saves reusable caption style presets.

use std::sync::mpsc::Sender;

use egui_kittest::Harness;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

use crate::support::{AppHarness, Drive, builder, demo_session, launch};

struct Driver {
    harness: Harness<'static, FilmcraftApp>,
    tx: Sender<ControlRequest>,
    // caption style presets are saved in the app data directory; the test's own, removed with it
    _data: tempfile::TempDir,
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
        let mut session = demo_session();
        let data = tempfile::tempdir().expect("temp data dir");
        session.caption_style_presets.set_dir(data.path());
        let (harness, tx) = launch(session, builder());
        let mut d = Driver { harness, tx, _data: data };
        d.frames(4);
        d
    }

    fn style(&mut self, track: u64) -> Value {
        let r = self.ok("engine.execute", json!({"command": "captions.list", "params": {}}));
        r["tracks"].as_array().unwrap().iter().find(|t| t["id"] == json!(track)).expect("track")["style"].clone()
    }

    fn font(&mut self, track: u64) -> String {
        let r = self.ok("engine.execute", json!({"command": "captions.list", "params": {}}));
        let t = r["tracks"].as_array().unwrap().iter().find(|t| t["id"] == json!(track)).expect("track").clone();
        t["style"]["font"].as_str().unwrap().to_string()
    }
}

#[test]
fn caption_font_picker_sets_the_track_font() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let track = d.ok("engine.execute", json!({"command": "captions.newTrack", "params": {"format": "Subtitle"}}))["track"].as_u64().unwrap();
    d.ok("engine.execute", json!({"command": "captions.add", "params": {"track": track, "text": "Hello", "seconds": 1.0}}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.frames(3);
    assert_eq!(d.font(track), "Inter");

    d.ok("ui.click", json!({"id": "text.captions.style.font"}));
    d.frames(3);
    let options = d.ids("text.captions.style.font.option.");
    assert!(!options.is_empty(), "the font list is open");
    assert!(!options.iter().any(|o| o.starts_with("text.captions.style.font.option..")), "private faces offered: {options:?}");
    // with system fonts the list is long: scroll until the bundled serif is on screen
    let serif = "text.captions.style.font.option.Noto Serif";
    for _ in 0..200 {
        let shown = d.ids("text.captions.style.font.option.");
        if shown.iter().any(|o| o == serif) {
            break;
        }
        // wheel over a row in the middle (the edge rows are clipped by the popup)
        let Some(mid) = shown.get(shown.len() / 2) else { break };
        d.ok("ui.scroll", json!({"id": mid, "dy": -120.0}));
        d.frames(2);
    }
    d.ok("ui.click", json!({"id": serif}));
    d.frames(3);
    assert_eq!(d.font(track), "Noto Serif");
}

/// Every text shape on screen, with the colour of its first run.
fn painted_text(d: &Driver) -> Vec<(String, egui::Color32)> {
    fn walk(s: &egui::Shape, out: &mut Vec<(String, egui::Color32)>) {
        match s {
            egui::Shape::Text(t) => {
                if let Some(sec) = t.galley.job.sections.first() {
                    out.push((t.galley.text().to_string(), sec.format.color));
                }
            }
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    d.harness.output().shapes.iter().for_each(|c| walk(&c.shape, &mut out));
    out
}

/// Relative luminance (WCAG) of an opaque colour.
fn luminance(c: egui::Color32) -> f32 {
    let f = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
}

// Regression test for #1072: the Captions tab's "Import captions file…" button label was always
// white, so it vanished against the light grey button in light mode.
#[test]
fn import_captions_button_label_is_legible_in_both_themes() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    for theme in ["dark", "light"] {
        d.ok("ui.set", json!({"theme": theme}));
        d.frames(3);
        assert!(d.ids("text.captions.import").iter().any(|i| i == "text.captions.import"), "{theme}: the empty Captions tab offers the import button");
        let field_bg = d.harness.state().tokens.field_bg;
        let (_, color) = painted_text(&d)
            .into_iter()
            .find(|(text, _)| text.starts_with("Import captions file"))
            .unwrap_or_else(|| panic!("{theme}: the button label is not drawn"));
        let (hi, lo) = (luminance(color).max(luminance(field_bg)), luminance(color).min(luminance(field_bg)));
        let contrast = (hi + 0.05) / (lo + 0.05);
        assert!(contrast >= 4.5, "{theme}: label {color:?} on {field_bg:?} has contrast {contrast:.2}:1");
    }
}

/// The Style menu at the start of the strip: Copy and Paste Track Style, and Save Current Style as
/// Preset…, whose dialog saves the style of the track it was opened for; a saved preset is then
/// one click away in the same menu. AutoCut's animated captions travel with the preset.
#[test]
fn caption_style_menu_copies_and_saves_reusable_styles() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let track = d.ok("engine.execute", json!({"command": "captions.newTrack", "params": {"format": "Subtitle"}}))["track"].as_u64().unwrap();
    d.ok("engine.execute", json!({"command": "captions.setStyle", "params": {"track": track, "size": 42.0}}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.frames(3);

    d.ok("ui.click", json!({"id": "text.captions.style.menu"}));
    d.frames(2);
    assert!(d.ids("text.captions.style.copy").iter().any(|id| id == "text.captions.style.copy"), "copy action appears in the style menu");
    d.ok("ui.click", json!({"id": "text.captions.style.copy"}));
    d.frames(2);
    d.ok("engine.execute", json!({"command": "captions.setStyle", "params": {"track": track, "size": 18.0}}));
    d.ok("ui.click", json!({"id": "text.captions.style.menu"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.paste"}));
    d.frames(3);
    assert_eq!(d.style(track)["size"], json!(42.0), "paste restores the copied style");

    d.ok("engine.execute", json!({"command": "captions.setAnimatedStyle", "params": {"track": track, "preset": "karaoke", "options": {"keywords": ["adipoli"], "keepStyle": true}}}));
    let saved = d.style(track);
    assert!(saved["animated"].is_object(), "{saved}");
    d.ok("ui.click", json!({"id": "text.captions.style.menu"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.preset.openSave"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.preset.name"}));
    d.ok("ui.type", json!({"text": "Broadcast Blue"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.preset.save"}));
    d.frames(3);
    assert!(d.ids("text.captions.style.preset.name").is_empty(), "the dialog closes on Save");
    d.ok("engine.execute", json!({"command": "captions.setAnimatedStyle", "params": {"track": track, "preset": "off"}}));
    d.ok("engine.execute", json!({"command": "captions.setStyle", "params": {"track": track, "size": 22.0}}));
    assert_ne!(d.style(track), saved);
    d.ok("ui.click", json!({"id": "text.captions.style.menu"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.preset.0.apply"}));
    d.frames(3);
    assert_eq!(d.style(track), saved, "the saved style, animated captions included, can be applied again");
    let list = d.ok("engine.execute", json!({"command": "captions.stylePreset.list", "params": {}}));
    assert_eq!(list["presets"][0]["name"], json!("Broadcast Blue"));
}

/// The strip's outline controls set the active track's style only, a drag of its number fields
/// commits the value where it ended even when the pointer rested first.
#[test]
fn caption_outline_controls_and_drags_that_rest() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let new = |d: &mut Driver| d.ok("engine.execute", json!({"command": "captions.newTrack", "params": {"format": "Subtitle"}}))["track"].as_u64().unwrap();
    let (other, track) = (new(&mut d), new(&mut d));
    d.ok("engine.execute", json!({"command": "captions.setStyle", "params": {"track": track, "outline": 0.0}}));
    d.ok("engine.execute", json!({"command": "captions.add", "params": {"track": track, "text": "Hello", "seconds": 1.0}}));
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.frames(4);
    let untouched = d.style(other);
    let element = |d: &mut Driver, id: &str| {
        let v = d.ok("ui.elements", json!({"prefix": id}));
        v.as_array().unwrap().iter().find(|e| e["id"] == id).unwrap_or_else(|| panic!("no {id}")).clone()
    };
    for key in ["outlineWidth", "outlineColor"] {
        assert_eq!(element(&mut d, &format!("text.captions.style.{key}"))["enabled"], false, "{key}: no outline yet");
    }
    d.ok("ui.click", json!({"id": "text.captions.style.outline"}));
    d.frames(3);
    assert_eq!(d.style(track)["outline"], json!(2.0));

    for (key, field) in [("outlineWidth", "outline"), ("size", "size")] {
        let before = d.style(track)[field].as_f64().unwrap();
        let r: Vec<f32> =
            element(&mut d, &format!("text.captions.style.{key}"))["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap() as f32).collect();
        let from = egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        let to = from + egui::vec2(40.0, 0.0);
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        d.harness.input_mut().events.extend([egui::Event::PointerMoved(from), button(from, true)]);
        d.frames(1);
        for i in 1..=8 {
            d.harness.input_mut().events.push(egui::Event::PointerMoved(from.lerp(to, i as f32 / 8.0)));
            d.frames(1);
        }
        // the pointer rests, then lets go
        d.frames(3);
        d.harness.input_mut().events.push(button(to, false));
        d.frames(3);
        let after = d.style(track)[field].as_f64().unwrap();
        assert!(after > before + 2.0, "{key}: {before} to {after}");
    }
    assert_eq!(d.style(other), untouched);

    d.ok("ui.click", json!({"id": "text.captions.style.outline"}));
    d.frames(3);
    assert_eq!(d.style(track)["outline"], json!(0.0));
}
