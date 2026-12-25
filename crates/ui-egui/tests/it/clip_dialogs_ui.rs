//! Headless UI tests of the Edit / Clip / File menu dialogs (M3.10): Paste Attributes, Make
//! Subclip, Frame Hold Options, Modify ▸ Audio Channels, the Close Project prompt, and nested
//! menus (Clip ▸ Video Options ▸ Time Interpolation).

use std::sync::mpsc::{Sender, channel};

use egui_kittest::Harness;
use filmcraft_engine::Session;
use filmcraft_engine::project::{ItemKind, Label};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

use crate::support::{AppHarness, Drive, builder, launch};

pub(crate) struct Driver {
    pub(crate) harness: Harness<'static, FilmcraftApp>,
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
    pub(crate) fn new() -> Self {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let (harness, tx) = launch(s, builder());
        let mut d = Driver { harness, tx };
        d.frames(4);
        d
    }

    pub(crate) fn menu(&mut self, id: &str) -> Value {
        let r = self.ok("ui.menu.invoke", json!({"id": id}));
        self.frames(3);
        r
    }

    pub(crate) fn click(&mut self, id: &str) {
        self.ok("ui.click", json!({"id": id}));
        self.frames(3);
    }

    fn v1(&mut self, i: usize) -> filmcraft_engine::project::TrackItem {
        self.app().session.active_sequence().unwrap().video_tracks[0].items[i].clone()
    }

    fn item_named(&mut self, name: &str) -> u64 {
        self.app().session.project.items.values().find(|i| i.name == name).unwrap().id.0
    }

    /// The window is asked to close (Quit, Cmd+Q, its close button) for one frame.
    pub(crate) fn request_close(&mut self) {
        self.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        self.frames(1);
    }

    /// The app sent `cmd` to the window in the last frame.
    pub(crate) fn sent(&self, cmd: &egui::ViewportCommand) -> bool {
        self.harness.output().viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.commands.contains(cmd))
    }

    /// Make an unsaved change.
    pub(crate) fn edit(&mut self) {
        let c = self.v1(0);
        self.exec("timeline.select", json!({"clips": [c.id.0]}));
        self.menu("edit.label.yellow");
        assert!(self.app().session.is_dirty());
    }
}

#[test]
fn paste_attributes_dialog() {
    let mut d = Driver::new();
    let (a, b) = (d.v1(0), d.v1(2));
    d.exec("effects.setParam", json!({"clip": a.id.0, "effect": "motion", "param": "rotation", "value": 45.0}));
    d.exec("effects.setParam", json!({"clip": a.id.0, "effect": "opacity", "param": "opacity", "value": 25.0}));
    d.exec("effects.apply", json!({"clips": [a.id.0], "effect": "gaussian_blur"}));
    d.exec("timeline.select", json!({"clips": [a.id.0]}));
    d.exec("edit.copy", json!({}));
    d.exec("timeline.select", json!({"clips": [b.id.0]}));
    assert_eq!(d.menu("edit.pasteAttributes")["dialog"], "pasteAttributes");
    // the attributes in categories (the Keyframes choice replaced Scale Attribute Times)
    for id in [
        "pasteAttributes.category.video",
        "pasteAttributes.motion",
        "pasteAttributes.motion.scale",
        "pasteAttributes.opacity",
        "pasteAttributes.category.audio",
        "pasteAttributes.volume",
        "pasteAttributes.effect.gaussian_blur",
        "pasteAttributes.keyframes.stretch",
        "pasteAttributes.skipUntilCopy",
    ] {
        assert!(d.has(id), "{id}");
    }
    // untick Opacity and the blur, then OK
    d.click("pasteAttributes.opacity");
    d.click("pasteAttributes.effect.gaussian_blur");
    d.click("pasteAttributes.ok");
    assert!(d.app().ui.clip_dialog.is_none(), "closed on OK");
    let got = d.v1(2);
    assert_eq!(got.effect("motion").unwrap().param("rotation").unwrap().value.as_f64(), Some(45.0));
    assert_eq!(got.effect("opacity").unwrap().param("opacity").unwrap().value.as_f64(), Some(100.0));
    assert!(got.effect("gaussian_blur").is_none());
    // Cancel leaves the clip alone; with params the command runs directly (no dialog)
    d.menu("edit.removeAttributes");
    d.click("removeAttributes.cancel");
    assert!(d.app().ui.clip_dialog.is_none());
    assert_eq!(d.v1(2).effect("motion").unwrap().param("rotation").unwrap().value.as_f64(), Some(45.0));
    d.exec("edit.removeAttributes", json!({"opacity": false}));
    assert_eq!(d.v1(2).effect("motion").unwrap().param("rotation").unwrap().value.as_f64(), Some(0.0));
}

impl Driver {
    /// Copy V1's first clip, turned and at half scale, and select the third, with Paste Attributes
    /// open on it.
    fn open_paste_attributes(&mut self) -> (u64, u64) {
        let (source, target) = (self.v1(0).id.0, self.v1(2).id.0);
        self.exec("effects.setParam", json!({"clip": source, "effect": "motion", "param": "rotation", "value": 45.0}));
        self.exec("effects.setParam", json!({"clip": source, "effect": "motion", "param": "scale", "value": 50.0}));
        self.copy_and_open(source, target);
        (source, target)
    }

