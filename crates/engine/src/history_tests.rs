//! The History panel menu: `history.deleteRedoable` (Delete Redoable Actions) forgets the steps
//! Redo would bring back, and `history.clear` (Clear History) forgets every step. Neither one
//! changes the project or its unsaved state.

use serde_json::json;

use crate::Session;

/// The demo project with three labeled edits, then two of them undone.
fn three_edits_two_undone() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    for name in ["A", "B", "C"] {
        s.execute("file.newBin", json!({"name": name})).unwrap();
    }
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    s
}

/// The undo and redo steps of `history.list`, without its `log` (when steps were made, undone
/// and redone: what happened still happened after the steps are forgotten).
fn steps(s: &mut Session) -> serde_json::Value {
    let list = s.execute("history.list", json!({})).unwrap();
    json!({"undo": list["undo"], "redo": list["redo"]})
}

#[test]
fn delete_redoable_actions_forgets_the_undone_steps_only() {
    let mut s = three_edits_two_undone();
    let before = s.execute("history.list", json!({})).unwrap();
    assert_eq!(before["redo"].as_array().unwrap().len(), 2, "{before}");
    let project = s.project.clone();
    let dirty = s.is_dirty();

    let r = s.execute("history.deleteRedoable", json!({})).unwrap();
    assert_eq!(r, json!({"deleted": 2}));
    let after = s.execute("history.list", json!({})).unwrap();
    assert_eq!(after["undo"], before["undo"], "the steps Undo takes back stay");
    assert_eq!(after["redo"], json!([]));
    assert_eq!(*s.project, *project, "the project does not change");
    assert_eq!(s.is_dirty(), dirty);
    assert!(s.execute("edit.redo", json!({})).is_err(), "nothing is left to redo");
    // Undo still takes back the step before
    s.execute("edit.undo", json!({})).unwrap();
    // with nothing to redo the command is disabled
    s.history.redo.clear();
    assert!(s.execute("history.deleteRedoable", json!({})).is_err());
}

#[test]
fn clear_history_forgets_every_step_and_keeps_the_project() {
    let mut s = three_edits_two_undone();
    let undo = s.history.undo.len();
    assert!(undo > 0);
    let project = s.project.clone();
    let dirty = s.is_dirty();

    let r = s.execute("history.clear", json!({})).unwrap();
    assert_eq!(r, json!({"deleted": undo + 2}));
    assert_eq!(steps(&mut s), json!({"undo": [], "redo": []}));
    assert_eq!(*s.project, *project, "the project does not change");
    assert_eq!(s.is_dirty(), dirty);
    assert!(s.execute("edit.undo", json!({})).is_err());
    assert!(s.execute("history.clear", json!({})).is_err(), "an empty history has nothing to clear");

    // a new edit starts a new history and can be undone
    s.execute("file.newBin", json!({"name": "D"})).unwrap();
    assert_eq!(s.history.undo.len(), 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *project);
}

fn rename(s: &mut Session, name: &str) -> crate::Result<()> {
    s.edit("Rename", |p, _| {
        p.root.name = name.to_string();
        Ok(())
    })
}

