//! Keyboard shortcuts: chords, presets, conflicts, panel scope, undo, files.

use super::*;
use crate::shortcuts::{Binding, Chord, CommandInfo, Platform, Shortcuts};
use serde_json::json;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("fc-shortcuts-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The frontend's commands, as the egui UI registers them (a few are enough here).
fn with_ui_commands(s: &mut Session) {
    s.shortcuts.register_external(vec![
        CommandInfo::new("playback.toggle", "Play/Stop", &[], Some("Space")),
        CommandInfo::new("playback.forward", "Shuttle Right", &[], Some("L")),
        CommandInfo::new("playback.slowForward", "Shuttle Slow Right", &[], None),
        CommandInfo::new("playback.playAround", "Play Around", &[], None),
        CommandInfo::new("tool.razor", "Razor Tool", &[], Some("C")),
        CommandInfo::new("app.keyboardShortcuts", "Keyboard Shortcuts…", &["Edit"], Some("Cmd+Alt+K")),
    ]);
}

#[test]
fn chords_parse_normalise_and_display_per_os() {
    let c = Chord::parse("⌥⇧⌘K").unwrap();
    assert_eq!(c.canonical(), "Cmd+Alt+Shift+K");
    assert_eq!(Chord::parse("shift+opt+command+k").unwrap(), c);
    assert_eq!(c.display(Platform::Mac), "⌥⇧⌘K");
    assert_eq!(c.display(Platform::Windows), "Ctrl+Alt+Shift+K");
    assert_eq!(Chord::parse("Return").unwrap().canonical(), "Enter");
    assert_eq!(Chord::parse("Forward Delete").unwrap().canonical(), "Delete");
    assert_eq!(Chord::parse("Shift+Left").unwrap().display(Platform::Mac), "⇧←");
    // Windows text: Ctrl is the primary modifier
    assert_eq!(Chord::parse_for("Ctrl+Shift+Z", Platform::Windows).unwrap().canonical(), "Cmd+Shift+Z");
    assert_eq!(Chord::parse_for("Win+T", Platform::Windows).unwrap().canonical(), "Ctrl+T");
    // macOS Control folds into Ctrl elsewhere
    assert_eq!(Chord::parse("Ctrl+T").unwrap().effective(Platform::Windows), Chord::parse("Cmd+T").unwrap());
    assert!(Chord::parse("Cmd+").is_err());
    assert!(Chord::parse("Hyper+K").is_err());
}

#[test]
fn defaults_follow_the_registry_and_the_premiere_audit() {
    let mut s = Session::default();
    with_ui_commands(&mut s);
    let sc = &s.shortcuts;
    assert_eq!(sc.preset, "FilmCraft Default");
    assert_eq!(sc.primary("sequence.addEdit").as_deref(), Some("Cmd+K"));
    assert_eq!(sc.primary("playback.toggle").as_deref(), Some("Space"));
    // the audit adopts Premiere defaults for commands that had none
    let audit = sc.audit();
    let has = |c: &str, k: &str, p: Option<&str>| audit.iter().any(|b| b.command == c && b.keys == k && b.panel.as_deref() == p);
    assert!(has("trim.applyDefaultTransition", "Shift+D", None), "{audit:?}");
    assert!(has("playback.slowForward", "Shift+L", None));
    assert!(has("playback.playAround", "Shift+K", None));
    assert!(has("source.open", "Shift+O", Some("Project")));
    assert_eq!(sc.primary("trim.applyDefaultTransition").as_deref(), Some("Shift+D"));
    // no conflicts in any built-in preset (macOS)
    for name in crate::shortcuts::BUILTIN_PRESETS {
        let mut t = Session::default();
        with_ui_commands(&mut t);
        t.shortcuts.load_preset(name).unwrap();
        assert!(t.shortcuts.conflicts(Platform::Mac).is_empty(), "{name}: {:?}", t.shortcuts.conflicts(Platform::Mac));
    }
    // command.list reports the live bindings
    let list = s.execute("command.list", json!({})).unwrap();
    let ae = list.as_array().unwrap().iter().find(|c| c["id"] == "sequence.addEdit").unwrap();
    assert_eq!(ae["shortcut"], json!("Cmd+K"));
}

#[test]
fn assign_reassigns_conflicts_and_undoes() {
    let mut s = Session::default();
    // macOS Control folds into the primary modifier on Linux/Windows, so compare changes
    // against the platform's original conflicts rather than assuming the set starts empty.
    let baseline = s.execute("shortcuts.conflicts", json!({})).unwrap()["conflicts"].clone();
    let r = s.execute("shortcuts.set", json!({"command": "edit.undo", "keys": "Cmd+Shift+K"})).unwrap();
    assert_eq!(r["reassigned"][0]["command"], json!("sequence.addEditAllTracks"), "{r}");
    assert!(s.shortcuts.primary("sequence.addEditAllTracks").is_none());
    assert_eq!(s.shortcuts.primary("edit.undo").as_deref(), Some("Cmd+Shift+K"), "replaces Cmd+Z");
    let hit = s.execute("shortcuts.resolve", json!({"keys": "⇧⌘K"})).unwrap();
    assert_eq!(hit["command"], json!("edit.undo"));
    assert!(s.shortcuts.modified);
    // add a second shortcut, keep a conflict on purpose
    s.execute("shortcuts.set", json!({"command": "edit.undo", "keys": "Cmd+Z", "add": true})).unwrap();
    assert_eq!(s.shortcuts.for_command("edit.undo").iter().filter(|b| b.panel.is_none()).count(), 2);
    let r = s.execute("shortcuts.set", json!({"command": "edit.redo", "keys": "M", "keepConflicts": true})).unwrap();
    assert_eq!(r["conflicts"].as_array().unwrap().len(), baseline.as_array().unwrap().len() + 1, "{r}");
    let c = s.execute("shortcuts.conflicts", json!({"platform": "mac"})).unwrap();
    assert_eq!(c["conflicts"][0]["keys"], json!("M"));
    // undo / redo within the editor
    s.execute("shortcuts.undo", json!({})).unwrap();
    assert_eq!(s.execute("shortcuts.conflicts", json!({})).unwrap()["conflicts"], baseline);
    s.execute("shortcuts.undo", json!({})).unwrap();
    s.execute("shortcuts.undo", json!({})).unwrap();
    assert_eq!(s.shortcuts.primary("edit.undo").as_deref(), Some("Cmd+Z"));
    assert_eq!(s.shortcuts.primary("sequence.addEditAllTracks").as_deref(), Some("Cmd+Shift+K"));
    s.execute("shortcuts.redo", json!({})).unwrap();
    assert_eq!(s.shortcuts.primary("edit.undo").as_deref(), Some("Cmd+Shift+K"));
    // clear
    let r = s.execute("shortcuts.clear", json!({"command": "edit.undo"})).unwrap();
    assert_eq!(r["removed"], json!(2), "Cmd+Shift+K and History ▸ Left");
    assert!(s.shortcuts.for_command("edit.undo").is_empty());
    assert!(s.execute("shortcuts.set", json!({"command": "no.such", "keys": "K"})).is_err());
    assert!(s.execute("shortcuts.set", json!({"command": "edit.undo", "keys": "K", "panel": "Nowhere"})).is_err());
    // editor Cancel restores the set it opened with
    s.shortcuts.begin_editing();
    s.execute("shortcuts.set", json!({"command": "edit.undo", "keys": "U"})).unwrap();
    s.shortcuts.cancel_editing();
    assert!(s.shortcuts.for_command("edit.undo").is_empty());
}

#[test]
fn clear_close_sequence_also_clears_file_close() {
    // #773: File ▸ Close (`file.close`, Cmd+W) aliases Close Sequence (`sequence.close`).
    // The editor's Clear sends panel Application against `sequence.close`, which had only a
    // Timeline binding — Cmd+W stayed on `file.close`.
    let mut s = Session::default();
    assert_eq!(s.shortcuts.primary("file.close").as_deref(), Some("Cmd+W"));
    assert_eq!(s.shortcuts.primary("sequence.close").as_deref(), Some("Cmd+W"));
    assert!(s.shortcuts.for_command("sequence.close").iter().any(|b| b.keys == "Cmd+W"));
    let r = s.execute("shortcuts.clear", json!({"command": "sequence.close", "panel": "Application"})).unwrap();
    assert!(r["removed"].as_u64().unwrap() >= 1, "{r}");
    assert!(s.shortcuts.for_command("sequence.close").is_empty(), "{:?}", s.shortcuts.for_command("sequence.close"));
    assert!(s.shortcuts.primary("file.close").is_none());
    let w = Chord::parse("Cmd+W").unwrap();
    assert!(s.shortcuts.resolve(&w, None, Platform::current()).is_none());
    assert!(s.shortcuts.resolve(&w, Some("Timeline"), Platform::current()).is_none());
    s.execute("shortcuts.set", json!({"command": "sequence.addEdit", "keys": "Cmd+W", "add": true})).unwrap();
    assert_eq!(s.shortcuts.resolve(&w, None, Platform::current()).unwrap().command, "sequence.addEdit");
}

#[test]
fn clear_new_bin_frees_cmd_b_in_the_project_panel_too() {
    // #1333: New Bin has Cmd+B application-wide and again in the Project panel. The editor's Clear
    // sends panel Application, so only the first went; the Project panel kept Cmd+B.
    let dir = temp_dir("new-bin");
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    let b = Chord::parse("Cmd+B").unwrap();
    let p = Platform::current();
    assert_eq!(s.shortcuts.resolve(&b, Some("Project"), p).unwrap().command, "file.newBin");
    s.execute("shortcuts.clear", json!({"command": "file.newBin", "panel": "Application"})).unwrap();
    assert!(s.shortcuts.for_command("file.newBin").is_empty(), "{:?}", s.shortcuts.for_command("file.newBin"));
    s.execute("shortcuts.set", json!({"command": "sequence.addEdit", "keys": "Cmd+B"})).unwrap();
    let mut t = Shortcuts::new();
    t.set_dir(&dir);
    for sc in [&s.shortcuts, &t] {
        assert_eq!(sc.resolve(&b, None, p).unwrap().command, "sequence.addEdit");
        assert_eq!(sc.resolve(&b, Some("Project"), p).unwrap().command, "sequence.addEdit");
        assert!(sc.for_command("file.newBin").is_empty());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reassigning_new_bin_moves_its_project_panel_key_too() {
    // #1333: assigning New Bin another key replaced Cmd+B application-wide only.
    let mut s = Session::default();
    s.execute("shortcuts.set", json!({"command": "file.newBin", "keys": "Cmd+Alt+B"})).unwrap();
    let keys: Vec<(&str, Option<&str>)> = s.shortcuts.for_command("file.newBin").iter().map(|b| (b.keys.as_str(), b.panel.as_deref())).collect();
    assert_eq!(keys, [("Cmd+Alt+B", None)]);
    assert!(s.shortcuts.resolve(&Chord::parse("Cmd+B").unwrap(), Some("Project"), Platform::Mac).is_none());
    // a panel key of its own (History ▸ Left for Undo) is not a copy of the application one: it stays
    s.execute("shortcuts.set", json!({"command": "edit.undo", "keys": "Cmd+Alt+Z"})).unwrap();
    assert!(s.shortcuts.for_command("edit.undo").iter().any(|b| b.panel.as_deref() == Some("History") && b.keys == "Left"));
}

#[test]
fn panel_shortcuts_override_application_ones_with_focus() {
    let s = Session::default();
    let left = Chord::parse("Left").unwrap();
    let p = Platform::Mac;
    assert_eq!(s.shortcuts.resolve(&left, None, p).unwrap().command, "playhead.stepBack");
    assert_eq!(s.shortcuts.resolve(&left, Some("Timeline"), p).unwrap().command, "playhead.stepBack");
    assert_eq!(s.shortcuts.resolve(&left, Some("History"), p).unwrap().command, "edit.undo");
    let bs = Chord::parse("Backspace").unwrap();
    assert_eq!(s.shortcuts.resolve(&bs, Some("Project"), p).unwrap().command, "project.delete");
    assert_eq!(s.shortcuts.resolve(&bs, None, p).unwrap().command, "edit.clear");
    let ov = s.shortcuts.overrides(p);
    assert!(ov.iter().any(|(panel, k, cmd, app)| panel == "History" && k == "Left" && cmd == "edit.undo" && app == "playhead.stepBack"), "{ov:?}");
    // Windows: macOS-Control shortcuts fold into Ctrl and can clash
    let mut t = Session::default();
    t.execute("shortcuts.set", json!({"command": "edit.copy", "keys": "Ctrl+C", "add": true, "keepConflicts": true})).unwrap();
    assert!(t.shortcuts.conflicts(Platform::Mac).is_empty());
    assert!(!t.shortcuts.conflicts(Platform::Windows).is_empty() || t.shortcuts.for_command("edit.copy").len() == 2);
    let k = t.execute("shortcuts.forKey", json!({"key": "C"})).unwrap();
    assert!(k.as_array().unwrap().iter().any(|b| b["command"] == "edit.copy" && b["keys"] == "Ctrl+C"), "{k}");
}

#[test]
fn delete_clears_timeline_clips_and_project_items() {
    // #243: with the Timeline focused, Delete (the forward-delete key, labelled Delete on Windows
    // and Linux keyboards) resolved to Project ▸ Clear and left the selected clips in place.
    let s = Session::default();
    let del = Chord::parse("Delete").unwrap();
    for p in [Platform::Mac, Platform::Windows] {
        assert_eq!(s.shortcuts.resolve(&del, Some("Timeline"), p).unwrap().command, "edit.clear", "{p:?}");
        assert_eq!(s.shortcuts.resolve(&del, Some("Project"), p).unwrap().command, "project.delete", "{p:?}");
        assert_eq!(s.shortcuts.resolve(&del, None, p).unwrap().command, "project.delete", "{p:?}");
    }
}

#[test]
fn compat_presets_map_other_editors() {
    let mut s = Session::default();
    with_ui_commands(&mut s);
    s.execute("shortcuts.loadPreset", json!({"name": "Premiere Pro Compatible"})).unwrap();
    assert_eq!(s.shortcuts.primary("markers.clearIn").as_deref(), Some("Alt+I"));
    assert_eq!(s.shortcuts.primary("edit.clear").as_deref(), Some("Delete"));
    assert!(s.shortcuts.for_command("edit.clear").iter().any(|b| b.panel.as_deref() == Some("Timeline") && b.keys == "Backspace"));
    s.execute("shortcuts.loadPreset", json!({"name": "Final Cut Pro Compatible"})).unwrap();
    assert_eq!(s.shortcuts.primary("source.insert").as_deref(), Some("W"));
    assert_eq!(s.shortcuts.primary("tool.razor").as_deref(), Some("B"));
    assert!(s.shortcuts.primary("trim.rippleNext").is_none(), "W was taken by Insert");
    s.execute("shortcuts.loadPreset", json!({"name": "Avid Media Composer Compatible"})).unwrap();
    assert_eq!(s.shortcuts.primary("sequence.lift").as_deref(), Some("Z"));
    assert_eq!(s.shortcuts.for_command("markers.markIn").len(), 2, "I and E");
    assert!(!s.shortcuts.modified);
    assert!(s.execute("shortcuts.loadPreset", json!({"name": "Nope"})).is_err());
    s.execute("shortcuts.loadPreset", json!({"name": "FilmCraft Default"})).unwrap();
    assert_eq!(s.shortcuts.primary("source.insert").as_deref(), Some(","));
}

/// The built-in set `name` as it is built on `platform`.
fn preset_on(s: &Session, name: &str, platform: Platform) -> Shortcuts {
    let mut sc = s.shortcuts.clone();
    sc.bindings = sc.builtin_for(name, platform).unwrap();
    sc
}

/// What `keys` runs with `panel` focused on `platform`.
fn runs(sc: &Shortcuts, keys: &str, panel: Option<&str>, platform: Platform) -> Option<String> {
    sc.resolve(&Chord::parse(keys).unwrap(), panel, platform).map(|b| b.command.clone())
}

/// The Edit (A B T, F9 F10) set: tools, Source edits and the other listed keys run in the
/// Timeline on every platform; the other panels' deletion keys are as in FilmCraft Default
/// (upstream FilmCraft #4957).
#[test]
fn edit_preset_switches_tools_and_source_edits_and_preserves_other_panels() {
    let mut s = Session::default();
    with_ui_commands(&mut s);
    for platform in [Platform::Windows, Platform::Linux, Platform::Mac] {
        let default = preset_on(&s, crate::shortcuts::DEFAULT_PRESET, platform);
        let edit = preset_on(&s, crate::shortcuts::RESOLVE_PRESET, platform);
        let deletes = |sc: &Shortcuts| {
            ["Project", "Script", "Source", "Program", "History", "Text"]
                .map(|panel| ["Backspace", "Delete", "Shift+Backspace", "Shift+Delete"].map(|key| runs(sc, key, Some(panel), platform)))
        };
        for (key, id) in [
            ("F9", "source.insert"),
            ("F10", "source.overwrite"),
            ("B", "tool.razor"),
            ("F", "sequence.matchFrame"),
            ("D", "clip.enable"),
            ("Cmd+B", "sequence.addEdit"),
            ("Alt+X", "markers.clearInOut"),
            (",", "trim.backward"),
            (".", "trim.forward"),
        ] {
            assert_eq!(runs(&edit, key, Some("Timeline"), platform).as_deref(), Some(id), "{platform:?} {key}");
        }
        assert_eq!(deletes(&edit), deletes(&default), "{platform:?}");
        assert_eq!(runs(&edit, "Shift+Delete", Some("Timeline"), platform).as_deref(), Some("edit.rippleDelete"));
        // Script's Clear and the application-wide deletion keys stay
        assert!(edit.for_command("edit.clear").iter().any(|b| b.panel.as_deref() == Some("Script")), "{platform:?}");
        assert_eq!(runs(&default, ",", Some("Timeline"), platform).as_deref(), Some("source.insert"));
        assert_eq!(runs(&default, "Delete", Some("Timeline"), platform).as_deref(), Some("edit.clear"));
    }
    // loading it by name works and has no same-context conflicts on any platform
    s.execute("shortcuts.loadPreset", json!({"name": "Edit (A B T, F9 F10)"})).unwrap();
    assert_eq!(s.shortcuts.preset, crate::shortcuts::RESOLVE_PRESET);
    for platform in [Platform::Windows, Platform::Linux, Platform::Mac] {
        let edit = preset_on(&s, crate::shortcuts::RESOLVE_PRESET, platform);
        assert!(edit.conflicts(platform).is_empty(), "{platform:?}: {:?}", edit.conflicts(platform));
    }
}

/// In the Timeline the Edit set's Cmd+= / Cmd+- zoom instead of resizing the tracks; the bare
/// `=` / `-` keep zooming. FilmCraft Default keeps the track-height keys.
#[test]
fn edit_preset_zooms_the_timeline_instead_of_resizing_tracks() {
    let mut s = Session::default();
    s.shortcuts.register_external(vec![
        CommandInfo::new("view.zoomIn", "Zoom In", &["View"], Some("=")),
        CommandInfo::new("view.zoomOut", "Zoom Out", &["View"], Some("-")),
        CommandInfo::new("timeline.increaseVideoHeight", "Increase Video Tracks Height", &[], None),
        CommandInfo::new("timeline.decreaseVideoHeight", "Decrease Video Tracks Height", &[], None),
    ]);
    for platform in [Platform::Windows, Platform::Linux, Platform::Mac] {
        let edit = preset_on(&s, crate::shortcuts::RESOLVE_PRESET, platform);
        let command = |sc: &Shortcuts, key| runs(sc, key, Some("Timeline"), platform);
        assert_eq!(command(&edit, "Cmd+=").as_deref(), Some("view.zoomIn"), "{platform:?}");
        assert_eq!(command(&edit, "Cmd+-").as_deref(), Some("view.zoomOut"), "{platform:?}");
        assert_eq!(command(&edit, "=").as_deref(), Some("view.zoomIn"), "{platform:?}");
        assert_eq!(command(&edit, "-").as_deref(), Some("view.zoomOut"), "{platform:?}");
        let default = preset_on(&s, crate::shortcuts::DEFAULT_PRESET, platform);
        assert_eq!(command(&default, "Cmd+=").as_deref(), Some("timeline.increaseVideoHeight"), "{platform:?}");
        assert_eq!(command(&default, "Cmd+-").as_deref(), Some("timeline.decreaseVideoHeight"), "{platform:?}");
    }
}

/// With the Timeline focused, the Edit set's Backspace clears the selected clip (leaving a gap)
/// and forward Delete ripple-deletes it (closing the gap); undo restores the clips.
#[test]
fn edit_preset_clears_or_ripples_the_middle_clip_and_undo_restores_it() {
    let mut s = Session::default();
    with_ui_commands(&mut s);
    s.execute("file.newSequence", json!({"fps": 25, "video": 1, "audio": 0})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"seconds": 1, "color": "#006699"})).unwrap()["item"].clone();
    for second in 0..3 {
        s.execute("timeline.place", json!({"item": matte, "track": "V1", "seconds": second})).unwrap();
    }
    let layout = |s: &Session| s.active_sequence().unwrap().video_tracks[0].items.iter().map(|c| (c.id, c.start, c.duration)).collect::<Vec<_>>();
    let before = layout(&s);
    assert_eq!(before.len(), 3);
    assert_eq!(before[0].1 + before[0].2, before[1].1);
    assert_eq!(before[1].1 + before[1].2, before[2].1);
    for platform in [Platform::Windows, Platform::Linux, Platform::Mac] {
        let edit = preset_on(&s, crate::shortcuts::RESOLVE_PRESET, platform);
        for (key, command, last) in [("Backspace", "edit.clear", before[2].1), ("Delete", "edit.rippleDelete", before[1].1)] {
            s.execute("timeline.select", json!({"clips": [before[1].0.0]})).unwrap();
            let resolved = runs(&edit, key, Some("Timeline"), platform).unwrap();
            assert_eq!(resolved, command, "{platform:?} {key}");
            s.execute(&resolved, json!({})).unwrap();
            assert_eq!(layout(&s), [before[0], (before[2].0, last, before[2].2)], "{platform:?} {key}");
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(layout(&s), before);
        }
    }
}

/// A custom set saved from the Edit set with Delete given back to Clear in the Timeline keeps
/// that; the built-in set still ripple-deletes.
#[test]
fn edit_preset_preserves_a_saved_timeline_delete_override() {
    let dir = temp_dir("edit-delete");
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    s.execute("shortcuts.loadPreset", json!({"name": crate::shortcuts::RESOLVE_PRESET})).unwrap();
    s.execute("shortcuts.set", json!({"command": "edit.clear", "keys": "Delete", "panel": "Timeline", "add": true})).unwrap();
    s.execute("shortcuts.savePreset", json!({"name": "Custom clear"})).unwrap();
    let mut reopened = Session::default();
    reopened.shortcuts.set_dir(&dir);
    for (name, command) in [(crate::shortcuts::RESOLVE_PRESET, "edit.rippleDelete"), ("Custom clear", "edit.clear")] {
        reopened.execute("shortcuts.loadPreset", json!({"name": name})).unwrap();
        assert_eq!(runs(&reopened.shortcuts, "Delete", Some("Timeline"), Platform::current()).as_deref(), Some(command), "{name}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// #6234: on Windows the Premiere set keeps the catalog's marker keys, so the unshifted
/// Ctrl+Alt+M clears the selected marker, not every marker; macOS keeps Premiere's pair. Undo
/// brings the markers back (upstream FilmCraft 43f062126 and 80b53aa39).
#[test]
fn premiere_marker_shortcuts_clear_one_or_all_and_undo() {
    for (platform, one, all) in [(Platform::Windows, "Cmd+Alt+M", "Cmd+Alt+Shift+M"), (Platform::Mac, "Alt+M", "Cmd+Alt+M")] {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"fps": 25, "width": 640, "height": 360})).unwrap();
        let premiere = preset_on(&s, crate::shortcuts::PREMIERE_PRESET, platform);
        for time in [0, filmcraft_time::TICKS_PER_SECOND] {
            s.execute("markers.add", json!({"time": time, "target": "program"})).unwrap();
        }
        let original = s.active_sequence().unwrap().markers.clone();
        assert_eq!(original.len(), 2);
        for (keys, remaining) in [(one, 1), (all, 0)] {
            let command = runs(&premiere, keys, Some("Timeline"), platform).unwrap();
            s.execute(&command, json!({"target": "program"})).unwrap();
            assert_eq!(s.active_sequence().unwrap().markers.len(), remaining, "{platform:?} {keys} ran {command}");
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(s.active_sequence().unwrap().markers, original);
        }
    }
}

/// A custom set that put Clear Markers on Ctrl+Alt+M keeps it on Windows; the Premiere and
/// default sets give the key to Clear Selected Marker.
#[test]
fn premiere_marker_shortcuts_leave_saved_windows_bindings_alone() {
    let mut s = Session::default();
    for name in [crate::shortcuts::PREMIERE_PRESET, crate::shortcuts::DEFAULT_PRESET] {
        let sc = preset_on(&s, name, Platform::Windows);
        assert_eq!(runs(&sc, "Cmd+Alt+M", Some("Timeline"), Platform::Windows).as_deref(), Some("markers.clearCurrent"), "{name}");
    }
    s.execute("shortcuts.set", json!({"command": "markers.clearAll", "keys": "Cmd+Alt+M"})).unwrap();
    assert_eq!(runs(&s.shortcuts, "Cmd+Alt+M", Some("Timeline"), Platform::Windows).as_deref(), Some("markers.clearAll"), "a custom set");
}

#[test]
fn custom_presets_persist_export_and_import() {
    let dir = temp_dir("presets");
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    s.execute("shortcuts.set", json!({"command": "sequence.addEdit", "keys": "Cmd+Shift+B"})).unwrap();
    let r = s.execute("shortcuts.savePreset", json!({"name": "My Keys"})).unwrap();
    assert!(std::path::Path::new(r["path"].as_str().unwrap()).exists());
    let p = s.execute("shortcuts.presets", json!({})).unwrap();
    assert_eq!(p["active"], json!("My Keys"));
    assert_eq!(p["custom"], json!(["My Keys"]));
    assert!(s.execute("shortcuts.savePreset", json!({"name": "FilmCraft Default"})).is_err());
    // the active set survives a restart
    let mut t = Shortcuts::new();
    t.set_dir(&dir);
    assert_eq!(t.preset, "My Keys");
    assert_eq!(t.primary("sequence.addEdit").as_deref(), Some("Cmd+Shift+B"));
    // switch away and back
    s.execute("shortcuts.loadPreset", json!({"name": "FilmCraft Default"})).unwrap();
    assert_eq!(s.shortcuts.primary("sequence.addEdit").as_deref(), Some("Cmd+K"));
    s.execute("shortcuts.loadPreset", json!({"name": "My Keys"})).unwrap();
    assert_eq!(s.shortcuts.primary("sequence.addEdit").as_deref(), Some("Cmd+Shift+B"));
    // export, then import a Windows-notation file
    let out = dir.join("export.json");
    s.execute("shortcuts.export", json!({"path": out.to_string_lossy()})).unwrap();
    let f: crate::shortcuts::PresetFile = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    assert!(f.bindings.contains(&Binding { command: "sequence.addEdit".into(), keys: "Cmd+Shift+B".into(), panel: None }));
    let win = dir.join("win.json");
    std::fs::write(
        &win,
        serde_json::to_vec(&json!({"format": "filmcraft-keyboard-shortcuts", "version": 1, "name": "From Windows", "platform": "windows",
            "bindings": [{"command": "edit.undo", "keys": "Ctrl+Z"}, {"command": "sequence.addEdit", "keys": "Ctrl+Alt+K"}, {"command": "no.such", "keys": "K"}]}))
        .unwrap(),
    )
    .unwrap();
    let r = s.execute("shortcuts.import", json!({"path": win.to_string_lossy()})).unwrap();
    assert_eq!(r["name"], json!("From Windows"));
    assert_eq!(s.shortcuts.primary("edit.undo").as_deref(), Some("Cmd+Z"));
    assert_eq!(s.shortcuts.primary("sequence.addEdit").as_deref(), Some("Cmd+Alt+K"));
    assert_eq!(s.shortcuts.bindings.len(), 2, "unknown commands dropped");
    s.execute("shortcuts.deletePreset", json!({"name": "My Keys"})).unwrap();
    assert!(s.execute("shortcuts.deletePreset", json!({"name": "FilmCraft Default"})).is_err());
    assert_eq!(s.execute("shortcuts.presets", json!({})).unwrap()["custom"], json!(["From Windows"]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn list_searches_labels_and_keys() {
    let s = Session::default();
    let r = s.shortcuts.commands();
    assert!(r.iter().any(|c| c.id == "trim.forward"));
    assert!(!r.iter().any(|c| c.id == "timeline.move"), "commands with required params are not bindable");
    // a parameter doc holds parameters only (each optional or with a default): a result
    // description in it would take the command out of this list
    for id in ["clip.replaceFromBin", "clip.replaceFromSource", "clip.replaceFromSourceMatchFrame"] {
        assert!(r.iter().any(|c| c.id == id), "{id} has no required parameter, so it can be bound");
    }
    let mut s = s;
    let v = s.execute("shortcuts.list", json!({"query": "ripple delete"})).unwrap();
    assert!(v.as_array().unwrap().iter().any(|c| c["id"] == "edit.rippleDelete"), "{v}");
    let v = s.execute("shortcuts.list", json!({"query": "cmd+k", "platform": "windows"})).unwrap();
    assert!(v.as_array().unwrap().iter().any(|c| c["id"] == "sequence.addEdit"), "{v}");
    let v = s.execute("shortcuts.list", json!({"panel": "History", "assigned": true})).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 3, "{v}");
}

#[test]
fn default_keymaps_have_no_conflicts_on_any_platform() {
    // The Premiere audit used to check keys on macOS only, so off macOS `⌃9`/`⌘9`, `⌃⇧M`/`⌘⇧M` and
    // `⌃T`/`⌘T` ended up on the same Ctrl key; CI only ran on macOS, so nobody saw it.
    use crate::shortcuts::Platform;
    let s = Session::default();
    for p in [Platform::Mac, Platform::Windows, Platform::Linux] {
        let mut sc = s.shortcuts.clone();
        sc.bindings = sc.builtin_for(crate::shortcuts::DEFAULT_PRESET, p).unwrap();
        assert!(sc.conflicts(p).is_empty(), "{p:?}: {:?}", sc.conflicts(p));
    }
    // macOS keeps every Premiere key it had
    let mac = s.shortcuts.builtin_for(crate::shortcuts::DEFAULT_PRESET, Platform::Mac).unwrap();
    for (cmd, keys) in [("multicam.cutToCamera9", "Ctrl+9"), ("markers.addRange", "Ctrl+Shift+M"), ("graphics.newText", "Cmd+T")] {
        assert!(mac.iter().any(|b| b.command == cmd && b.keys == keys), "{cmd} {keys} on macOS");
    }
}

#[test]
fn a_preset_named_active_does_not_replace_the_active_set() {
    let dir = temp_dir("active-name");
    let mut s = Shortcuts::new();
    s.set_dir(&dir);
    let active = dir.join("Keyboard Shortcuts").join("active.json");
    let before = std::fs::read(&active).ok();
    // a preset file whose own name is "active", imported without activating it
    let file = dir.join("in.json");
    s.export(&file).unwrap();
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    v["name"] = json!("active");
    std::fs::write(&file, serde_json::to_vec(&v).unwrap()).unwrap();
    s.import(&file, false).unwrap();
    assert_eq!(std::fs::read(&active).ok(), before, "the active set file is untouched");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An `active.json` that can't be read is logged and the defaults are used, but it is kept: moved
/// aside to `active.json.unreadable` (numbered when one is there) before the next change writes a
/// fresh `active.json`. It used to be overwritten by that change, losing the user's shortcuts.
#[test]
fn an_unreadable_active_set_is_kept_aside_not_overwritten() {
    let dir = temp_dir("active-unreadable");
    let presets = dir.join("Keyboard Shortcuts");
    std::fs::create_dir_all(&presets).unwrap();
    let active = presets.join("active.json");
    let damaged = b"{\"format\": \"filmcraft-shortcuts\", \"bindings\": [ truncated".to_vec();
    std::fs::write(&active, &damaged).unwrap();
    let mut s = Shortcuts::new();
    s.set_dir(&dir);
    assert_eq!(s.bindings, Shortcuts::new().bindings, "the defaults are used");
    assert_eq!(std::fs::read(presets.join("active.json.unreadable")).unwrap(), damaged, "the unreadable file is kept aside");
    // the next change writes a fresh active set and leaves the kept one alone
    s.set("edit.undo", "F7", None, true, true).unwrap();
    assert!(active.is_file(), "a fresh active set is saved");
    assert_eq!(std::fs::read(presets.join("active.json.unreadable")).unwrap(), damaged);
    assert!(!s.user_presets().iter().any(|n| n.contains("unreadable")), "the kept file is not listed as a preset");
    // a second unreadable one gets its own name
    std::fs::write(&active, b"not json").unwrap();
    let mut t = Shortcuts::new();
    t.set_dir(&dir);
    assert_eq!(std::fs::read(presets.join("active.json.unreadable-1")).unwrap(), b"not json");
    assert_eq!(std::fs::read(presets.join("active.json.unreadable")).unwrap(), damaged);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn presets_named_active_get_their_own_files() {
    let dir = temp_dir("active-paths");
    let mut s = Shortcuts::new();
    s.set_dir(&dir);
    let presets = dir.join("Keyboard Shortcuts");
    let path = |n: &str| s.preset_path(n).unwrap();
    assert_ne!(path("active"), presets.join("active.json"));
    assert_ne!(path("active"), path("active (preset)"), "a preset named like the old redirect must not collide");
    // a mixed-case preset saved by an earlier version stays reachable on a case-sensitive file system
    std::fs::create_dir_all(&presets).unwrap();
    std::fs::write(presets.join("Active.json"), b"{}").unwrap();
    if !presets.join("active.json").exists() {
        assert_eq!(path("Active"), presets.join("Active.json"));
        assert_ne!(path("active"), presets.join("Active.json"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
