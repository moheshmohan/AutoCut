//! Headless UI tests of the Project Changed on Disk prompt: a Save that would replace what another
//! session saved into the same project file asks Overwrite / Save a Copy / Cancel, also when the
//! save is the one of the Quit, Close, New or Open prompt.

use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;

use filmcraft_engine::Session;
use filmcraft_engine::project::BinEntry;
use serde_json::json;

use crate::clip_dialogs_ui::Driver;
use crate::support::Drive;

/// The bins (top level) of the project file at `path`.
fn bins(path: &Path) -> Vec<String> {
    let mut s = Session::default();
    s.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    s.project.root.children.iter().filter_map(|e| if let BinEntry::Bin(b) = e { Some(b.name.clone()) } else { None }).collect()
}

/// The app with a saved project open that another session then saved too (its bin `Theirs`), and
/// the app's own unsaved bin `Ours`.
fn changed_behind_the_app(tag: &str) -> (Driver, PathBuf) {
    let dir = std::env::temp_dir().join(format!("fc-save-conflict-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cut.fcproj");
    let mut d = Driver::new();
    d.exec("file.saveAs", json!({"path": path.to_string_lossy()}));
    let mut other = Session::default();
    other.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    other.execute("file.newBin", json!({"name": "Theirs"})).unwrap();
    other.execute("file.save", json!({})).unwrap();
    d.exec("file.newBin", json!({"name": "Ours"}));
    assert!(d.app().session.is_dirty());
    (d, path)
}

fn has_prompt(d: &mut Driver) -> bool {
    d.has("saveConflict.overwrite") && d.has("saveConflict.saveCopy") && d.has("saveConflict.cancel")
}

#[test]
fn save_asks_before_it_replaces_a_changed_project_file() {
    let (mut d, path) = changed_behind_the_app("save");
    let theirs = std::fs::read(&path).unwrap();
    assert_eq!(d.menu("file.save")["dialog"], "saveConflict");
    assert!(has_prompt(&mut d));
    assert!(d.harness.ctx.memory(|m| m.top_modal_layer()).is_some(), "the prompt is a modal");
    // nothing behind it runs, and nothing is written yet
    let undo = d.app().session.history.undo.len();
    let (tx, rx) = channel();
    d.app().command_inbox = Some(rx);
    tx.send("edit.undo".to_string()).unwrap();
    d.frames(2);
    assert_eq!(d.app().session.history.undo.len(), undo, "the menu bar does nothing behind the prompt");
    assert_eq!(std::fs::read(&path).unwrap(), theirs);
    // Cancel (and Escape) keep both the file and the unsaved changes
    d.click("saveConflict.cancel");
    assert!(d.app().ui.clip_dialog.is_none() && d.app().session.is_dirty());
    d.menu("file.save");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(d.app().ui.clip_dialog.is_none() && d.app().session.is_dirty());
    assert_eq!(std::fs::read(&path).unwrap(), theirs);
    // Overwrite saves; the next Save has nothing to ask
    d.menu("file.save");
    d.click("saveConflict.overwrite");
    assert!(d.app().ui.clip_dialog.is_none() && !d.app().session.is_dirty());
    assert_eq!(bins(&path).iter().filter(|b| *b == "Ours" || *b == "Theirs").collect::<Vec<_>>(), ["Ours"]);
    d.exec("file.newBin", json!({"name": "More"}));
    assert!(d.menu("file.save").get("dialog").is_none());
    assert!(!d.app().session.is_dirty());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// An agent's `engine.execute` can't answer a prompt: it gets the error, named so that it can be
/// recognised, and `overwrite` is its Overwrite.
#[test]
fn an_agents_save_gets_the_error_instead_of_the_prompt() {
    let (mut d, path) = changed_behind_the_app("agent");
    let theirs = std::fs::read(&path).unwrap();
    let r = d.call("engine.execute", json!({"command": "file.save", "params": {}}));
    assert_eq!(r["ok"], json!(false), "{r}");
    assert!(r["error"].to_string().contains(filmcraft_engine::PROJECT_FILE_CHANGED), "{r}");
    d.frames(2);
    assert!(d.app().ui.clip_dialog.is_none() && d.app().session.is_dirty());
    assert_eq!(std::fs::read(&path).unwrap(), theirs);
    d.exec("file.save", json!({"overwrite": true}));
    assert!(!d.app().session.is_dirty());
    assert_ne!(std::fs::read(&path).unwrap(), theirs);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// Quit ▸ Save on a changed file asks; Cancel there cancels the quit, Overwrite saves and quits.
#[test]
fn cancel_on_the_changed_file_cancels_the_quit() {
    let (mut d, path) = changed_behind_the_app("quit");
    let theirs = std::fs::read(&path).unwrap();
    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose));
    d.frames(2);
    d.click("quit.save");
    assert!(has_prompt(&mut d), "the save was refused: the question is asked");
    assert!(!d.app().quit_confirmed);
    d.click("saveConflict.cancel");
    assert!(d.app().ui.clip_dialog.is_none());
    assert!(!d.app().quit_confirmed && d.app().session.is_dirty(), "the quit is off, the changes are kept");
    assert_eq!(std::fs::read(&path).unwrap(), theirs);
    // quitting again asks again, and Overwrite goes on with the quit
    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose), "the window still asks");
    d.frames(2);
    d.click("quit.save");
    d.click("saveConflict.overwrite");
    assert!(d.app().quit_confirmed && !d.app().session.is_dirty());
    assert!(bins(&path).contains(&"Ours".to_string()));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// Close ▸ Save on a changed file: Save a Copy writes the work beside the other session's, then the