    fn copy_and_open(&mut self, source: u64, target: u64) {
        self.exec("timeline.select", json!({"clips": [source]}));
        self.exec("edit.copy", json!({}));
        self.exec("timeline.select", json!({"clips": [target]}));
        self.menu("edit.pasteAttributes");
        assert!(self.paste_attributes_open());
    }

    fn paste_attributes_open(&mut self) -> bool {
        self.app().ui.clip_dialog.as_ref().is_some_and(|d| d.command == "edit.pasteAttributes")
    }

    /// The open dialog's values.
    fn fields(&mut self) -> Value {
        self.app().ui.clip_dialog.as_ref().map(|d| d.params.clone()).unwrap_or_default()
    }

    /// V1's third clip's Motion `param`.
    fn motion(&mut self, param: &str) -> f64 {
        self.v1(2).effect("motion").unwrap().param(param).unwrap().value.as_f64().unwrap()
    }

    /// What the check box labelled `label` shows: `None` while only some of its attributes are
    /// ticked (mixed).
    fn check_box(&mut self, label: &str) -> Option<bool> {
        use egui::accesskit::{Role, Toggled};
        use egui_kittest::kittest::{NodeT, Queryable};
        let node = self.harness.query_all_by_label(label).find(|n| n.accesskit_node().role() == Role::CheckBox).expect("a check box");
        match node.accesskit_node().toggled() {
            Some(Toggled::True) => Some(true),
            Some(Toggled::False) => Some(false),
            _ => None,
        }
    }
}

/// A category's check box ticks all of its attributes, shows mixed when only some are, and is set
/// by an agent as one attribute is; OK pastes what is ticked (upstream FilmCraft 6ed8e4daa).
#[test]
fn a_category_ticks_all_its_attributes_and_shows_when_only_some_are() {
    const VIDEO: [&str; 8] =
        ["motion.position", "motion.scale", "motion.rotation", "motion.anchor", "motion.antiFlicker", "opacity.opacity", "opacity.blend", "timeRemapping"];
    let mut d = Driver::new();
    d.open_paste_attributes();
    let ticks = |d: &mut Driver| {
        let fields = d.fields();
        VIDEO.map(|key| fields[key].as_bool().unwrap_or_else(|| panic!("no {key} in {fields}")))
    };
    assert_eq!((ticks(&mut d), d.check_box("Video")), ([true; 8], Some(true)));
    d.click("pasteAttributes.category.video");
    assert_eq!((ticks(&mut d), d.check_box("Video")), ([false; 8], Some(false)));
    d.click("pasteAttributes.motion.scale");
    assert_eq!((d.check_box("Video"), d.check_box("Motion")), (None, None), "some are ticked");
    d.click("pasteAttributes.category.video");
    assert_eq!((ticks(&mut d), d.check_box("Video")), ([true; 8], Some(true)), "a click on a mixed category ticks the rest");
    // an agent sets a category as it sets one attribute
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "category.video", "value": false}));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "motion.scale", "value": true}));
    d.frames(2);
    assert_eq!(d.check_box("Video"), None);
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_eq!((d.motion("scale"), d.motion("rotation")), (50.0, 0.0), "only Scale was pasted");
}

/// Only what the copied clip has is offered: no masks or markers it lacks, no picture for a
/// copied sound; the label is offered and left alone unless asked for.
#[test]
fn paste_attributes_lists_only_what_was_copied() {
    let mut d = Driver::new();
    d.open_paste_attributes();
    let fields = d.fields();
    assert!(fields.get("opacity.masks").is_none() && fields.get("markers").is_none(), "the clip has no masks and no markers: {fields}");
    assert_eq!(fields["label"], false, "the label is left alone unless asked for");
    d.ok("ui.dialog.cancel", json!({"dialog": "top"}));
    d.frames(3);

    d.exec("sequence.linkedSelection", json!({"on": false}));
    let sounds = d.app().session.active_sequence().unwrap().audio_tracks[0].items.clone();
    d.copy_and_open(sounds[0].id.0, sounds[1].id.0);
    let fields = d.fields();
    assert!(fields.get("volume").is_some() && fields.get("motion.position").is_none(), "{fields}");
    assert!(!d.has("pasteAttributes.category.video"), "no picture was copied");
}

/// A copied clip without masks offers none, so pasting all that is listed leaves the other clip's
/// masks as they are; one with masks offers them, and pasting them replaces the other clip's
/// (upstream FilmCraft 900d69a87).
#[test]
fn paste_attributes_leaves_masks_alone_unless_some_were_copied() {
    let mut d = Driver::new();
    let (source, target) = (d.v1(0).id.0, d.v1(2).id.0);
    d.exec("effects.setParam", json!({"clip": source, "effect": "opacity", "param": "opacity", "value": 25.0}));
    for _ in 0..2 {
        d.exec("masks.add", json!({"clip": target, "effect": "opacity", "shape": "ellipse"}));
    }
    let opacity = |d: &mut Driver| {
        let effect = d.v1(2).effect("opacity").unwrap().clone();
        (effect.param("opacity").unwrap().value.as_f64().unwrap(), effect.masks.len())
    };
    d.copy_and_open(source, target);
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_eq!(opacity(&mut d), (25.0, 2), "the opacity is pasted and the masks stay");

    d.exec("masks.add", json!({"clip": source, "effect": "opacity", "shape": "ellipse"}));
    d.copy_and_open(source, target);
    assert_eq!(d.fields()["opacity.masks"], true, "the copied clip has a mask now");
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_eq!(opacity(&mut d).1, 1, "the copied mask replaces them");
}

