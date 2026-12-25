//! A project with unsaved changes that is replaced: the copy kept of it, and what the commands say
//! ([`crate::replace_project`], upstream #3621 and #5449).

use super::*;
use serde_json::json;
use std::path::{Path, PathBuf};

/// The Demo Project's name, which its versions are named after.
fn demo_name() -> String {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.project.name.clone()
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("fc-replace-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A session with auto-save running in a folder of its own.
fn session(tag: &str) -> (Session, PathBuf) {
    let d = temp_dir(tag);
    let mut s = Session::default();
    s.start_autosave(crate::autosave::AutosaveConfig::new(&d)).unwrap();
    (s, d)
}

fn edited_demo(s: &mut Session, seconds: f64) -> filmcraft_project::Project {
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": seconds})).unwrap();
    assert!(s.is_dirty());
    (*s.project).clone()
}

fn listed(s: &mut Session, name: &str) -> Vec<String> {
    let r = s.execute("file.listAutoSaves", json!({"name": name})).unwrap();
    r["files"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_string()).collect()
}

fn read(path: &str) -> filmcraft_project::Project {
    filmcraft_format::decode(&std::fs::read(path).unwrap()).unwrap().project
}

/// New, Demo, Open and Import with `replace` each keep the project they replace, and say where.
#[test]
fn each_command_that_replaces_a_project_keeps_its_unsaved_changes() {
    let (mut s, d) = session("each");
    let demo = demo_name();
    let other = d.join("other.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": other})).unwrap();
    let wav = d.join("tone.wav");
    std::fs::write(&wav, filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48_000)).unwrap();
    for (n, (command, params)) in [
        ("file.newProject", json!({"name": "Next"})),
        ("file.openDemoProject", json!({})),
        ("file.open", json!({"path": other})),
        ("file.import", json!({"paths": [wav.to_string_lossy()], "replace": true})),
    ]
    .into_iter()
    .enumerate()
    {
        let before = edited_demo(&mut s, 1.0 + n as f64);
        let r = s.execute(command, params).unwrap();
        let copy = r["snapshot"].as_str().unwrap_or_else(|| panic!("{command}: {r}")).to_string();
        assert!(r.get("discardedChanges").is_none(), "{command}: {r}");
        assert_eq!(read(&copy), before, "{command}: the copy is the replaced project");
        let all = listed(&mut s, &demo);
        assert_eq!(all.len(), n + 1, "{command}: each has a file of its own");
        assert!(all.contains(&copy), "{command}");
    }
    s.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_project_without_changes_is_replaced_without_a_copy() {
    let (mut s, d) = session("clean");
    let r = s.execute("file.newProject", json!({"name": "A"})).unwrap();
    assert!(r.get("snapshot").is_none() && r.get("discardedChanges").is_none(), "{r}");
    let path = d.join("p.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let r = s.execute("file.open", json!({"path": path})).unwrap();
    assert!(r.get("snapshot").is_none(), "{r}");
    assert!(listed(&mut s, "p").is_empty());
    s.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

/// #5449: an agent's `file.open` of the project that is already open loaded it from the disk again
/// and threw its unsaved edits away. Without auto-save too: a saved project has a folder.
#[test]
fn opening_the_open_project_again_keeps_its_unsaved_edits() {
    let d = temp_dir("reopen");
    let path = d.join("film.fcproj").to_string_lossy().to_string();
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let edited = (*s.project).clone();
    let r = s.execute("file.open", json!({"path": path})).unwrap();
    assert!(!s.is_dirty() && *s.project != edited, "the saved file is open again");
    let copy = r["snapshot"].as_str().expect("the edits were kept").to_string();
    assert_eq!(read(&copy), edited);
    assert_eq!(listed(&mut s, "film"), vec![copy]);
    let _ = std::fs::remove_dir_all(&d);
}

/// A session that never saved and runs no auto-save has nowhere for a copy: it goes on, and says
/// which project's changes are gone.
#[test]
fn with_nowhere_for_a_copy_the_answer_says_what_was_discarded() {
    let mut s = Session::default();
    let name = edited_demo(&mut s, 1.0).name;
    let r = s.execute("file.newProject", json!({"name": "Next"})).unwrap();
    assert_eq!(r["discardedChanges"], json!(name), "{r}");
    assert!(r.get("snapshot").is_none(), "{r}");
    assert_eq!(s.project.name, "Next");
}

/// A copy that cannot be written stops the command, and the project stays; `force` goes on.
#[test]
fn a_copy_that_cannot_be_written_keeps_the_project_open() {
    let (mut s, d) = session("refused");
    // a file where the auto-save folder would be
    let folder = d.join(filmcraft_format::autosave::AUTO_SAVE_DIR);
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::write(&folder, b"not a folder").unwrap();
    let before = edited_demo(&mut s, 1.0);
    for (command, params) in [
        ("file.newProject", json!({"name": "Next"})),
        ("file.openDemoProject", json!({})),
        ("file.import", json!({"paths": ["/nonexistent/clip.mp4"], "replace": true})),
    ] {
        let e = s.execute(command, params).unwrap_err();
        assert!(matches!(e, EngineError::UnsavedChanges(_)), "{command}: {e:?}");
        assert!(e.to_string().contains("\"force\": true"), "{command}: {e}");
        assert!(s.is_dirty() && *s.project == before, "{command}: nothing was replaced");
    }
    let r = s.execute("file.newProject", json!({"name": "Next", "force": true})).unwrap();
    assert_eq!(r["discardedChanges"], json!(before.name), "{r}");
    assert_eq!(s.project.name, "Next");
    s.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

/// With one version kept, the copy of the replaced project takes the place of the version that is
/// being opened: that project is open, and unsaved, since no file holds it any more.
#[test]
fn opening_the_only_version_kept_leaves_it_open_and_unsaved() {
    let (mut s, d) = session("only-version");
    s.prefs.auto_save.max_versions = 1;
    let first = edited_demo(&mut s, 1.0);
    let version = s.execute("file.newProject", json!({"name": "A"})).unwrap()["snapshot"].as_str().unwrap().to_string();
    edited_demo(&mut s, 2.0);
    let r = s.execute("file.open", json!({"path": version})).unwrap();
    assert!(Path::new(r["snapshot"].as_str().unwrap()).exists(), "{r}");
    assert_eq!(*s.project, first);
    assert!(!Path::new(&version).exists() && s.is_dirty(), "nothing on disk holds it");
    s.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

/// Another project's versions are listed only from an auto-save folder, and the folders a session
/// remembers are limited to those used last.
#[test]
fn versions_are_listed_only_from_auto_save_folders() {
    let (mut s, d) = session("folders");
    let elsewhere = d.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("other-2026-01-01_00-00-00-1767225600.fcproj"), b"x").unwrap();
    let e = s.execute("file.listAutoSaves", json!({"name": "other", "dir": elsewhere})).unwrap_err().to_string();
    assert!(e.contains("auto-save folder"), "{e}");
    // replaces an edited project saved in folder `n`; the folder its copy went to
    let replace = |s: &mut Session, n: usize| {
        let dir = d.join(format!("folder{n}"));
        std::fs::create_dir_all(&dir).unwrap();
        s.execute("file.saveAs", json!({"path": dir.join("film.fcproj").to_string_lossy()})).unwrap();
        s.execute("file.newBin", json!({"name": "Edit"})).unwrap();
        let r = s.execute("file.newProject", json!({"name": "Next"})).unwrap();
        let folder = Path::new(r["snapshot"].as_str().unwrap()).parent().unwrap().to_path_buf();
        assert!(folder.starts_with(&dir), "beside the replaced project: {folder:?}");
        folder
    };
    let list = |s: &mut Session, dir: &Path| s.execute("file.listAutoSaves", json!({"name": "film", "dir": dir}));
    let dirs: Vec<PathBuf> = (0..16).map(|n| replace(&mut s, n)).collect();
    assert_eq!(replace(&mut s, 0), dirs[0], "the first folder again");
    replace(&mut s, 16);
    assert_eq!(s.snapshot_dirs.len(), 16);
    assert_eq!(list(&mut s, &dirs[0]).unwrap()["files"].as_array().map(Vec::len), Some(2), "used again, still listed");
    assert!(list(&mut s, &dirs[1]).is_err(), "the folder left longest is the one dropped");
    s.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

/// A project made from a template replaces the open one as the others do.
#[test]
fn a_project_from_a_template_keeps_the_one_it_replaces() {
    let (mut s, d) = session("template");
    let template = d.join("ep.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAsTemplate", json!({"path": template})).unwrap();
    let before = edited_demo(&mut s, 1.0);
    let r = s.execute("file.newProjectFromTemplate", json!({"template": template, "name": "Ep 2"})).unwrap();
    assert_eq!(read(r["snapshot"].as_str().unwrap_or_else(|| panic!("{r}"))), before);
    assert!(s.project.name == "Ep 2" && !s.is_dirty());
    s.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

/// So does a recovery: refused when no copy of the open project can be written, unless `force`.
#[test]
fn a_recovery_goes_on_without_a_copy_only_with_force() {
    let (mut a, d) = session("recover");
    a.execute("file.newBin", json!({"name": "from the crash"})).unwrap();
    a.sync_persistence();
    let crashed = (*a.project).clone();
    a.persistence.take().unwrap().simulate_crash();
    let mut b = Session::default();
    b.start_autosave(crate::autosave::AutosaveConfig::new(&d)).unwrap();
    let folder = d.join(filmcraft_format::autosave::AUTO_SAVE_DIR);
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::write(&folder, b"not a folder").unwrap();
    let before = edited_demo(&mut b, 1.0);
    let e = b.execute("file.recover", json!({})).unwrap_err();
    assert!(matches!(e, EngineError::UnsavedChanges(_)), "{e:?}");
    assert!(*b.project == before && b.recovery_candidates().len() == 1, "nothing was replaced");
    let r = b.execute("file.recover", json!({"force": true})).unwrap();
    assert_eq!(r["discardedChanges"], json!(before.name), "{r}");
    assert_eq!(*b.project, crashed);
    b.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}
