//! Headless UI tests of Export mode (M6.5): the settings column and summary, the Preset Manager
//! (search, favourites, save, apply), the export queue panel (send, reorder, cancel, start, retry),
//! the Export button and the header's Quick Export popup.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `export-*.png` there; without it no GPU is needed.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};

use egui::accesskit::{Live, Role};
use egui_kittest::Harness;
use egui_kittest::kittest::{By, NodeT, Queryable};
use filmcraft_engine::Session;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

use crate::support::{AppHarness, Drive, builder};

struct Driver {
    harness: Harness<'static, FilmcraftApp>,
    tx: Sender<ControlRequest>,
    snapshots: Option<PathBuf>,
    dir: PathBuf,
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
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/export-tests").join(format!("ui-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        s.export_presets.set_dir(&dir.join("data"));
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(s).with_control(rx);
        let snapshots = std::env::var_os("FILMCRAFT_UI_SNAPSHOT_DIR").map(PathBuf::from);
        let mut b = builder();
        if snapshots.is_some() {
            b = b.wgpu();
        }
        let harness = b.build_eframe(move |_cc| app);
        let mut d = Driver { harness, tx, snapshots, dir };
        d.frames(4);
        d
    }

    fn path(&self, name: &str) -> String {
        self.dir.join(name).to_string_lossy().to_string()
    }

    fn click(&mut self, id: &str) {
        self.ok("ui.click", json!({"id": id}));
        self.frames(3);
    }

    fn queue(&mut self) -> Vec<Value> {
        self.exec("export.queue.list", json!({}))["items"].as_array().unwrap().clone()
    }

    /// Step frames until `done` holds (the app advances the queue and jobs every frame).
    fn wait_until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let t0 = std::time::Instant::now();
        while !done(self) {
            assert!(t0.elapsed().as_secs() < 300, "timed out waiting for {what}");
            self.frames(2);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn snapshot(&mut self, name: &str) {
        let Some(dir) = self.snapshots.clone() else { return };
        self.frames(2);
        match self.harness.render() {
            Ok(img) => {
                std::fs::create_dir_all(&dir).unwrap();
                img.save(dir.join(format!("{name}.png"))).unwrap();
            }
            Err(e) => eprintln!("snapshot {name} skipped: {e}"),
        }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn export_mode_settings_and_summary() {
    let mut d = Driver::new("settings");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(4);
    for id in [
        "export.fileName",
        "export.location",
        "export.preset",
        "export.preset.more",
        "export.format",
        "export.section.video",
        "export.section.audio",
        "export.section.multiplexer",
        "export.video.matchSize",
        "export.video.bitrateMode",
        "export.video.hardwareEncoding",
        "export.video.maxQuality",
        "export.audio.sampleRate",
        "export.range",
        "export.scaling",
        "export.summary",
        "export.estimate",
        "export.sendToQueue",
        "export.button",
        "export.queue.start",
    ] {
        assert!(d.has(id), "{id}");
    }
    // the default preset and the file name from the sequence
    let st = d.ok("ui.inspect", json!({}))["ui"]["export"].clone();
    assert_eq!(st["preset"], filmcraft_engine::export::presets::DEFAULT_PRESET);
    assert!(!st["fileName"].as_str().unwrap().is_empty());
    // a 4K preset shows in the summary
    d.ok("ui.set", json!({"export": {"preset": "YouTube 2160p 4K Ultra HD"}}));
    d.frames(3);
    let sum = d.ok("ui.elements", json!({"prefix": "export.summary"}))[0]["label"].as_str().unwrap().to_string();
    assert!(sum.contains("3840x2160"), "{sum}");
    // editing a setting turns the preset into Custom
    d.click("export.video.maxQuality");
    // collapse Video and Audio so Effects is on screen
    d.click("export.section.video");
    d.click("export.section.audio");
    d.click("export.section.effects");
    assert_eq!(d.app().ui.export.preset, "Custom");
    assert!(d.app().ui.export.settings.max_render_quality);
    // Effects section widgets
    assert!(d.has("export.effects.loudness") && d.has("export.effects.timecodeOverlay"));
    d.click("export.effects.loudness");
    assert!(d.app().ui.export.settings.effects.loudness.enabled);
    assert!(d.has("export.effects.loudness.target"));
    d.snapshot("export-mode");
}

#[test]
fn the_status_bar_and_the_queue_show_the_time_left() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use filmcraft_engine::Job;
    use filmcraft_engine::export_tools::QueueStatus;
    let mut d = Driver::new("eta");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(3);
    d.exec(
        "export.queue.add",
        json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": d.path("eta.wav"), "range": "custom", "startSeconds": 0.0, "endSeconds": 0.25}),
    );
    // a job at 25 %, doing 50 units a second: 750 left, 15 s (readings from the near future, because
    // the app reads the real clock, which is then behind them)
    let job = Job { id: 900, label: "Exporting".into(), progress: Default::default(), result: Default::default() };
    job.progress.total.store(1000, Ordering::Relaxed);
    let t0 = web_time::Instant::now() + Duration::from_secs(60);
    for i in 0..=50u64 {
        job.progress.done.store(i * 5, Ordering::Relaxed);
        job.progress.eta_at(t0 + Duration::from_millis(i * 100));
    }
    d.app().session.jobs.push(job);
    {
        let item = &mut d.app().session.export_queue.items[0];
        item.status = QueueStatus::Encoding;
        item.job = Some(900);
    }
    d.frames(4);
    // the status bar says it next to the percentage, and agents read it from the same label
    let label = d.ok("ui.elements", json!({"prefix": "status.job.progress"}))[0]["label"].as_str().unwrap().to_string();
    assert_eq!(label, "25% · 15 s left");
    // the queue item has it too
    let item = d.queue().into_iter().next().unwrap();
    assert!((item["etaSeconds"].as_f64().unwrap() - 15.0).abs() < 0.5, "{item}");
    assert_eq!(item["status"], "encoding");
    d.snapshot("export-eta");
}

#[test]
fn h265_shows_the_h264_family_controls_without_the_h264_only_ones() {
    use filmcraft_engine::export::{ExportSettings, Format};
    let mut d = Driver::new("h265");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(4);
    // H.264, the default: profile, level and the hardware checkbox
    for id in ["export.video.profile", "export.video.level", "export.video.hardwareEncoding", "export.video.bitrateMode"] {
        assert!(d.has(id), "H.264: {id}");
    }
    d.app().ui.export.settings = ExportSettings { format: Format::Hevc, ..Default::default() };
    d.frames(4);
    for id in [
        "export.video.bitrateMode",
        "export.video.target",
        "export.video.max",
        "export.video.keyframeOn",
        "export.section.multiplexer",
        "export.section.audio",
        "export.audio.sampleRate",
    ] {
        assert!(d.has(id), "H.265: {id}");
    }
    // Main is its only profile, the level is the encoder's choice, and hardware is the only encoder
    for id in ["export.video.profile", "export.video.level", "export.video.hardwareEncoding"] {
        assert!(!d.has(id), "H.265 has no {id}");
    }
    let sum = d.ok("ui.elements", json!({"prefix": "export.summary"}))[0]["label"].as_str().unwrap().to_string();
    assert!(sum.contains("HEVC Main") && sum.contains("Target 20.00 Mbps"), "{sum}");
    // headless there is no hardware encoder: H.265 says so where the format is chosen (a preset
    // can still name it), and its entry in the Format list is greyed out with the same reason
    assert!(!filmcraft_engine::export::available(Format::Hevc), "no NVENC / VideoToolbox probe is registered here");
    let why = d.ok("ui.elements", json!({"prefix": "export.format.unavailable"}))[0]["label"].as_str().unwrap().to_string();
    assert!(why.contains("hardware encoder") && why.contains("H.265") && why.contains("H.264 or ProRes"), "{why}");
    d.click("export.format");
    let hevc = Format::ALL.iter().position(|f| *f == Format::Hevc).unwrap();
    let entries = d.ok("ui.elements", json!({"prefix": format!("export.format.option.{hevc}")}));
    assert_eq!(entries[0]["label"], "H.265 (HEVC)", "{entries}");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.snapshot("export-h265");
}

#[test]
fn preset_manager_search_favourite_save_apply() {
    let mut d = Driver::new("manager");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(3);
    d.click("export.preset.more");
    assert!(d.app().ui.export.manager.is_some(), "Preset Manager opens");
    for id in ["presetManager.search", "presetManager.favoritesOnly", "presetManager.ok", "presetManager.cancel", "presetManager.import", "presetManager.save"]
    {
        assert!(d.has(id), "{id}");
    }
    // search
    d.ok("ui.set", json!({"export": {"manager": {"query": "prores"}}}));
    d.frames(3);
    assert!(d.has("presetManager.item.Apple ProRes 422 LT"));
    assert!(!d.has("presetManager.item.YouTube 1080p Full HD"), "filtered out");
    // favourite with the star
    d.click("presetManager.favorite.Apple ProRes 422 LT");
    assert!(d.app().session.export_presets.is_favorite("Apple ProRes 422 LT"));
    d.ok("ui.set", json!({"export": {"manager": {"query": "", "favoritesOnly": true}}}));
    d.frames(3);
    assert!(d.has("presetManager.item.Apple ProRes 422 LT"));
    assert!(!d.has("presetManager.item.Apple ProRes 422 HQ"));
    d.snapshot("export-preset-manager");
    // save the current settings as a user preset
    d.ok("ui.set", json!({"export": {"manager": {"favoritesOnly": false, "saveName": "My Review"}}}));
    d.frames(2);
    d.click("presetManager.save");
    assert!(d.app().session.export_presets.find("My Review").is_some());
    assert!(d.dir.join("data/export-presets.json").exists(), "persisted in the data directory");
    // select + OK applies
    d.ok("ui.set", json!({"export": {"manager": {"query": "422 LT"}}}));
    d.frames(2);
    d.click("presetManager.item.Apple ProRes 422 LT");
    d.click("presetManager.ok");
    assert!(d.app().ui.export.manager.is_none(), "closed on OK");
    assert_eq!(d.app().ui.export.preset, "Apple ProRes 422 LT");
    assert_eq!(d.app().ui.export.settings.format, filmcraft_engine::export::Format::ProRes);
    assert_eq!(d.app().ui.export.settings.prores_profile, "lt");
    // delete the user preset through the manager
    d.click("export.preset.more");
    d.ok("ui.set", json!({"export": {"manager": {"selected": "My Review"}}}));
    d.frames(2);
    d.click("presetManager.delete");
    assert!(d.app().session.export_presets.find("My Review").is_none());
    d.click("presetManager.cancel");
    assert!(d.app().ui.export.manager.is_none());
}

#[test]
fn queue_panel_send_reorder_cancel_start_retry() {
    let mut d = Driver::new("queue");
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    let set = |d: &mut Driver, name: &str| {
        d.ok(
            "ui.set",
            json!({"export": {"preset": "Waveform Audio 48 kHz 16-bit", "location": loc, "fileName": name, "range": "custom", "customStart": 0.0, "customEnd": 0.25}}),
        );
        d.frames(2);
        d.click("export.sendToQueue");
    };
    set(&mut d, "q1");
    set(&mut d, "q2");
    set(&mut d, "q3");
    let ids: Vec<u64> = d.queue().iter().map(|i| i["id"].as_u64().unwrap()).collect();
    assert_eq!(ids.len(), 3);
    assert_eq!(d.queue()[0]["preset"], "Waveform Audio 48 kHz 16-bit");
    d.frames(2);
    // reorder: the first one down, the last one up
    d.click(&format!("export.queue.item.{}.down", ids[0]));
    d.click(&format!("export.queue.item.{}.up", ids[2]));
    let order: Vec<u64> = d.queue().iter().map(|i| i["id"].as_u64().unwrap()).collect();
    assert_eq!(order, [ids[1], ids[2], ids[0]]);
    // cancel the second item before starting
    d.click(&format!("export.queue.item.{}.cancel", ids[2]));
    assert_eq!(d.queue().iter().find(|i| i["id"] == ids[2]).unwrap()["status"], "cancelled");
    d.snapshot("export-queue");
    d.click("export.queue.start");
    d.wait_until("the queue", |d| !d.app().session.export_queue.is_active());
    let st: Vec<(u64, String)> = d.queue().iter().map(|i| (i["id"].as_u64().unwrap(), i["status"].as_str().unwrap().to_string())).collect();
    assert_eq!(st, [(ids[1], "done".into()), (ids[2], "cancelled".into()), (ids[0], "done".into())]);
    assert!(Path::new(&d.path("q1.wav")).exists() && Path::new(&d.path("q2.wav")).exists());
    assert!(!Path::new(&d.path("q3.wav")).exists());
    // retry the cancelled one from its row
    d.frames(2);
    d.click(&format!("export.queue.item.{}.retry", ids[2]));
    d.wait_until("the retry", |d| !d.app().session.export_queue.is_active());
    assert_eq!(d.queue().iter().find(|i| i["id"] == ids[2]).unwrap()["status"], "done");
    assert!(Path::new(&d.path("q3.wav")).exists());
    // clear finished
    d.frames(2);
    d.click("export.queue.clear");
    assert!(d.queue().is_empty());
}

/// AV548: the name filled in from the sequence is numbered when the queue already has it; a name
/// the user typed is refused instead, with the reason in the status bar.
#[test]
fn queued_exports_never_share_a_file() {
    let mut d = Driver::new("unique-names");
    let folder = d.dir.to_string_lossy().to_string();
    d.ok("ui.set", json!({"mode": "export", "export": {"preset": "Waveform Audio 48 kHz 16-bit", "location": folder}}));
    d.frames(2);
    let sequence = d.app().ui.export.file_name.clone();
    let names = |d: &mut Driver| -> Vec<String> {
        d.queue().iter().map(|i| Path::new(i["path"].as_str().unwrap()).file_stem().unwrap().to_string_lossy().to_string()).collect()
    };
    d.click("export.sendToQueue");
    d.click("export.sendToQueue");
    assert_eq!(names(&mut d), [sequence.clone(), format!("{sequence}_2")]);
    d.ok("ui.set", json!({"export": {"fileName": "delivery"}}));
    d.click("export.sendToQueue");
    assert_eq!(d.app().ui.status, "Added to the export queue");
    d.click("export.sendToQueue");
    assert_eq!(names(&mut d).len(), 3, "the second `delivery` would write over the first");
    let status = d.app().ui.status.clone();
    assert!(status.contains("delivery.wav") && status.contains("queued export 3"), "{status}");
}

/// AV552 (upstream FilmCraft #5536): Export mode and Quick Export show the Default Output Folder
/// of Settings ▸ General, and follow it until a folder is chosen in them.
#[test]
fn export_panels_follow_the_preference_until_each_folder_is_chosen() {
    let mut d = Driver::new("default-output-folder");
    d.ok("ui.set", json!({"mode": "export", "export": {"fileName": "delivery"}}));
    d.frames(3);
    let fallback = d.app().ui.export.location.clone();
    let first = d.path("first renders");
    let picked = first.clone();
    d.app().hooks.pick_folder = Some(Box::new(move || Some(picked.clone())));
    d.ok("ui.menu.invoke", json!({"id": "app.settings.general"}));
    d.frames(4);
    assert!(d.harness.query_all(By::new().role(Role::TextInput)).any(|node| node.accesskit_node().label().as_deref() == Some("Default Output Folder")));
    d.click("settings.general.defaultOutputFolder.browse");
    assert_eq!(d.app().ui.export.location, fallback, "Settings still holds a draft");
    d.click("settings.ok");
    assert_eq!(d.app().ui.export.location, first);
    d.click("export.sendToQueue");
    let queued = d.queue();
    assert_eq!(Path::new(queued[0]["path"].as_str().unwrap()).parent(), Some(Path::new(&first)));

    d.click("header.quickExport");
    d.ok("ui.set", json!({"export": {"quickPath": "teaser", "quickPreset": "Waveform Audio 48 kHz 16-bit"}}));
    d.frames(2);
    assert_eq!(PathBuf::from(&d.app().ui.export.quick_path), Path::new(&first).join("teaser.wav"));
    let second = d.path("second renders");
    let key = "general.defaultOutputFolder";
    d.exec("prefs.set", json!({"key": key, "value": second}));
    d.frames(3);
    assert_eq!(d.app().ui.export.location, second);
    assert_eq!(PathBuf::from(&d.app().ui.export.quick_path), Path::new(&second).join("teaser.wav"));

    let explicit = d.path("chosen");
    let quick = Path::new(&explicit).join("trailer.wav");
    d.ok("ui.set", json!({"export": {"location": explicit, "quickPath": quick}}));
    d.exec("prefs.set", json!({"key": key, "value": ""}));
    d.frames(3);
    assert_eq!(d.app().ui.export.location, explicit);
    assert_eq!(PathBuf::from(&d.app().ui.export.quick_path), quick);
}

/// AV552: with the preference empty the folder is worked out once, as before: opening another
/// project does not move it.
#[test]
fn an_empty_default_output_folder_leaves_the_location_alone() {
    let mut d = Driver::new("no-default-output-folder");
    let project = |d: &Driver, name: &str| Some(Path::new(&d.path(name)).join("edit.fcproj").to_string_lossy().to_string());
    let one = d.path("one");
    d.app().session.path = project(&d, "one");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(3);
    assert_eq!(d.app().ui.export.location, one);
    d.app().session.path = project(&d, "two");
    d.ok("ui.set", json!({"export": {"fileName": "other"}}));
    d.frames(3);
    assert_eq!(d.app().ui.export.location, one);
}

/// AV553 (upstream FilmCraft #5548): Export mode says when the export would lose captions, and its
/// button burns them in; the keyboard goes on to Send to Queue.
#[test]
fn export_offers_to_burn_captions_that_would_be_omitted() {
    let mut d = Driver::new("caption-omission");
    let track = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
    d.exec("captions.add", json!({"track": track, "seconds": 3, "durationSeconds": 1, "text": "Title in range"}));
    let folder = d.path("");
    d.ok("ui.set", json!({"mode": "export", "export": {"location": folder, "fileName": "captioned"}}));
    d.frames(3);
    let warning = "export.captions.warning";
    assert!(d.has(warning));
    d.snapshot("export-caption-notice");

    d.ok("ui.set", json!({"export": {"range":"custom","customStart":0.0,"customEnd":2.0}}));
    d.frames(3);
    assert!(!d.has(warning), "the cue is outside the export range");
    d.ok("ui.set", json!({"export": {"customStart":2.5,"customEnd":3.5,"settings":{"captionSidecar":"srt"}}}));
    d.frames(3);
    assert!(!d.has(warning), "the preset is exporting a caption sidecar");
    d.ok("ui.set", json!({"export": {"settings":{"captionSidecar":null,"embedCaptions":true}}}));
    d.frames(3);
    assert!(!d.has(warning), "the captions are embedded in the video stream");

    d.exec("captions.setTrack", json!({"track":track,"enabled":false}));
    d.ok("ui.set", json!({"export": {"settings":{"embedCaptions":false}}}));
    d.frames(3);
    assert!(!d.has(warning), "the cue is on a hidden track");
    d.exec("captions.setTrack", json!({"track":track,"enabled":true}));
    d.frames(3);
    assert!(d.has(warning));
    assert!(!d.app().ui.export.settings.burn_captions, "the warning leaves the omission choice alone");
    let notice_id = d.harness.get_by_label("Captions in this range will be omitted.").accesskit_node().id();
    let burn = "Burn Captions Into Video";
    d.harness.get_by_role_and_label(Role::Button, burn).focus();
    d.frames(3);
    assert!(d.harness.get_by_role_and_label(Role::Button, burn).is_focused());
    d.harness.key_press(egui::Key::Enter);
    d.frames(3);
    assert!(!d.has(warning));
    assert!(d.harness.get_by_role_and_label(Role::Button, "Send to Queue").is_focused(), "focus stays with the export controls");
    let notice = d.harness.get_by_label("Caption burning is enabled.").accesskit_node();
    assert_eq!(notice.id(), notice_id, "the existing live region announces the setting change");
    assert_eq!(notice.live(), Live::Polite);
    d.harness.key_press(egui::Key::Enter);
    d.frames(3);
    let queued = &d.app().session.export_queue.items[0].settings;
    assert!(queued.burn_captions, "the action reaches the queued video export");
    assert!(queued.caption_sidecar.is_none() && !queued.embed_captions);
}

/// AV553: a sidecar holds the first track and the video stream the first enabled one, so the text
/// on another enabled track still warns; burning draws them all.
#[test]
fn caption_notices_follow_the_text_that_export_keeps() {
    let mut d = Driver::new("caption-notices");
    let warning = "export.captions.warning";
    let burning = "Caption burning is enabled.";
    d.ok("ui.set", json!({"mode": "export", "export": {"range":"custom","customStart":2.5,"customEnd":3.5,"settings":{"burnCaptions":true}}}));
    d.frames(3);
    assert!(d.harness.query_by_label(burning).is_none(), "no captions, so burning has nothing to report");

    // new tracks are inserted on top, so the track created last is the sidecar's
    let second = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
    let first = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
    d.exec("captions.add", json!({"track": second, "seconds": 3, "durationSeconds": 1, "text": "Second track"}));
    d.frames(3);
    assert!(d.harness.query_by_label(burning).is_some(), "burning draws the second track");

    for (kept, burnt) in [
        (json!({"burnCaptions":false,"captionSidecar":"srt"}), "the sidecar holds only the first track"),
        (json!({"burnCaptions":false,"embedCaptions":true}), "only the first enabled track is embedded"),
    ] {
        d.ok("ui.set", json!({"export": {"settings": kept}}));
        d.frames(3);
        assert!(d.has(warning), "{burnt}");
        d.click("export.captions.burn");
        let settings = &d.app().ui.export.settings;
        assert!(settings.burn_captions && settings.caption_sidecar.is_none() && !settings.embed_captions, "burning replaces it, as the Captions menu does");
    }
    d.exec("captions.add", json!({"track": first, "seconds": 3, "durationSeconds": 1, "text": "First track"}));
    d.exec("captions.setTrack", json!({"track": second, "enabled": false}));
    for settings in [json!({"burnCaptions":false,"captionSidecar":"srt"}), json!({"captionSidecar":null,"embedCaptions":true})] {
        d.ok("ui.set", json!({"export": {"settings": settings}}));
        d.frames(3);
        assert!(!d.has(warning), "the only visible text is kept: {settings}");
    }
    // the first track off: the one embedded is the first *enabled* one, the sidecar's is still the first
    d.exec("captions.setTrack", json!({"track": second, "enabled": true}));
    d.exec("captions.setTrack", json!({"track": first, "enabled": false}));
    d.frames(3);
    assert!(!d.has(warning), "the second track is the one embedded");
    d.ok("ui.set", json!({"export": {"settings": {"embedCaptions":false,"captionSidecar":"srt"}}}));
    d.frames(3);
    assert!(d.has(warning));
}

#[test]
fn export_button_and_quick_export_popup() {
    let mut d = Driver::new("quick");
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    d.ok("ui.set", json!({"export": {"preset": "Waveform Audio 48 kHz 24-bit", "location": loc, "fileName": "button", "range": "custom", "customStart": 0.0, "customEnd": 0.5}}));
    d.frames(2);
    d.click("export.button");
    let out = d.path("button.wav");
    d.wait_until("the export", |_| std::fs::metadata(&out).map(|m| m.len() >= 44 + 24_000 * 6).unwrap_or(false));
    // Quick Export: header button → popup with presets → Export
    d.exec("markers.markIn", json!({"seconds": 0.0}));
    d.exec("markers.markOut", json!({"seconds": 0.2}));
    d.click("header.quickExport");
    assert!(d.app().ui.export.quick_open);
    for id in ["quickExport.path", "quickExport.go", "quickExport.preset.Match Source – Adaptive High Bitrate", "quickExport.preset.YouTube 1080p Full HD"] {
        assert!(d.has(id), "{id}");
    }
    d.snapshot("export-quick");
    d.click("quickExport.preset.Match Source – Adaptive Low Bitrate");
    d.frames(2);
    let quick = d.path("quick.mp4");
    d.ok("ui.set", json!({"export": {"quickPath": quick}}));
    d.frames(2);
    d.click("quickExport.go");
    assert!(!d.app().ui.export.quick_open, "closes on Export");
    d.wait_until("quick export", |d| d.app().session.jobs.iter().all(|j| j.progress.finished.load(std::sync::atomic::Ordering::Relaxed)));
    assert!(Path::new(&quick).exists(), "{quick}");
    assert_eq!(d.app().session.export_queue.quick_preset.as_deref(), Some("Match Source – Adaptive Low Bitrate"));
    // the popup closes with its Close button too
    d.click("header.quickExport");
    assert!(d.app().ui.export.quick_open);
    d.click("quickExport.close");
    assert!(!d.app().ui.export.quick_open);
}

#[test]
fn quick_export_file_name_can_be_typed_and_the_folder_link_opens_the_save_dialog() {
    use std::sync::{Arc, Mutex};
    let mut d = Driver::new("quick-location");
    d.exec("markers.markIn", json!({"seconds": 0.0}));
    d.exec("markers.markOut", json!({"seconds": 0.2}));
    d.click("header.quickExport");
    d.ok("ui.set", json!({"export": {"quickPreset": "Waveform Audio 48 kHz 16-bit"}}));
    d.frames(2);
    let start = PathBuf::from(&d.app().ui.export.quick_path);
    assert_eq!(start.extension().unwrap(), "wav", "{start:?}");
    // emptying the file name to retype it keeps what is typed instead of refilling the old name
    d.click("quickExport.path");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(2);
    d.ok("ui.type", json!({"text": "renamed"}));
    d.frames(2);
    let typed = PathBuf::from(&d.app().ui.export.quick_path);
    assert_eq!(typed, start.parent().unwrap().join("renamed.wav"));
    // the folder link asks the save dialog, seeded with the whole path; cancelling changes nothing
    let asked: Arc<Mutex<Vec<(Vec<String>, String)>>> = Arc::default();
    let answer: Arc<Mutex<Option<String>>> = Arc::default();
    let (log, reply) = (asked.clone(), answer.clone());
    d.app().hooks.pick_save_as = Some(Box::new(move |_, exts, suggested| {
        log.lock().unwrap().push((exts.iter().map(|e| e.to_string()).collect(), suggested.to_string()));
        reply.lock().unwrap().clone()
    }));
    d.click("quickExport.location");
    assert_eq!(asked.lock().unwrap().clone(), [(vec!["wav".to_string()], typed.to_string_lossy().to_string())]);
    assert_eq!(PathBuf::from(&d.app().ui.export.quick_path), typed);
    assert!(d.app().ui.export.quick_open, "the popup stays open");
    // a chosen path is applied and shown; another format's extension follows the preset
    *answer.lock().unwrap() = Some(d.path("picked.mp4"));
    d.click("quickExport.location");
    let picked = d.path("picked.wav");
    assert_eq!(d.app().ui.export.quick_path, picked);
    let shown = d.ok("ui.elements", json!({"prefix": "quickExport.location"}))[0]["label"].as_str().unwrap().to_string();
    assert_eq!(shown, d.dir.to_string_lossy());
    d.snapshot("export-quick-location");
    d.click("quickExport.go");
    d.wait_until("quick export", |d| d.app().session.jobs.iter().all(|j| j.progress.finished.load(std::sync::atomic::Ordering::Relaxed)));
    assert!(Path::new(&d.path("picked.wav")).exists(), "{}", d.app().ui.status);
}

#[test]
fn export_mode_file_name_can_be_emptied_and_retyped() {
    let mut d = Driver::new("file-name");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(3);
    d.click("export.fileName");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(2);
    d.ok("ui.type", json!({"text": "Final"}));
    d.frames(2);
    assert_eq!(d.app().ui.export.file_name, "Final");
}

/// Sample Size lists every size (16, 24, 32 bit and 32 bit float) the way Audio Format lists every
/// codec: what the chosen audio format and container cannot store is shown greyed out and cannot
/// be picked, and a size that stops being available (float after switching to FLAC) becomes
/// 32-bit integer.
#[test]
fn sample_size_lists_every_size_and_greys_out_what_the_format_cannot_store() {
    use filmcraft_engine::export::{AudioCodec, ExportSettings, Format, SampleFormat};
    let mut d = Driver::new("sample-size");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(4);
    // collapse Video so the Audio section sits under the format
    d.click("export.section.video");
    d.app().ui.export.settings = ExportSettings { format: Format::Wav, ..Default::default() };
    d.frames(4);
    let sizes = ["16 bit", "24 bit", "32 bit", "32 bit float"];
    let open_sizes = |d: &mut Driver| {
        if !d.has("export.audio.bits.option.0") {
            d.click("export.audio.bits");
        }
        for (i, label) in sizes.iter().enumerate() {
            let id = format!("export.audio.bits.option.{i}");
            let e = d.ok("ui.elements", json!({"prefix": id}));
            assert_eq!(e.as_array().and_then(|a| a.iter().find(|e| e["id"] == json!(id))).map(|e| e["label"].clone()), Some(json!(label)), "{id}");
        }
    };

    // WAV: all four; pick 32 bit float
    open_sizes(&mut d);
    d.snapshot("export-sample-size-wav");
    d.click("export.audio.bits.option.3");
    assert_eq!(d.app().ui.export.settings.audio.sample_format(), SampleFormat::Float32);

    // FLAC: float is greyed out, so the float choice becomes 32-bit integer and clicking float
    // changes nothing
    d.app().ui.export.settings.format = Format::Flac;
    d.frames(4);
    assert_eq!(d.app().ui.export.settings.audio_codec(), AudioCodec::Flac);
    assert_eq!(d.app().ui.export.settings.audio.sample_format(), SampleFormat::Int32);
    open_sizes(&mut d);
    d.snapshot("export-sample-size-flac");
    d.click("export.audio.bits.option.3");
    assert_eq!(d.app().ui.export.settings.audio.sample_format(), SampleFormat::Int32, "32 bit float is not available for FLAC");
    if d.has("export.audio.bits.option.0") {
        d.click("export.audio.bits");
    }
    d.click("export.audio.bits");
    d.click("export.audio.bits.option.1");
    assert_eq!(d.app().ui.export.settings.audio.sample_format(), SampleFormat::Int24);

    // MXF: integer PCM only
    d.app().ui.export.settings = ExportSettings { format: Format::MxfOp1a, ..Default::default() };
    d.frames(4);
    open_sizes(&mut d);
    d.snapshot("export-sample-size-mxf");
    d.click("export.audio.bits.option.3");
    assert!(!d.app().ui.export.settings.audio.float, "32 bit float is not available for MXF");
    if d.has("export.audio.bits.option.0") {
        d.click("export.audio.bits");
    }

    // QuickTime PCM (ProRes): all four again
    d.app().ui.export.settings = ExportSettings { format: Format::ProRes, ..Default::default() };
    d.frames(4);
    open_sizes(&mut d);
    d.click("export.audio.bits.option.3");
    assert_eq!(d.app().ui.export.settings.audio.sample_format(), SampleFormat::Float32);
    d.snapshot("export-sample-size-prores");
}

/// The Export preview plays, steps and scrubs within the range (Space too, even with Source
/// focused), without changing the export settings or the project.
#[test]
fn export_preview_plays_steps_and_scrubs_without_changing_settings() {
    use filmcraft_ui_egui::dock::PanelKind;
    let mut d = Driver::new("preview");
    d.ok("ui.set", json!({"mode":"export"}));
    d.frames(2);
    d.ok("ui.set", json!({"export":{"range":"custom","customStart":2.0,"customEnd":4.0}}));
    d.frames(2);
    assert_eq!(d.app().ui.export.range, "custom");
    let settings = serde_json::to_value(&d.app().ui.export.settings).unwrap();
    let project = serde_json::to_value(&d.app().session.project).unwrap();
    let dirty = d.app().session.is_dirty();
    d.click("export.preview.first");
    let rate = d.app().session.sequence_rate();
    assert_eq!(d.app().session.playhead(), rate.snap(filmcraft_engine::time::Tick::from_seconds_f64(2.0)));
    d.click("export.preview.stepForward");
    assert_eq!(rate.frame_at(d.app().session.playhead()), rate.frame_at(filmcraft_engine::time::Tick::from_seconds_f64(2.0)) + 1);
    d.click("export.preview.stepBack");
    d.click("export.preview");
    d.app().ui.focused = PanelKind::Source;
    d.ok("ui.key", json!({"key":"Space"}));
    assert!(d.app().playback.playing);
    assert!(!d.app().source_playback.clock.playing);
    d.click("export.preview.toggle");
    assert!(!d.app().playback.playing);
    let elements = d.ok("ui.elements", json!({"prefix":"export.preview.scrub"}));
    let rect = elements[0]["rect"].as_array().unwrap();
    let x = rect[0].as_f64().unwrap();
    let y = rect[1].as_f64().unwrap() + rect[3].as_f64().unwrap() / 2.0;
    let w = rect[2].as_f64().unwrap();
    d.ok("ui.drag", json!({"from":{"x":x+12.0,"y":y},"to":{"x":x+w*0.65,"y":y},"steps":8}));
    assert!(d.app().session.playhead().seconds() > 2.5);
    assert!(d.app().session.playhead().seconds() < 4.0);
    assert!(!d.app().playback.playing);
    d.click("export.preview.last");
    assert_eq!(rate.frame_at(d.app().session.playhead()), rate.frame_at(filmcraft_engine::time::Tick::from_seconds_f64(4.0) - filmcraft_engine::time::Tick(1)));
    assert_eq!(serde_json::to_value(&d.app().ui.export.settings).unwrap(), settings);
    assert_eq!(serde_json::to_value(&d.app().session.project).unwrap(), project);
    assert_eq!(d.app().session.is_dirty(), dirty);
    d.snapshot("export-preview-controls");
    // Audio-only exports keep navigation and audition available without requesting picture.
    d.app().ui.export.settings.format = filmcraft_engine::export::Format::Wav;
    d.frames(3);
    d.click("export.preview.first");
    assert!(d.has("export.preview.scrub"));
    d.snapshot("export-preview-audio");
}

/// A range change that leaves the playing frame outside stops playback at the new start, and the
/// preview never shows a cached picture from outside the new range meanwhile.
#[test]
fn export_preview_range_change_stops_at_the_new_start() {
    let mut d = Driver::new("preview-range-change");
    d.ok("ui.set", json!({"mode":"export"}));
    d.ok("ui.set", json!({"export":{"range":"custom","customStart":0.0,"customEnd":10.0}}));
    d.click("export.preview.first");
    d.wait_until("initial preview picture", |d| d.app().texture_key("export-preview").is_some_and(|key| key.frame == 0));
    d.click("export.preview.toggle");
    assert!(d.app().playback.playing);
    let project = serde_json::to_value(&d.app().session.project).unwrap();
    let undo = d.app().session.undo_mark();
    let dirty = d.app().session.is_dirty();
    d.ok("ui.set", json!({"export":{"customStart":8.0,"customEnd":10.0}}));
    d.frames(3);
    assert!(!d.app().playback.playing);
    let rate = d.app().session.sequence_rate();
    assert_eq!(d.app().session.playhead(), rate.snap(filmcraft_engine::time::Tick::from_seconds_f64(8.0)));
    assert_eq!(serde_json::to_value(&d.app().session.project).unwrap(), project);
    assert_eq!(d.app().session.undo_mark(), undo);
    assert_eq!(d.app().session.is_dirty(), dirty);
    let first = rate.frame_at(filmcraft_engine::time::Tick::from_seconds_f64(8.0));
    assert!(d.app().texture_key("export-preview").is_none_or(|key| key.frame >= first));
    d.wait_until("new range preview picture", |d| d.app().texture_key("export-preview").is_some_and(|key| key.frame == first));
    d.snapshot("export-preview-range-change");
}

/// After an export, Export mode offers Upload to Google Photos for the file: disabled, with the
/// reason as its label and status line, while Google Photos is not connected; once it is, a click
/// runs `photos.upload` as a job and the status line ends with a link to the new item.
#[test]
fn upload_to_google_photos_after_an_export() {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    use filmcraft_engine::Job;
    use filmcraft_engine::photos::PhotosUploader;

    struct Fake {
        ready: Mutex<Result<(), String>>,
        uploads: Mutex<Vec<String>>,
    }
    impl PhotosUploader for Fake {
        fn ready(&self) -> Result<(), String> {
            self.ready.lock().unwrap().clone()
        }
        fn upload(&self, path: &str, _: Option<&str>, p: &filmcraft_engine::export::Progress) -> Result<Value, String> {
            self.uploads.lock().unwrap().push(path.to_string());
            p.done.store(p.total.load(Ordering::Relaxed), Ordering::Relaxed);
            Ok(json!({"mediaItemId": "M1", "productUrl": "https://photos.google.com/lr/photo/M1"}))
        }
    }
    let not_connected = "Google Photos is not connected: run `filmcraft-cli photos auth --upload`";
    let fake = Arc::new(Fake { ready: Mutex::new(Err(not_connected.into())), uploads: Mutex::new(Vec::new()) });
    let mut d = Driver::new("upload");
    d.app().session.photos = Some(fake.clone());
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(3);
    assert!(!d.has("export.uploadGooglePhotos"), "nothing exported yet");

    // a finished export on disk
    let out = d.path("Showcase.mp4");
    std::fs::write(&out, b"not really a movie").unwrap();
    let report = filmcraft_engine::export::Report { path: out.clone(), frames: 1, seconds: 0.1, bytes: 18, render_fps: 10.0, ..Default::default() };
    let job = Job { id: 41, label: "Export Showcase.mp4".into(), progress: Default::default(), result: Arc::new(Mutex::new(Some(Ok(report)))) };
    job.progress.finished.store(true, Ordering::Relaxed);
    d.app().session.jobs.push(job);
    d.app().session.export_offline.insert(41, Default::default());
    d.frames(3);

    let element = |d: &mut Driver, id: &str| d.ok("ui.elements", json!({"prefix": id})).as_array().unwrap().iter().find(|e| e["id"] == json!(id)).cloned();
    let button = element(&mut d, "export.uploadGooglePhotos").expect("the upload button");
    assert_eq!((button["enabled"].as_bool(), button["label"].as_str()), (Some(false), Some(not_connected)), "{button}");
    let status = element(&mut d, "export.upload.status").expect("the reason");
    assert_eq!(status["label"], not_connected);
    d.click("export.uploadGooglePhotos");
    assert!(fake.uploads.lock().unwrap().is_empty(), "a disabled button uploads nothing");

    // connected: the click uploads this export as a job, and the status line follows it
    *fake.ready.lock().unwrap() = Ok(());
    d.frames(3);
    let button = element(&mut d, "export.uploadGooglePhotos").unwrap();
    assert_eq!((button["enabled"].as_bool(), button["label"].as_str()), (Some(true), Some("Upload to Google Photos")), "{button}");
    d.click("export.uploadGooglePhotos");
    let job = d.app().ui.export.publishing.upload_job.expect("the upload job");
    assert_eq!(d.app().ui.export.publishing.upload_path, out);
    d.wait_until("the upload", |d| d.app().session.jobs.iter().any(|j| j.id == job && j.progress.finished.load(Ordering::Relaxed)));
    d.frames(3);
    assert_eq!(*fake.uploads.lock().unwrap(), [out.as_str()]);
    assert_eq!(element(&mut d, "export.upload.status").unwrap()["label"], "Uploaded to Google Photos");
    assert_eq!(element(&mut d, "export.upload.open").unwrap()["label"], "https://photos.google.com/lr/photo/M1");
    let listed = d.exec("jobs.list", json!({}));
    let entry = listed.as_array().unwrap().iter().find(|j| j["id"] == json!(job)).cloned().unwrap();
    assert_eq!(entry["upload"]["mediaItemId"], "M1", "{entry}");
    d.snapshot("export-upload-google-photos");
}

/// Captions ▸ Export Options offers Embed in Output File for H.264 and H.265 only: choosing it
/// turns `embed_captions` on; another format takes the choice (and the setting) away.
#[test]
fn captions_can_be_embedded_in_h26x_exports() {
    use filmcraft_engine::export::Format;
    let mut d = Driver::new("embedcc");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(4);
    d.click("export.section.video");
    d.click("export.section.audio");
    if !d.has("export.captions.mode") {
        d.click("export.section.captions");
    }
    assert!(d.has("export.captions.mode"));
    d.click("export.captions.mode");
    assert!(d.has("export.captions.mode.option.3"), "H.264 offers embedding");
    d.click("export.captions.mode.option.3");
    let s = &d.app().ui.export.settings;
    assert!(s.embed_captions && !s.burn_captions && s.caption_sidecar.is_none());
    let label = d.ok("ui.elements", json!({"prefix": "export.captions.mode"}))[0]["label"].as_str().unwrap().to_string();
    assert_eq!(label, "Embed in Output File");
    // ProRes cannot carry them: the option and the setting go
    d.app().ui.export.settings.format = Format::ProRes;
    d.frames(4);
    assert!(!d.app().ui.export.settings.embed_captions);
    d.click("export.captions.mode");
    assert!(d.has("export.captions.mode.option.2") && !d.has("export.captions.mode.option.3"));
}

/// Uncompressed QuickTime shows its Pixel Format (upstream FilmCraft #1827), and a caption sidecar
/// can be SCC or MCC, MCC with A Packet on Every Frame (upstream FilmCraft d7e1c1605), which goes
/// when another sidecar format is chosen.
#[test]
fn uncompressed_pixel_format_and_an_every_frame_mcc_sidecar() {
    use filmcraft_engine::export::{Format, UncompressedPixelFormat};
    let mut d = Driver::new("uncompressed-mcc");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(4);
    d.app().ui.export.settings.format = Format::Uncompressed;
    d.frames(3);
    if !d.has("export.video.uncompressedPixelFormat") {
        d.click("export.section.video");
    }
    d.click("export.video.uncompressedPixelFormat");
    d.click("export.video.uncompressedPixelFormat.option.1");
    assert_eq!(d.app().ui.export.settings.uncompressed_pixel_format, UncompressedPixelFormat::V210);
    let label = d.ok("ui.elements", json!({"prefix": "export.video.uncompressedPixelFormat"}))[0]["label"].as_str().unwrap().to_string();
    assert_eq!(label, "v210 10-bit 4:2:2");

    if !d.has("export.captions.mode") {
        d.click("export.section.captions");
    }
    d.click("export.captions.mode");
    d.click("export.captions.mode.option.2");
    assert!(!d.has("export.captions.everyFrame"), "SubRip has no packets");
    d.click("export.captions.format");
    d.click("export.captions.format.option.3");
    assert_eq!(d.app().ui.export.settings.caption_sidecar.as_deref(), Some("mcc"));
    d.click("export.captions.everyFrame");
    assert!(d.app().ui.export.settings.caption_sidecar_every_frame);
    d.click("export.captions.format");
    d.click("export.captions.format.option.2");
    let s = &d.app().ui.export.settings;
    assert_eq!((s.caption_sidecar.as_deref(), s.caption_sidecar_every_frame), (Some("scc"), false), "the option is MCC's");
}

/// AutoCut: Quick Export names the file after the sequence as it is written: a Malayalam name
/// keeps its vowel signs, virama and joiners (upstream's cleaner made them `_`), an English one its
/// apostrophe; the file is written under that name. A hostile name is still one safe component.
#[test]
fn quick_export_keeps_malayalam_and_apostrophes_in_the_sequence_name() {
    let names = [
        ("എല്ലാ റോബോട്ടുകളും", "എല്ലാ റോബോട്ടുകളും"),
        ("അവന്\u{200D} വന്നു", "അവന്\u{200D} വന്നു"),
        ("Every Robot I've Met", "Every Robot I've Met"),
        ("../../escape/CON", "_.._escape_CON"),
    ];
    for (k, (name, file)) in names.into_iter().enumerate() {
        let mut d = Driver::new(&format!("quick-name-{k}"));
        let seq = d.app().session.state.active_sequence.unwrap();
        d.exec("clip.rename", json!({"item": seq.0, "name": name}));
        d.exec("markers.markIn", json!({"seconds": 0.0}));
        d.exec("markers.markOut", json!({"seconds": 0.2}));
        d.click("header.quickExport");
        d.ok("ui.set", json!({"export": {"quickPreset": "Waveform Audio 48 kHz 16-bit", "quickPath": format!("{}/", d.dir.display())}}));
        d.frames(2);
        let path = PathBuf::from(&d.app().ui.export.quick_path);
        assert_eq!(path, d.dir.join(format!("{file}.wav")), "{name:?}");
        d.click("quickExport.go");
        d.wait_until("quick export", |d| d.app().session.jobs.iter().all(|j| j.progress.finished.load(std::sync::atomic::Ordering::Relaxed)));
        assert!(path.exists(), "{name:?}: {}", d.app().ui.status);
        let _ = std::fs::remove_dir_all(&d.dir);
    }
}