/// "Don't show until next copy" keeps the choice: the menu pastes it without the dialog until a
/// clip is copied again. Cancel keeps nothing, and a copy made while the window is open (of any
/// clip, or in another project opened under it) forgets the choice (upstream FilmCraft 6ed8e4daa,
/// 9477aeb47, 1804945bb, fc57ffdb1).
#[test]
fn paste_attributes_stays_away_until_the_next_copy() {
    let mut d = Driver::new();
    let (source, target) = d.open_paste_attributes();
    let skip = json!({"dialog": "top", "fields": [{"field": "motion.scale", "value": false}, {"field": "skipUntilCopy", "value": true}]});
    d.ok("ui.dialog.set", skip.clone());
    d.ok("ui.dialog.cancel", json!({"dialog": "top"}));
    d.frames(3);
    d.menu("edit.pasteAttributes");
    assert!(d.paste_attributes_open(), "Cancel keeps nothing");

    d.ok("ui.dialog.set", skip);
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_eq!((d.motion("scale"), d.motion("rotation")), (100.0, 45.0));
    d.exec("effects.setParam", json!({"clip": target, "effect": "motion", "param": "rotation", "value": 0.0}));
    d.menu("edit.pasteAttributes");
    assert!(!d.paste_attributes_open(), "the window stays away");
    assert_eq!((d.motion("scale"), d.motion("rotation")), (100.0, 45.0), "pasted with the same ticks");

    d.copy_and_open(source, target);
    assert_eq!(d.fields()["motion.scale"], true, "a new copy starts afresh");

    // a copy made while the window is open, as an agent can, even of the same clip: the ticks were
    // not chosen for it
    d.ok("ui.dialog.cancel", json!({"dialog": "top"}));
    d.frames(3);
    for copied in [target, source] {
        d.copy_and_open(source, target);
        d.ok("ui.dialog.set", json!({"dialog": "top", "field": "skipUntilCopy", "value": true}));
        d.exec("timeline.select", json!({"clips": [copied]}));
        d.exec("edit.copy", json!({}));
        d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
        d.frames(3);
        assert_eq!(d.app().session.state.attribute_choice, None, "copied {copied}");
    }

    // another project opened under the window, as an agent can, starts counting copies anew: the
    // same count there is not the same copy
    d.copy_and_open(source, target);
    let copies = d.app().session.state.clipboard_copies;
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "skipUntilCopy", "value": true}));
    d.exec("file.openDemoProject", json!({"force": true}));
    d.app().session.state.clipboard_copies = copies;
    let target = d.v1(2).id.0;
    d.exec("timeline.select", json!({"clips": [target]}));
    if d.paste_attributes_open() {
        d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
        d.frames(3);
    }
    assert_eq!(d.app().session.state.attribute_choice, None, "copied in another project");
}

#[test]
fn make_subclip_frame_hold_and_audio_channel_dialogs() {
    let mut d = Driver::new();
    let ocean = d.item_named("Ocean_Sunset.mp4");
    d.exec("source.open", json!({"item": ocean}));
    d.exec("project.setMarks", json!({"item": ocean, "in": filmcraft_time::FrameRate::FPS_23_976.tick_of(24).0}));
    d.menu("clip.makeSubclip");
    assert_eq!(d.app().ui.clip_dialog.as_ref().unwrap().params["startFrame"], 24);
    for id in ["makeSubclip.name", "makeSubclip.startFrame", "makeSubclip.endFrame", "makeSubclip.restrictTrims", "makeSubclip.ok"] {
        assert!(d.has(id), "{id}");
    }
    d.ok("ui.set", json!({"clipDialog": {"name": "Waves", "endFrame": 48}}));
    d.click("makeSubclip.ok");
    let sub = d.app().session.project.items.values().find(|i| i.name == "Waves").cloned().expect("subclip made");
    let ItemKind::Subclip { range, .. } = sub.kind else { panic!() };
    assert_eq!(range.duration, filmcraft_time::FrameRate::FPS_23_976.tick_of(24));

    // Frame Hold Options on the selected clip: Hold On ▸ Playhead
    let c = d.v1(1);
    d.exec("timeline.select", json!({"clips": [c.id.0]}));
    d.exec("playhead.set", json!({"time": (c.start + filmcraft_time::FrameRate::FPS_23_976.tick_of(5)).0}));
    d.menu("clip.frameHoldOptions");
    assert_eq!(d.app().ui.clip_dialog.as_ref().unwrap().params["enabled"], false, "Hold On starts unticked for a clip without a hold");
    d.click("frameHold.enabled");
    d.click("frameHold.holdOn.playhead");
    d.click("frameHold.holdFilters");
    d.click("frameHold.ok");
    let got = d.v1(1);
    assert_eq!(got.frame_hold, Some(c.source_in + filmcraft_time::FrameRate::FPS_23_976.tick_of(5)));
    assert!(got.hold_filters);

    // Modify ▸ Audio Channels (Shift+G) on a project item: Mono makes one clip per channel
    d.exec("project.select", json!({"items": [ocean]}));
    d.menu("clip.audioChannels");
    assert!(d.has("audioChannels.clip.0.ch.1"));
    d.click("audioChannels.format.mono");
    assert_eq!(d.app().ui.clip_dialog.as_ref().unwrap().params["clips"], json!([[0], [1]]));
    d.click("audioChannels.ok");
    let m = d.app().session.project.item(filmcraft_engine::project::ItemId(ocean)).unwrap().as_media().unwrap().interpret.audio_channels.clone().unwrap();
    assert_eq!(m.clips, vec![vec![0], vec![1]]);
}

