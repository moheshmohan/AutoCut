//! Saving over a project file that changed on disk since the session opened or saved it (AV538).

use super::*;
use filmcraft_project::BinEntry;
use serde_json::json;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("fc-save-conflict-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn text(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

/// A project saved at `path`, and the session that saved it.
fn saved(path: &std::path::Path) -> Session {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Film"})).unwrap();
    s.execute("file.saveAs", json!({"path": text(path)})).unwrap();
    s
}

fn opened(path: &std::path::Path) -> Session {
    let mut s = Session::default();
    s.execute("file.open", json!({"path": text(path)})).unwrap();
    s
}

fn bin(s: &mut Session, name: &str) {
    s.execute("file.newBin", json!({"name": name})).unwrap();
}

fn bins(s: &Session) -> Vec<String> {
    let mut names: Vec<String> = s.project.root.children.iter().filter_map(|e| if let BinEntry::Bin(b) = e { Some(b.name.clone()) } else { None }).collect();
    names.sort();
    names
}

/// `command` is refused, names the conflict, and changes neither the file nor the session.
fn refused(s: &mut Session, command: &str, params: Value) {
    let path = s.path.clone().unwrap();
    let before = (std::fs::read(&path).unwrap(), s.project.name.clone(), s.based_on.clone(), s.saved_revision);
    let e = s.execute(command, params.clone()).unwrap_err();
    assert!(matches!(e, EngineError::ProjectFileChanged { .. }), "{command} {params}: {e:?}");
    let e = e.to_string();
    assert!(e.starts_with(PROJECT_FILE_CHANGED) && e.contains("overwrite: true"), "{e}");
    assert!(s.is_dirty(), "{command}: a refused save leaves the project unsaved");
    assert_eq!((std::fs::read(&path).unwrap(), s.project.name.clone(), s.based_on.clone(), s.saved_revision), before, "{command} {params}");
    assert_eq!(s.path.as_deref(), Some(path.as_str()));
}

/// With one project open twice (the app and the command line tool), the last save used to replace the other's.
#[test]
fn a_save_over_another_sessions_save_is_refused_until_overwrite() {
    let d = temp_dir("two");
    let path = d.join("film.fcproj");
    let mut app = saved(&path);
    let mut cli = opened(&path);
    bin(&mut cli, "from the cli");
    cli.execute("file.save", json!({"path": text(&path)})).unwrap();

    bin(&mut app, "from the app");
    refused(&mut app, "file.save", json!({}));
    refused(&mut app, "file.save", json!({"overwrite": false}));
    refused(&mut app, "file.saveAll", json!({}));
    // whatever the project's own file is called, and whichever command writes it
    let other_spelling = text(&d.join(".").join("film.fcproj"));
    for command in ["file.save", "file.saveAs", "file.saveCopy"] {
        refused(&mut app, command, json!({"path": text(&path)}));
        refused(&mut app, command, json!({"path": other_spelling}));
    }
    #[cfg(unix)]
    {
        let link = d.join("link.fcproj");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        refused(&mut app, "file.saveAs", json!({"path": text(&link)}));
    }
    // a refused save makes no copy and leaves no lock or temp file beside the project
    let beside: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).filter(|n| !n.to_string_lossy().ends_with(".fcproj")).collect();
    assert!(beside.is_empty(), "{beside:?}");

    // a copy elsewhere is no conflict; neither is Save As onto another existing file
    let copy = d.join("copy.fcproj");
    app.execute("file.saveCopy", json!({"path": text(&copy)})).unwrap();
    app.execute("file.saveCopy", json!({"path": text(&copy)})).unwrap();
    assert!(app.is_dirty());
    assert_eq!(bins(&opened(&copy)), ["from the app"]);

    app.execute("file.save", json!({"overwrite": true})).unwrap();
    assert!(!app.is_dirty());
    assert_eq!(bins(&opened(&path)), ["from the app"]);
    bin(&mut app, "later");
    app.execute("file.save", json!({})).unwrap();

    // now the other session's file changed under it
    bin(&mut cli, "again");
    refused(&mut cli, "file.save", json!({}));
    cli.execute("file.saveAs", json!({"path": text(&copy)})).unwrap();
    assert_eq!(bins(&opened(&copy)), ["again", "from the cli"]);
    assert_eq!(bins(&opened(&path)), ["from the app", "later"]);
    std::fs::remove_dir_all(&d).unwrap();
}