/// `one_undo_step` holds one copy of the project however many edits it makes, also with groups
/// inside it, and keeps what was done when part of it panics (upstream #5794).
#[test]
fn one_undo_step_keeps_only_the_project_from_before_it() {
    let mut s = Session::default();
    s.history.limit = 2;
    for name in ["Older", "Newer"] {
        rename(&mut s, name).unwrap();
    }
    s.one_undo_step("Many", |s| {
        for n in 0..5 {
            rename(s, &format!("G{n}")).unwrap();
            s.edit_group("Group", |s| {
                rename(s, "in a group")?;
                rename(s, "in a group too")
            })
            .unwrap();
            s.edit_group::<()>("Fails", |s| {
                rename(s, "rolled back")?;
                Err(crate::EngineError::NoSequence)
            })
            .unwrap_err();
            assert_eq!(s.project.root.name, "in a group too");
            s.one_undo_step("Inner", |s| rename(s, "inner")).unwrap();
            assert_eq!(s.history.undo.len(), 3);
        }
    });
    let steps = |s: &Session| -> Vec<(String, String)> { s.history.undo.iter().map(|h| (h.0.clone(), h.1.root.name.clone())).collect() };
    let step = |label: &str, before: &str| (label.to_string(), before.to_string());
    assert_eq!(steps(&s), [step("Rename", "Older"), step("Many", "Newer")]);
    // the log has the step, not every edit folded into it
    let groups = s.history.log.iter().filter(|e| e.action == "group" && e.label == "Many").count();
    assert_eq!(groups, 1);
    assert!(s.history.log.iter().filter(|e| e.action == "edit").count() <= 3, "{:?}", s.history.log);

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        s.one_undo_step("Panics", |s| {
            rename(s, "kept").unwrap();
            panic!("a bad file");
        })
    }));
    assert!(panicked.is_err());
    assert_eq!(s.project.root.name, "kept");
    assert_eq!(steps(&s), [step("Many", "Newer"), step("Panics", "inner")]);
    rename(&mut s, "Next").unwrap();
    assert_eq!(steps(&s), [step("Panics", "inner"), step("Rename", "kept")], "edits are steps of their own again");
    assert_eq!(s.history.limit, 2);
}

/// A `one_undo_step` that edits nothing makes no step and leaves what could be redone.
#[test]
fn one_undo_step_without_edits_leaves_the_history_alone() {
    let mut s = Session::default();
    rename(&mut s, "A").unwrap();
    s.undo();
    let r = s.one_undo_step("Nothing", |_| 7);
    assert_eq!(r, 7);
    assert_eq!((s.history.undo.len(), s.history.redo.len()), (0, 1));
}

#[test]
fn history_commands_ignore_unexpected_parameters() {
    for p in [json!(null), json!([1, 2]), json!({"deleted": -1}), json!("x")] {
        let mut s = three_edits_two_undone();
        let undo = s.history.undo.len();
        assert_eq!(s.execute("history.deleteRedoable", p.clone()).unwrap(), json!({"deleted": 2}), "{p}");
        assert_eq!(s.history.undo.len(), undo, "{p}");
        assert_eq!(s.execute("history.clear", p.clone()).unwrap(), json!({"deleted": undo}), "{p}");
        assert_eq!(steps(&mut s), json!({"undo": [], "redo": []}), "{p}");
    }
}

/// At a full undo history a command that folds several edits into one step is still one step.
/// The oldest step used to be dropped at each of its edits, so nothing was folded: the command
/// became several steps and one Undo took back only its last edit.
#[test]
fn a_full_history_still_folds_a_command_into_one_undo_step() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let limit = s.history.limit;
    for i in 0..limit + 3 {
        s.execute("file.newBin", json!({"name": format!("bin {i}")})).unwrap();
    }
    assert_eq!(s.history.undo.len(), limit, "the history is full");
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].item;
    let before = s.project.clone();
    let oldest = s.history.undo[1].1.clone();
    // a new sequence and its clips: two edits or more, folded into one step
    s.execute("file.newSequenceFromClip", json!({"items": [clip.0]})).unwrap();
    assert_eq!(s.history.undo.len(), limit, "one step in, the oldest one out");
    assert!(std::sync::Arc::ptr_eq(&s.history.undo[0].1, &oldest), "only the oldest step was dropped");
    assert_eq!(s.history.undo.last().map(|u| u.0.as_str()), Some("New Sequence From Clip"));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *before, "one Undo takes the whole command back");
}

/// An edit made outside a command still keeps the history at its limit.
#[test]
fn an_edit_outside_a_command_keeps_the_history_at_its_limit() {
    let mut s = Session::default();
    s.history.limit = 3;
    for i in 0..5 {
        s.edit(&format!("Edit {i}"), |p, _| {
            p.notes = format!("{i}");
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(s.history.undo.iter().map(|u| u.0.as_str()).collect::<Vec<_>>(), ["Edit 2", "Edit 3", "Edit 4"]);
}