#[test]
fn close_project_prompt_and_nested_menus() {
    let mut d = Driver::new();
    // nested menu paths reach the menu list
    let menus = d.ok("ui.menu.list", json!({}));
    let item = menus.as_array().unwrap().iter().find(|m| m["id"] == "clip.timeInterpolation.frameBlending").unwrap().clone();
    assert_eq!(item["path"], json!(["Clip", "Video Options", "Time Interpolation"]));
    let labels: Vec<&str> = menus.as_array().unwrap().iter().filter(|m| m["path"] == json!(["Edit", "Label"])).filter_map(|m| m["label"].as_str()).collect();
    assert_eq!(labels.len(), 17);
    // label from the menu
    let c = d.v1(0);
    d.exec("timeline.select", json!({"clips": [c.id.0]}));
    d.menu("edit.label.yellow");
    assert_eq!(d.v1(0).label, Label::Yellow);
    // the project is dirty: Close Project asks
    assert!(d.app().session.is_dirty());
    assert_eq!(d.menu("file.closeProject")["dialog"], "closeProject");
    assert!(d.has("closeProject.save") && d.has("closeProject.dontSave"));
    d.click("closeProject.cancel");
    assert!(!d.app().session.project.items.is_empty());
    d.menu("file.closeProject");
    d.click("closeProject.dontSave");
    assert!(d.app().session.project.items.is_empty(), "closed without saving");
    assert!(d.app().ui.clip_dialog.is_none());
}

#[test]
fn subclip_in_the_source_monitor_and_project_menu() {
    let mut d = Driver::new();
    let r24 = filmcraft_time::FrameRate::FPS_23_976;
    let ocean = d.item_named("Ocean_Sunset.mp4");
    d.exec("project.setMarks", json!({"item": ocean, "in": r24.tick_of(24).0, "out": r24.tick_of(71).0}));
    d.exec("project.select", json!({"items": [ocean]}));
    let sub = d.exec("clip.makeSubclip", json!({"name": "Waves Sub"}))["item"].as_u64().unwrap();
    d.exec("source.open", json!({"item": sub}));
    d.frames(4);
    assert_eq!(d.app().session.state.source_playhead, r24.tick_of(24), "opens at the subclip's In");
    // the scrub bar spans the subclip: its left end is the In, its right end the last frame
    let bar = d.ok("ui.elements", json!({"prefix": "source.scrubBar"}))[0]["rect"].clone();
    let (x, y, w, h) = (bar[0].as_f64().unwrap(), bar[1].as_f64().unwrap(), bar[2].as_f64().unwrap(), bar[3].as_f64().unwrap());
    d.ok("ui.click", json!({"x": x + w - 1.0, "y": y + h / 2.0}));
    d.frames(3);
    assert_eq!(d.app().session.state.source_playhead, r24.tick_of(71));
    d.ok("ui.click", json!({"x": x + 1.0, "y": y + h / 2.0}));
    d.frames(3);
    assert_eq!(d.app().session.state.source_playhead, r24.tick_of(24));
    // Project panel ▸ right-click ▸ Edit Subclip… opens the dialog; Convert to Master Clip converts
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.exec("project.view.set", json!({"view": "list"}));
    d.exec("project.select", json!({"items": [sub]}));
    d.frames(4);
    // the subclip is made in its master clip's bin: expand it
    let bin = d.app().session.project.root.parent_of(filmcraft_engine::project::ItemId(sub));
    if let Some(b) = bin.filter(|b| *b != d.app().session.project.root.id) {
        d.click(&format!("project.bin.{}.toggle", b.0));
        d.frames(3);
    }
    let row = format!("project.item.{sub}");
    if d.has(&row) {
        d.ok("ui.click", json!({"id": row, "button": "right"}));
        d.frames(3);
        assert!(d.has("project.itemMenu.editSubclip") && d.has("project.itemMenu.convertToMaster"));
        d.click("project.itemMenu.editSubclip");
        assert_eq!(d.app().ui.clip_dialog.as_ref().map(|c| c.command.clone()).as_deref(), Some("clip.editSubclip"));
        d.click("editSubclip.cancel");
        d.ok("ui.click", json!({"id": row, "button": "right"}));
        d.frames(3);
        d.click("project.itemMenu.convertToMaster");
        assert!(d.app().session.project.item(filmcraft_engine::project::ItemId(sub)).unwrap().as_media().is_some(), "converted");
    } else {
        panic!("subclip row not shown: {:?}", d.ok("ui.elements", json!({"prefix": "project.item."})));
    }
}