/// The contents decide: a file of the same length is a change, new times are not, and a deleted
/// file is written again.
#[test]
fn only_other_contents_are_a_conflict() {
    let d = temp_dir("contents");
    let path = d.join("film.fcproj");
    let mut s = saved(&path);
    bin(&mut s, "one");
    // a network drive or a cloud folder touched the file
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(4_000_000_000)).unwrap();
    s.execute("file.save", json!({})).unwrap();

    bin(&mut s, "two");
    std::fs::remove_file(&path).unwrap();
    s.execute("file.save", json!({})).unwrap();
    assert_eq!(bins(&opened(&path)), ["one", "two"]);

    bin(&mut s, "three");
    let mut bytes = std::fs::read(&path).unwrap();
    let at = bytes.windows(3).position(|w| w == b"one").unwrap();
    bytes[at] = b'O';
    std::fs::write(&path, &bytes).unwrap();
    refused(&mut s, "file.save", json!({}));
    // back as it was: no conflict any more
    bytes[at] = b'o';
    std::fs::write(&path, &bytes).unwrap();
    s.execute("file.save", json!({})).unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

/// A session's own saves never stand in its way, by whichever command and name.
#[test]
fn own_saves_follow_each_other() {
    let d = temp_dir("own");
    let (path, other) = (d.join("film.fcproj"), d.join("other.fcproj"));
    let mut s = saved(&path);
    for (i, (command, params)) in [
        ("file.save", json!({})),
        ("file.save", json!({"path": text(&path)})),
        ("file.saveAs", json!({"path": text(&d.join(".").join("film.fcproj"))})),
        ("file.saveCopy", json!({"path": text(&path)})),
        ("file.save", json!({"overwrite": null})),
        ("file.saveAs", json!({"path": text(&other)})),
        ("file.saveAll", json!({})),
        ("file.saveAs", json!({"path": text(&path)})),
        ("file.save", json!({"overwrite": true})),
        ("file.save", json!({})),
    ]
    .into_iter()
    .enumerate()
    {
        bin(&mut s, &format!("bin {i}"));
        s.execute(command, params.clone()).unwrap_or_else(|e| panic!("{i} {command} {params}: {e}"));
    }
    s.execute("file.revert", json!({})).unwrap();
    bin(&mut s, "after revert");
    s.execute("file.save", json!({})).unwrap();
    for bad in [json!("yes"), json!(1), json!([true])] {
        for (command, path) in [("file.save", Value::Null), ("file.saveAs", json!(text(&path))), ("file.saveCopy", json!(text(&other)))] {
            assert!(matches!(s.execute(command, json!({"path": path, "overwrite": bad})), Err(EngineError::BadParams { .. })), "{command} {bad}");
        }
    }
    std::fs::remove_dir_all(&d).unwrap();
}

/// The check and the write are one step for every saver: sessions that save one file at once, each
/// opening it again when refused, lose no edit.
#[test]
fn sessions_saving_at_once_lose_nothing() {
    let d = temp_dir("race");
    let path = d.join("film.fcproj");
    saved(&path);
    let savers: Vec<_> = (0..4)
        .map(|n| {
            let path = path.clone();
            std::thread::spawn(move || {
                for i in 0..8 {
                    loop {
                        let mut s = opened(&path);
                        bin(&mut s, &format!("{n}.{i}"));
                        match s.execute("file.save", json!({})) {
                            Ok(_) => break,
                            Err(EngineError::ProjectFileChanged { .. }) => {}
                            Err(e) => panic!("{e}"),
                        }
                    }
                }
            })
        })
        .collect();
    savers.into_iter().for_each(|t| t.join().unwrap());
    assert_eq!(bins(&opened(&path)).len(), 32);
    std::fs::remove_dir_all(&d).unwrap();
}