/// project closes. A cancelled file dialog, and the changed file itself, bring the question back.
#[test]
fn save_a_copy_keeps_both_and_closes() {
    let (mut d, path) = changed_behind_the_app("close");
    let theirs = std::fs::read(&path).unwrap();
    let copy = path.with_file_name("ours.fcproj");
    let mut answers = vec![None, Some(path.to_string_lossy().into_owned()), Some(copy.to_string_lossy().into_owned())];
    d.app().hooks.pick_save = Some(Box::new(move |_| if answers.is_empty() { None } else { answers.remove(0) }));
    d.menu("file.closeProject");
    d.click("closeProject.save");
    assert!(has_prompt(&mut d));
    d.click("saveConflict.saveCopy");
    assert!(has_prompt(&mut d), "the file dialog was cancelled");
    assert_eq!(d.app().ui.clip_dialog.as_ref().unwrap().error, "");
    d.click("saveConflict.saveCopy");
    assert!(has_prompt(&mut d), "that is the changed file");
    assert!(!d.app().ui.clip_dialog.as_ref().unwrap().error.is_empty());
    assert!(d.app().session.is_dirty() && d.app().session.path.is_some(), "nothing closed so far");
    d.click("saveConflict.saveCopy");
    assert!(d.app().ui.clip_dialog.is_none());
    assert!(d.app().session.path.is_none() && !d.app().session.is_dirty(), "the project closed");
    assert_eq!(std::fs::read(&path).unwrap(), theirs, "the other session's file is as it was");
    assert!(bins(&copy).contains(&"Ours".to_string()));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// The prompt answers `ui.dialog.*` too, but only an explicit choice: a bare confirm never
/// replaces someone's work. Open ▸ Save goes on with the open after it.
#[test]
fn a_bare_confirm_never_overwrites() {
    let (mut d, path) = changed_behind_the_app("confirm");
    let theirs = std::fs::read(&path).unwrap();
    let second = path.with_file_name("second.fcproj");
    Session::default().execute("file.saveAs", json!({"path": second.to_string_lossy()})).unwrap();
    let chosen = second.to_string_lossy().into_owned();
    let pick = chosen.clone();
    d.app().hooks.pick_open_project = Some(Box::new(move || Some(pick.clone())));
    d.menu("file.open");
    d.click("openProject.save");
    assert!(has_prompt(&mut d));
    for p in [json!({}), json!({"choice": "ok"})] {
        let r = d.call("ui.dialog.confirm", p);
        assert_eq!(r["ok"], json!(false), "{r}");
        assert!(r["error"].to_string().contains("overwrite, saveCopy, cancel"), "{r}");
    }
    assert_eq!(std::fs::read(&path).unwrap(), theirs);
    d.ok("ui.dialog.confirm", json!({"choice": "overwrite"}));
    d.frames(3);
    assert!(d.app().ui.clip_dialog.is_none());
    assert_eq!(d.app().session.path.as_deref(), Some(chosen.as_str()), "saved, then the chosen project opened");
    assert!(bins(&path).contains(&"Ours".to_string()));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