/// #201: the clip's right-click Speed/Duration… opens the dialog instead of applying 50%; OK
/// applies the speed typed there, Cancel leaves the clip alone.
#[test]
fn speed_duration_from_the_clip_menu_opens_the_dialog() {
    let mut d = Driver::new();
    let c = d.v1(0);
    d.exec("timeline.select", json!({"clips": [c.id.0]}));
    d.ok("ui.click", json!({"id": format!("timeline.clip.{}", c.id.0), "button": "right"}));
    d.frames(3);
    d.click("timeline.clipMenu.clip.speedDuration");
    assert_eq!(d.v1(0).speed, 1.0, "nothing applied yet");
    let dlg = d.app().ui.clip_dialog.clone().expect("the dialog opened");
    assert_eq!(dlg.command, "clip.speedDuration");
    assert_eq!(dlg.params["speed"], json!(100.0), "starts at the clip's speed");
    assert!(d.has("speedDuration.reverse") && d.has("speedDuration.interpolation.frameBlending"));
    d.click("speedDuration.cancel");
    assert!(d.app().ui.clip_dialog.is_none());
    assert_eq!(d.v1(0).speed, 1.0, "Cancel leaves it");

    d.menu("clip.speedDuration");
    if let Some(dlg) = d.app().ui.clip_dialog.as_mut() {
        dlg.params["speed"] = json!(200.0);
    }
    d.click("speedDuration.interpolation.frameBlending");
    assert!(d.has("speedDuration.maintainPitch"), "Maintain Audio Pitch");
    assert_eq!(d.app().ui.clip_dialog.as_ref().map(|g| g.params["maintainPitch"].clone()), Some(json!(false)), "off, as the clip is");
    d.click("speedDuration.maintainPitch");
    d.click("speedDuration.ok");
    let got = d.v1(0);
    assert_eq!(got.speed, 2.0);
    assert_eq!(got.time_interpolation, filmcraft_project::TimeInterpolation::FrameBlending);
    assert!(got.maintain_pitch, "the checkbox applied");
    // the dialog opens with the clip's own setting; unticking it applies, and undoes as one step
    d.menu("clip.speedDuration");
    assert_eq!(d.app().ui.clip_dialog.as_ref().map(|g| g.params["maintainPitch"].clone()), Some(json!(true)));
    d.click("speedDuration.maintainPitch");
    d.click("speedDuration.ok");
    assert!(!d.v1(0).maintain_pitch);
    d.exec("edit.undo", json!({}));
    assert!(d.v1(0).maintain_pitch && d.v1(0).speed == 2.0);
}

/// #786: the clip's right-click Label menu lists the labels by the user's names (with their
/// colours, as Edit ▸ Label does) and each choice labels the clip.
#[test]
fn the_clip_menu_label_choices_use_the_user_names() {
    let mut d = Driver::new();
    let key = filmcraft_engine::settings::label_id(Label::Iris);
    d.app().session.prefs.labels.colors.get_mut(&key).unwrap().name = "Interviews".into();
    let c = d.v1(0);
    d.exec("timeline.select", json!({"clips": [c.id.0]}));
    d.ok("ui.click", json!({"id": format!("timeline.clip.{}", c.id.0), "button": "right"}));
    d.frames(3);
    d.click("timeline.clipMenu.edit.label");
    let choice = d.ok("ui.elements", json!({"prefix": "timeline.clipMenu.label.Iris"}));
    assert_eq!(choice[0]["label"], json!("Interviews"), "{choice}");
    d.click("timeline.clipMenu.label.Iris");
    assert_eq!(d.v1(0).label, Label::Iris);
}

/// #1018: Scene Edit Detection… is in the clip's right-click menu and opens its dialog.
#[test]
fn scene_edit_detection_from_the_clip_menu_opens_the_dialog() {
    let mut d = Driver::new();
    let c = d.v1(0);
    d.exec("timeline.select", json!({"clips": [c.id.0]}));
    d.ok("ui.click", json!({"id": format!("timeline.clip.{}", c.id.0), "button": "right"}));
    d.frames(3);
    d.click("timeline.clipMenu.clip.sceneEditDetection");
    for id in ["sceneDetect.applyCuts", "sceneDetect.createSubclips", "sceneDetect.generateMarkers", "sceneDetect.ok"] {
        assert!(d.has(id), "{id}");
    }
    d.click("sceneDetect.cancel");
    assert!(!d.has("sceneDetect.ok"));
}

#[test]
fn quitting_with_unsaved_changes_asks_to_save() {
    let mut d = Driver::new();
    d.edit();
    // the close is cancelled and the prompt asks instead
    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose), "the window must stay open");
    d.frames(2);
    assert!(d.has("quit.save") && d.has("quit.dontSave") && d.has("quit.cancel"));
    // Cancel keeps the app and the changes
    d.click("quit.cancel");
    assert!(d.app().ui.clip_dialog.is_none());
    assert!(d.app().session.is_dirty() && !d.app().quit_confirmed);
    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose), "asks again");
    d.frames(2);
    // Don't Save discards the changes (and their recovery snapshot) and closes the window
    d.click("quit.dontSave");
    assert!(d.app().quit_confirmed && !d.app().session.is_dirty());
    assert!(d.app().ui.clip_dialog.is_none());
    d.request_close();
    assert!(!d.sent(&egui::ViewportCommand::CancelClose), "the confirmed quit goes through");
}