fn start_autosave(s: &mut Session, data: &std::path::Path) {
    // loading the preferences sets the process-wide decoder switch
    let _hw = crate::HW_SWITCH.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    s.start_autosave(autosave::AutosaveConfig::new(data)).unwrap();
    s.execute("prefs.set", json!({"key": "autoSave.saveCurrentProject", "value": true})).unwrap();
}

/// "Auto Save also saves the current project" leaves a changed file alone, says so once, and goes
/// on writing its copies.
#[test]
fn auto_save_does_not_replace_a_changed_project_file() {
    let d = temp_dir("auto");
    let path = d.join("film.fcproj");
    let mut app = saved(&path);
    start_autosave(&mut app, &d.join("data"));
    // Auto Save's own save, not heard of yet, stands in the way of neither side
    for name in ["one", "two"] {
        bin(&mut app, name);
        assert!(app.execute("file.autoSaveNow", json!({})).unwrap()["path"].is_string());
        assert_eq!(bins(&opened(&path)), bins(&app), "{name}");
    }
    bin(&mut app, "three");
    app.execute("file.save", json!({})).unwrap();

    let mut cli = opened(&path);
    bin(&mut cli, "from the cli");
    cli.execute("file.save", json!({})).unwrap();
    let theirs = std::fs::read(&path).unwrap();
    app.poll_persistence();
    app.events.clear();
    let mut told = Vec::new();
    for i in 0..3 {
        bin(&mut app, &format!("unsaved {i}"));
        let copy = app.execute("file.autoSaveNow", json!({})).unwrap()["path"].as_str().unwrap().to_string();
        assert_eq!(bins(&opened(std::path::Path::new(&copy))), bins(&app), "the copies go on");
        app.poll_persistence();
        told.extend(app.events.drain(..).filter_map(|e| if let Event::Toast { message, error: true } = e { Some(message) } else { None }));
        assert_eq!(std::fs::read(&path).unwrap(), theirs);
        assert!(app.is_dirty());
    }
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("film.fcproj was changed on disk"), "{told:?}");
    refused(&mut app, "file.save", json!({}));

    // the user chose: Auto Save saves the project again
    app.execute("file.save", json!({"overwrite": true})).unwrap();
    bin(&mut app, "after");
    app.execute("file.autoSaveNow", json!({})).unwrap();
    assert_eq!(bins(&opened(&path)), bins(&app));
    app.poll_persistence();
    assert!(!app.is_dirty());
    app.shutdown();
    std::fs::remove_dir_all(&d).unwrap();
}

/// Recovering over a project file saved since the crash builds on the older file, so saving asks.
#[test]
fn saving_recovered_changes_over_a_newer_project_file_is_refused() {
    let d = temp_dir("recover");
    let (path, data) = (d.join("film.fcproj"), d.join("data"));
    let mut a = saved(&path);
    start_autosave(&mut a, &data);
    bin(&mut a, "unsaved");
    a.persistence.take().unwrap().simulate_crash();
    let mut cli = opened(&path);
    bin(&mut cli, "from the cli");
    cli.execute("file.save", json!({})).unwrap();
    let mut b = Session::default();
    start_autosave(&mut b, &data);
    b.execute("file.recover", json!({})).unwrap();
    assert_eq!(bins(&b), ["unsaved"]);
    refused(&mut b, "file.save", json!({}));
    b.execute("file.save", json!({"overwrite": true})).unwrap();
    b.shutdown();
    std::fs::remove_dir_all(&d).unwrap();
}