/// Upstream #6190 (2d7567533, 52435b76c): the window-close Save prompt is modal. It shades the
/// editor, and no edit can be made behind it (a click, a shortcut, the menu bar) that Don't Save
/// would then throw away; Cancel gives the editor back.
#[test]
fn the_quit_prompt_is_modal_and_blocks_edits_behind_it() {
    let mut d = Driver::new();
    d.edit();
    let b = d.v1(2);
    let selection = d.app().session.state.selection.clone();
    assert!(d.harness.ctx.memory(|m| m.top_modal_layer()).is_none(), "no modal before the prompt");
    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose), "the dirty window stays open for the decision");
    d.frames(2);
    assert!(d.has("quit.save") && d.has("quit.dontSave") && d.has("quit.cancel"));
    assert!(d.harness.ctx.memory(|m| m.top_modal_layer()).is_some(), "the prompt is a modal");
    let undo = d.app().session.history.undo.len();
    let project = d.app().session.project.clone();
    // a shortcut behind it: Backspace would clear the selected clip
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(2);
    // a click behind it: on another clip of the Timeline
    if d.has(&format!("timeline.clip.{}", b.id.0)) {
        d.click(&format!("timeline.clip.{}", b.id.0));
    }
    // the macOS menu bar: Undo
    let (tx, rx) = channel();
    d.app().command_inbox = Some(rx);
    tx.send("edit.undo".to_string()).unwrap();
    d.frames(2);
    assert!(std::sync::Arc::ptr_eq(&d.app().session.project, &project), "nothing behind the prompt changed the project");
    assert_eq!(d.app().session.history.undo.len(), undo);
    assert_eq!(d.app().session.state.selection, selection, "the Timeline selection is unchanged");
    assert!(d.has("quit.dontSave"), "the prompt is still asking");
    // Cancel gives the editor back
    d.click("quit.cancel");
    assert!(d.app().ui.clip_dialog.is_none() && !d.app().quit_confirmed);
    assert!(d.harness.ctx.memory(|m| m.top_modal_layer()).is_none(), "the shade is gone");
    assert!(d.app().session.is_dirty(), "Cancel keeps the edited project open");
}

/// #1943: the macOS menu bar's Quit (Cmd+Q) sends `app.quit` to the command inbox; with unsaved
/// changes that closes the window through the prompt instead of quitting outright.
#[test]
fn native_menu_quit_with_unsaved_changes_asks_to_save() {
    let mut d = Driver::new();
    d.edit();
    let (tx, rx) = channel();
    d.app().command_inbox = Some(rx);
    tx.send("app.quit".to_string()).unwrap();
    d.frames(1);
    assert!(d.sent(&egui::ViewportCommand::Close), "Quit asks the window to close");
    assert!(!d.app().quit_confirmed, "nothing is confirmed yet");
    // the window's close request is cancelled and the prompt asks instead
    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose), "the window must stay open");
    d.frames(2);
    assert!(d.has("quit.save") && d.has("quit.dontSave") && d.has("quit.cancel"));
    assert!(d.app().session.is_dirty());
}

#[test]
fn quit_save_on_a_new_project_uses_the_save_dialog_and_scripted_quit_does_not_ask() {
    let path = std::env::temp_dir().join(format!("fc-quit-save-{}.fcproj", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut d = Driver::new();
    d.app().session.path = None;
    d.edit();
    let picked = path.to_string_lossy().into_owned();
    let mut answers = vec![None, Some(picked)];
    d.app().hooks.pick_save = Some(Box::new(move |_| if answers.is_empty() { None } else { answers.remove(0) }));
    d.request_close();
    d.frames(2);
    // the Save dialog is cancelled: back to the prompt, nothing quits
    d.click("quit.save");
    assert!(d.app().ui.clip_dialog.is_some() && !d.app().quit_confirmed);
    // saved: the project is written and the window closes
    d.click("quit.save");
    assert!(d.app().quit_confirmed && !d.app().session.is_dirty());
    assert!(path.exists(), "saved to the chosen file");
    let _ = std::fs::remove_file(&path);
    d.request_close();
    assert!(!d.sent(&egui::ViewportCommand::CancelClose));
    // the control channel's app.quit quits without the prompt
    let mut d = Driver::new();
    d.edit();
    d.ok("app.quit", json!({}));
    assert!(d.app().quit_confirmed);
}

/// Upstream #5464 (e64c94848): Make Subclip of a timeline clip, and Edit Subclip after it, keep the
/// clip's exact edges when they are left as they opened; they were rounded to whole media frames,
/// which moved the edges and refused a clip shorter than a frame. An edited field is that frame.
#[test]
fn subclip_dialogs_keep_exact_edges() {
    use filmcraft_time::{FrameRate, Tick};
    let mut d = Driver::new();
    let rate = FrameRate::FPS_23_976;
    let seq = d.app().session.state.active_sequence.unwrap();
    // off the media's frame grid at both ends, and shorter than a frame
    let (from, len) = (rate.tick_of(30) + Tick(1_000), Tick(rate.frame_duration().0 / 3));
    let clip = {
        let project = std::sync::Arc::make_mut(&mut d.app().session.project);
        let it = &mut project.sequence_mut(seq).unwrap().video_tracks[0].items[0];
        (it.source_in, it.duration) = (from, len);
        it.id
    };
    d.app().session.state.source_item = None;
    let range = |d: &mut Driver, name: &str| {
        let id = filmcraft_engine::project::ItemId(d.item_named(name));
        let ItemKind::Subclip { range, .. } = d.app().session.project.item(id).unwrap().kind.clone() else { panic!("{name} is no subclip") };
        (range.start, range.end())
    };
    d.exec("timeline.select", json!({"clips": [clip.0]}));
    d.menu("clip.makeSubclip");
    d.ok("ui.set", json!({"clipDialog": {"name": "Exact"}}));
    // (the dialog keeps the clip it opened for)
    d.exec("timeline.select", json!({"clips": []}));
    d.click("makeSubclip.ok");
    assert!(d.app().ui.clip_dialog.is_none(), "{:?}", d.app().ui.clip_dialog);
    assert_eq!(range(&mut d, "Exact"), (from, from + len));
    // Edit Subclip, OK without a change
    let sub = d.item_named("Exact");
    d.exec("project.select", json!({"items": [sub]}));
    d.menu("clip.editSubclip");
    d.click("editSubclip.ok");
    assert!(d.app().ui.clip_dialog.is_none(), "{:?}", d.app().ui.clip_dialog);
    assert_eq!(range(&mut d, "Exact"), (from, from + len));
    // a changed end is that frame of the media; the start stays exact
    d.menu("clip.editSubclip");
    d.ok("ui.set", json!({"clipDialog": {"endFrame": 48}}));
    d.click("editSubclip.ok");
    assert_eq!(range(&mut d, "Exact"), (from, rate.tick_of(48)));
}

/// #580: Escape while dragging a value in a dialog puts the value back and keeps the dialog open;
/// Escape with no drag still closes it.
#[test]
fn escape_mid_drag_reverts_the_field_and_keeps_the_dialog() {
    let mut d = Driver::new();
    let c = d.v1(0);
    d.exec("timeline.select", json!({"clips": [c.id.0]}));
    d.menu("clip.speedDuration");
    let els = d.ok("ui.elements", json!({"prefix": "speedDuration.speed"}));
    let r: Vec<f32> = els.as_array().unwrap().iter().find(|e| e["id"] == "speedDuration.speed").expect("speed field")["rect"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap() as f32)
        .collect();
    let from = egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    let speed = |d: &mut Driver| d.app().ui.clip_dialog.as_ref().map(|g| g.params["speed"].clone());
    let drag = |d: &mut Driver, escape: bool| {
        let mut send = |e: egui::Event| {
            d.harness.input_mut().events.push(e);
            d.frames(1);
        };
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        send(egui::Event::PointerMoved(from));
        send(button(from, true));
        for k in 1..=10 {
            send(egui::Event::PointerMoved(from + egui::vec2(4.0 * k as f32, 0.0)));
            if escape && k == 5 {
                send(egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
            }
        }
        send(button(from + egui::vec2(40.0, 0.0), false));
        d.frames(3);
    };
    drag(&mut d, true);
    assert_eq!(speed(&mut d), Some(json!(100.0)), "the speed it had before the drag, and the dialog is still open");
    drag(&mut d, false);
    assert_ne!(speed(&mut d), Some(json!(100.0)), "without Escape the same drag changes the speed");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    assert!(d.app().ui.clip_dialog.is_none(), "Escape with no drag closes the dialog");
    assert_eq!(d.v1(0).speed, 1.0, "and applies nothing");
}

#[test]
fn clip_context_menu_adds_a_marker_at_the_playhead_with_one_undo() {
    for audio in [false, true] {
        let mut d = Driver::new();
        d.exec("markers.clearAll", json!({}));
        d.exec("playhead.set", json!({"frame": 35}));
        let seq = d.app().session.active_sequence().unwrap();
        let clip = if audio { seq.audio_tracks[0].items[0].id } else { seq.video_tracks[0].items[0].id };
        let playhead = d.app().session.playhead();
        let before = d.app().session.project.clone();
        let history = d.app().session.history.undo.len();
        d.ok("ui.click", json!({"id": format!("timeline.clip.{}", clip.0), "button": "right", "fy": 0.3}));
        d.frames(3);
        assert!(d.has("timeline.clipMenu.markers.add"), "Add Marker is available on video and audio clips");
        d.click("timeline.clipMenu.markers.add");
        let markers = &d.app().session.active_sequence().unwrap().markers;
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].start, playhead);
        assert_eq!(d.app().session.history.undo.len(), history + 1);
        let after = d.app().session.project.clone();
        d.exec("edit.undo", json!({}));
        assert_eq!(serde_json::to_value(&*d.app().session.project).unwrap(), serde_json::to_value(&*before).unwrap());
        d.exec("edit.redo", json!({}));
        assert_eq!(serde_json::to_value(&*d.app().session.project).unwrap(), serde_json::to_value(&*after).unwrap());
    }
}

/// Upstream #5872: File ▸ New ▸ Project… and Demo Project ask Save / Don't Save / Cancel before
/// they replace a project with unsaved changes; Cancel keeps it, Don't Save goes on. A clean
/// project is replaced at once, as before.
#[test]
fn new_and_demo_project_ask_before_replacing_unsaved_changes() {
    let mut d = Driver::new();
    d.edit();
    let items = d.app().session.project.items.len();
    assert_eq!(d.menu("file.newProject")["dialog"], "newProject");
    assert!(d.has("newProject.save") && d.has("newProject.dontSave") && d.has("newProject.cancel"));
    d.click("newProject.cancel");
    assert!(d.app().ui.clip_dialog.is_none());
    assert!(d.app().session.is_dirty() && d.app().session.project.items.len() == items, "Cancel keeps the project and its changes");
    d.menu("file.newProject");
    d.click("newProject.dontSave");
    assert!(d.app().ui.clip_dialog.is_none());
    assert!(d.app().session.project.items.is_empty() && !d.app().session.is_dirty(), "Don't Save starts the new project");
    // clean: no question
    let r = d.menu("file.openDemoProject");
    assert!(r.get("dialog").is_none(), "{r}");
    assert!(d.app().ui.clip_dialog.is_none() && !d.app().session.project.items.is_empty());
    // dirty again: Demo Project asks too, and Save writes the project before it is replaced
    let path = std::env::temp_dir().join(format!("fc-new-demo-save-{}.fcproj", std::process::id()));
    let _ = std::fs::remove_file(&path);
    d.edit();
    let picked = path.to_string_lossy().into_owned();
    d.app().hooks.pick_save = Some(Box::new(move |_| Some(picked.clone())));
    assert_eq!(d.menu("file.openDemoProject")["dialog"], "openDemoProject");
    d.click("openDemoProject.save");
    assert!(path.exists(), "saved before the demo replaced it");
    assert!(d.app().ui.clip_dialog.is_none() && d.app().session.path.is_none() && !d.app().session.is_dirty(), "then the demo opened");
    let _ = std::fs::remove_file(&path);
}

/// Upstream #5872: Open Recent (and File ▸ Open once a project is chosen) ask before replacing
/// unsaved changes; the chosen project opens after Don't Save.
#[test]
fn open_and_open_recent_ask_before_replacing_unsaved_changes() {
    let path = std::env::temp_dir().join(format!("fc-open-asks-{}.fcproj", std::process::id()));
    let mut d = Driver::new();
    d.exec("file.saveAs", json!({"path": path.to_string_lossy()}));
    d.exec("file.newProject", json!({"name": "Other"}));
    d.exec("file.newBin", json!({"name": "Unsaved"}));
    assert!(d.app().session.is_dirty());
    // Open Recent
    let recent = d.app().session.prefs.general.recent_projects.iter().position(|p| *p == path.to_string_lossy()).expect("listed");
    assert_eq!(d.menu(&format!("file.openRecent.{recent}"))["dialog"], "openProject");
    assert!(d.has("openProject.save") && d.has("openProject.dontSave") && d.has("openProject.cancel"));
    d.click("openProject.cancel");
    assert_eq!(d.app().session.project.name, "Other");
    // File ▸ Open: the dialog first, then the question
    let chosen = path.to_string_lossy().into_owned();
    d.app().hooks.pick_open_project = Some(Box::new(move || Some(chosen.clone())));
    assert_eq!(d.menu("file.open")["dialog"], "openProject");
    assert_eq!(d.app().session.project.name, "Other", "nothing replaced before the answer");
    d.click("openProject.dontSave");
    assert_eq!(d.app().session.path.as_deref(), Some(path.to_string_lossy().as_ref()), "the chosen project is open");
    assert!(!d.app().session.is_dirty());
    let _ = std::fs::remove_file(&path);
}

/// An agent's `engine.execute` of New / Demo / Open is not asked (a script can't answer a
/// prompt) and runs at once, but what becomes of unsaved changes is said, in the answer and on the
/// status line: `snapshot`, the copy kept of them, or `discardedChanges` when nowhere keeps one.
#[test]
fn engine_execute_replaces_without_asking_but_says_what_became_of_the_changes() {
    let mut d = Driver::new();
    d.edit();
    let name = d.app().session.project.name.clone();
    let r = d.exec("file.newProject", json!({"name": "Scripted"}));
    assert_eq!(r["discardedChanges"], json!(name), "{r}");
    assert!(d.app().ui.clip_dialog.is_none(), "no prompt");
    assert_eq!(d.app().session.project.name, "Scripted");
    assert!(d.app().ui.status.contains(&name), "{}", d.app().ui.status);
    // nothing unsaved: nothing said
    let r = d.exec("file.openDemoProject", json!({}));
    assert!(r.get("discardedChanges").is_none(), "{r}");
    // a saved project has a folder for the copy
    let dir = std::env::temp_dir().join(format!("fc-replace-says-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    d.exec("file.saveAs", json!({"path": dir.join("film.fcproj").to_string_lossy()}));
    d.edit();
    let r = d.exec("file.newProject", json!({"name": "Scripted"}));
    assert!(r["snapshot"].as_str().is_some_and(|p| std::path::Path::new(p).exists()), "{r}");
    assert!(r.get("discardedChanges").is_none(), "{r}");
    assert!(d.app().ui.status.contains("film") && d.app().ui.status.contains("kept"), "{}", d.app().ui.status);
    let _ = std::fs::remove_dir_all(&dir);
}
