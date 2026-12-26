//! `.fcproj` save/open through the command interface: schema envelope, legacy upgrade, Save a Copy,
//! Revert.

use super::*;
use serde_json::json;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("fc-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn saved_file_is_versioned_and_save_copy_keeps_state() {
    let d = temp_dir("schema");
    let path = d.join("p.fcproj").to_string_lossy().to_string();
    let mut s = demo();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(v["schema_version"], filmcraft_format::schema_for(&s.project));
    assert_eq!(v["format"], "filmcraft.project");
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    assert!(s.is_dirty());
    let copy = d.join("copy.fcproj").to_string_lossy().to_string();
    s.execute("file.saveCopy", json!({"path": copy})).unwrap();
    assert!(s.is_dirty(), "Save a Copy leaves the project unsaved");
    assert_eq!(s.path.as_deref(), Some(path.as_str()));
    let mut t = Session::default();
    t.execute("file.open", json!({"path": copy})).unwrap();
    assert_eq!(*t.project, *s.project);
    // Revert discards the edit.
    s.execute("file.revert", json!({})).unwrap();
    assert!(!s.is_dirty());
    assert_ne!(*t.project, *s.project);
    assert!(!Session::default().is_enabled("file.revert"), "nothing to revert to before a save");
    // No temp files left next to the project.
    let stray: Vec<_> = std::fs::read_dir(&d).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).collect();
    assert!(stray.is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn legacy_project_opens_and_first_save_keeps_a_backup() {
    let d = temp_dir("legacy");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../format/tests/fixtures/v1-edit.fcproj");
    let path = d.join("old.fcproj");
    std::fs::copy(&fixture, &path).unwrap();
    let p = path.to_string_lossy().to_string();
    let mut s = Session::default();
    let r = s.execute("file.open", json!({"path": p})).unwrap();
    assert_eq!(r["schemaVersion"], 1);
    assert_eq!(r["migrated"], true);
    assert_eq!(s.project.name, "Legacy Edit");
    assert!(s.drain_events().iter().any(|e| matches!(e, Event::Toast { message, .. } if message.contains("Upgraded"))));
    let r = s.execute("file.save", json!({})).unwrap();
    let backup = r["backup"].as_str().unwrap().to_string();
    assert!(backup.ends_with("old (schema v1 backup).fcproj"), "{backup}");
    assert_eq!(std::fs::read(&backup).unwrap(), std::fs::read(&fixture).unwrap());
    let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(v["schema_version"], filmcraft_format::schema_for(&s.project));
    // Second save: no new backup.
    assert!(s.execute("file.save", json!({})).unwrap()["backup"].is_null());
    // A file from the future is refused clearly.
    let mut v = v;
    v["schema_version"] = json!(filmcraft_format::SCHEMA_VERSION + 1);
    std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
    let e = Session::default().execute("file.open", json!({"path": p})).unwrap_err().to_string();
    assert!(e.contains("newer version of FilmCraft"), "{e}");
    let _ = std::fs::remove_dir_all(&d);
}

/// #6899: another project's backup under the same name stays, and this one gets its own.
#[test]
fn first_save_keeps_the_original_beside_another_projects_backup() {
    let d = temp_dir("legacy-taken");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../format/tests/fixtures/v1-edit.fcproj");
    let original = std::fs::read(fixture).unwrap();
    let path = d.join("old.fcproj");
    std::fs::write(&path, &original).unwrap();
    let taken = d.join("old (schema v1 backup).fcproj");
    std::fs::write(&taken, b"another project's backup").unwrap();
    let mut s = Session::default();
    s.execute("file.open", json!({"path": path})).unwrap();
    let r = s.execute("file.save", json!({})).unwrap();
    let backup = r["backup"].as_str().unwrap_or_else(|| panic!("no backup: {r}"));
    assert_eq!(std::fs::read(backup).unwrap(), original);
    assert_eq!(std::fs::read(&taken).unwrap(), b"another project's backup");
    let _ = std::fs::remove_dir_all(&d);
}

/// #6899: a copy saved over the open project's own file, and its path written another way, replace the original too.
#[test]
fn save_copy_and_save_as_over_the_open_older_project_keep_the_original() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../format/tests/fixtures/v1-edit.fcproj");
    let original = std::fs::read(fixture).unwrap();
    for (command, target) in [("file.saveCopy", "old.fcproj"), ("file.saveAs", "sub/../old.fcproj")] {
        let d = temp_dir("legacy-over-itself");
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let path = d.join("old.fcproj");
        std::fs::write(&path, &original).unwrap();
        let mut s = Session::default();
        s.execute("file.open", json!({"path": path})).unwrap();
        s.execute(command, json!({"path": d.join(target)})).unwrap();
        assert_ne!(std::fs::read(&path).unwrap(), original, "the premise: {command} wrote the project");
        assert_eq!(std::fs::read(d.join("old (schema v1 backup).fcproj")).unwrap(), original, "{command}");
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// #6899: the backup of a private project is private, and a link to the project is not taken for one.
#[cfg(unix)]
#[test]
fn first_save_keeps_a_private_original_private_and_apart_from_the_project() {
    use std::os::unix::fs::PermissionsExt;
    let d = temp_dir("legacy-private");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../format/tests/fixtures/v1-edit.fcproj");
    let original = std::fs::read(fixture).unwrap();
    let path = d.join("old.fcproj");
    std::fs::write(&path, &original).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(&path, d.join("old (schema v1 backup).fcproj")).unwrap();
    let mut s = Session::default();
    s.execute("file.open", json!({"path": path})).unwrap();
    let r = s.execute("file.save", json!({})).unwrap();
    let backup = r["backup"].as_str().unwrap_or_else(|| panic!("no backup: {r}"));
    assert_eq!(std::fs::read(backup).unwrap(), original);
    assert_eq!(std::fs::metadata(backup).unwrap().permissions().mode() & 0o777, 0o600);
    let _ = std::fs::remove_dir_all(&d);
}

/// #6899: while the original can't be read there is no backup, so the save leaves it alone and says so.
#[test]
fn first_save_leaves_an_original_it_cannot_read() {
    /// The file system, with files that open for writing only.
    struct WriteOnly;
    impl Services for WriteOnly {
        fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            FsServices.write_file(path, data)
        }
    }
    let d = temp_dir("legacy-unreadable");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../format/tests/fixtures/v1-edit.fcproj");
    let original = std::fs::read(fixture).unwrap();
    let path = d.join("old.fcproj");
    std::fs::write(&path, &original).unwrap();
    let mut s = Session::default();
    s.execute("file.open", json!({"path": path})).unwrap();
    s.services = std::sync::Arc::new(WriteOnly);
    // (without `overwrite` the save stops before: whether the file changed can't be told either)
    let e = s.execute("file.save", json!({"overwrite": true})).unwrap_err().to_string();
    assert!(e.contains("old.fcproj") && e.contains("backup"), "{e}");
    assert_eq!(std::fs::read(&path).unwrap(), original);
    // once it can be read, the same save keeps it
    s.services = std::sync::Arc::new(FsServices);
    let r = s.execute("file.save", json!({})).unwrap();
    assert_eq!(std::fs::read(r["backup"].as_str().unwrap()).unwrap(), original);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn project_is_named_after_its_file() {
    let d = temp_dir("name");
    let mut s = demo();
    let a = d.join("Apollo 11 - Tranquility.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": a})).unwrap();
    assert_eq!(s.project.name, "Apollo 11 - Tranquility");
    assert_eq!(s.project.root.name, "Apollo 11 - Tranquility");
    assert!(!s.is_dirty(), "renaming on Save As is not an edit");
    // Save a Copy keeps the current name.
    let c = d.join("Backup copy.fcproj").to_string_lossy().to_string();
    s.execute("file.saveCopy", json!({"path": c})).unwrap();
    assert_eq!(s.project.name, "Apollo 11 - Tranquility");
    s.execute("file.open", json!({"path": c})).unwrap();
    assert_eq!(s.project.name, "Apollo 11 - Tranquility");
    let _ = std::fs::remove_dir_all(&d);
}

/// A Save As that cannot write its file leaves the project's name as it was.
#[test]
fn failed_save_as_keeps_the_project_name() {
    let d = temp_dir("name-failed");
    let mut s = demo();
    let (name, root) = (s.project.name.clone(), s.project.root.name.clone());
    let missing = d.join("no such folder").join("Renamed.fcproj").to_string_lossy().to_string();
    assert!(s.execute("file.saveAs", json!({"path": missing})).is_err());
    assert_eq!(s.project.name, name);
    assert_eq!(s.project.root.name, root);
    assert_eq!(s.path, None);
    let _ = std::fs::remove_dir_all(&d);
}

/// A bounded read refuses an oversize file before its bytes are read (audit: FilmCraft F1).
#[test]
fn bounded_read_refuses_a_file_over_the_limit() {
    let d = temp_dir("bounded-read");
    let path = d.join("p.fcproj");
    std::fs::write(&path, b"12345").unwrap();
    let path = path.to_string_lossy().to_string();
    assert_eq!(FsServices.read_file_bounded(&path, 5).unwrap(), b"12345");
    let e = FsServices.read_file_bounded(&path, 4).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
    assert!(e.to_string().contains("over the 4 byte limit"), "{e}");
    let _ = std::fs::remove_dir_all(&d);
}

/// #1545: `file.newProject` answers with the project it made (name and revision, as
/// `project_inspect` reports them) instead of `null`.
#[test]
fn new_project_answers_with_its_name_and_revision() {
    let mut s = Session::default();
    let r = s.execute("file.newProject", json!({"name": "Trailer"})).unwrap();
    assert_eq!(r["name"], "Trailer");
    assert_eq!(r["revision"].as_u64(), Some(s.revision));
    assert_eq!(s.project.name, "Trailer");
    let r = s.execute("file.newProject", json!({})).unwrap();
    assert_eq!(r["name"], "Untitled", "the default name");
}

/// Media paths are stored relative to the project file, so the project and the media beside it
/// keep working when the folder moves to another drive, share or machine (#3067). Files from
/// older builds hold absolute paths and open the same as before.
#[test]
fn media_paths_are_stored_relative_to_the_project_file() {
    let d = temp_dir("rel-paths");
    let media = d.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let clip = media.join("clip.mov");
    crate::media_test_util::make_movie(&clip, filmcraft_media::DemoScene::OceanSunset, 64, 36, 4);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [clip.to_string_lossy()]})).unwrap();
    assert_eq!(r["errors"], json!([]), "{r}");
    let item = filmcraft_project::ItemId(r["items"][0].as_u64().unwrap());
    let proj = d.join("cut.fcproj");
    s.execute("file.saveAs", json!({"path": proj.to_string_lossy()})).unwrap();
    // the file holds the relative form; the session keeps the path it imported
    let loaded = filmcraft_format::decode(&std::fs::read(&proj).unwrap()).unwrap();
    let m = loaded.project.item(item).and_then(|i| i.as_media()).unwrap();
    assert_eq!(m.media, filmcraft_project::MediaRef::File { path: "media/clip.mov".into() });
    assert!(
        matches!(&s.project.item(item).unwrap().as_media().unwrap().media, filmcraft_project::MediaRef::File { path } if path == clip.to_string_lossy().as_ref())
    );
    // Save As to another folder rebases the stored path, it does not blindly copy it.
    let other = d.join("nested").join("saveas.fcproj");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    s.execute("file.saveAs", json!({"path": other.to_string_lossy()})).unwrap();
    let loaded = filmcraft_format::decode(&std::fs::read(&other).unwrap()).unwrap();
    let m = loaded.project.item(item).and_then(|i| i.as_media()).unwrap();
    assert_eq!(m.media, filmcraft_project::MediaRef::File { path: "../media/clip.mov".into() });
    // Move the whole folder: the moved project opens with its media found.
    // Windows does not rename a folder with files open in it: close the session first.
    drop(s);
    let moved = temp_dir("rel-paths-moved");
    std::fs::remove_dir(&moved).unwrap();
    std::fs::rename(&d, &moved).unwrap();
    let mut t = Session::default();
    let r = t.execute("file.open", json!({"path": moved.join("cut.fcproj").to_string_lossy()})).unwrap();
    assert_eq!(r["missingMedia"], json!(0), "{r}");
    let m = t.project.item(item).and_then(|i| i.as_media()).unwrap();
    assert_eq!(m.media, filmcraft_project::MediaRef::File { path: moved.join("media").join("clip.mov").to_string_lossy().into_owned() });
    assert!(t.media.full_res_source(&t.project, item, &*t.services).is_some(), "the moved media opens");
    assert_eq!(t.media.offline_status(item), None);
    // the Save As copy in the moved folder finds it too
    let mut n = Session::default();
    let r = n.execute("file.open", json!({"path": moved.join("nested").join("saveas.fcproj").to_string_lossy()})).unwrap();
    assert_eq!(r["missingMedia"], json!(0), "{r}");
    // A file written by an older build holds absolute paths; it opens and finds its media too.
    let mut doc: Value = serde_json::from_slice(&std::fs::read(moved.join("cut.fcproj")).unwrap()).unwrap();
    doc["project"]["items"][item.0.to_string()]["kind"]["Media"]["media"]["File"]["path"] = json!(moved.join("media").join("clip.mov").to_string_lossy());
    let old = moved.join("old.fcproj");
    std::fs::write(&old, serde_json::to_vec(&doc).unwrap()).unwrap();
    let mut u = Session::default();
    let r = u.execute("file.open", json!({"path": old.to_string_lossy()})).unwrap();
    assert_eq!(r["missingMedia"], json!(0), "{r}");
    let _ = std::fs::remove_dir_all(&moved);
}

/// The media and proxy paths of `item` in a loaded project.
fn file_paths(p: &filmcraft_project::Project, item: filmcraft_project::ItemId) -> (String, Option<String>) {
    let m = p.item(item).and_then(|i| i.as_media()).unwrap();
    let path = |r: &filmcraft_project::MediaRef| match r {
        filmcraft_project::MediaRef::File { path } => path.clone(),
        other => panic!("not a file: {other:?}"),
    };
    (path(&m.media), m.proxy.as_ref().map(path))
}

/// A project file also keeps the absolute path of each file it stores relative, and opening falls
/// back to it: a template copied alone to another folder still finds its media and proxy. A whole
/// template folder copied while the original is still there uses the copy's media, or the
/// original's with `media.findMedia` set to the saved location.
#[test]
fn a_project_file_copied_away_from_its_media_still_finds_it() {
    let d = temp_dir("saved-paths");
    let template_dir = d.join("Templates");
    std::fs::create_dir_all(template_dir.join("media")).unwrap();
    let clip = template_dir.join("media").join("logo.mov");
    let proxy = template_dir.join("media").join("logo proxy.mov");
    crate::media_test_util::make_movie(&clip, filmcraft_media::DemoScene::OceanSunset, 64, 36, 4);
    crate::media_test_util::make_movie(&proxy, filmcraft_media::DemoScene::OceanSunset, 32, 18, 4);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [clip.to_string_lossy()]})).unwrap();
    let item = filmcraft_project::ItemId(r["items"][0].as_u64().unwrap());
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy.to_string_lossy()})).unwrap();
    let template = template_dir.join("intro.fcproj");
    s.execute("file.saveAs", json!({"path": template.to_string_lossy()})).unwrap();
    let in_memory = file_paths(&s.project, item);
    assert!(s.project.saved_media_paths.is_empty(), "the session's project keeps none");
    drop(s);

    // The file stores both paths relative, as before.
    let stored = filmcraft_format::decode(&std::fs::read(&template).unwrap()).unwrap().project;
    let (media, proxy_path) = file_paths(&stored, item);
    assert!(!std::path::Path::new(&media).is_absolute() && !std::path::Path::new(proxy_path.as_deref().unwrap()).is_absolute());

    // Copied alone into a folder with no media beside it: both files are still found.
    let episode = d.join("Videos").join("Episode 1");
    std::fs::create_dir_all(&episode).unwrap();
    let copy = episode.join("episode.fcproj");
    std::fs::copy(&template, &copy).unwrap();
    let mut t = Session::default();
    let r = t.execute("file.open", json!({"path": copy.to_string_lossy()})).unwrap();
    assert_eq!(r["missingMedia"], json!(0), "{r}");
    assert_eq!(file_paths(&t.project, item), in_memory);
    assert!(t.project.saved_media_paths.is_empty(), "used up on open");
    // Saved again from there, the copy keeps working when copied once more.
    t.execute("file.save", json!({})).unwrap();
    drop(t);
    let again = d.join("Videos").join("episode 2.fcproj");
    std::fs::copy(&copy, &again).unwrap();
    let mut t = Session::default();
    assert_eq!(t.execute("file.open", json!({"path": again.to_string_lossy()})).unwrap()["missingMedia"], json!(0));
    drop(t);

    // The whole folder copied, the original still in place.
    let folder_copy = d.join("Episode 2");
    std::fs::create_dir_all(folder_copy.join("media")).unwrap();
    for name in ["logo.mov", "logo proxy.mov"] {
        std::fs::copy(template_dir.join("media").join(name), folder_copy.join("media").join(name)).unwrap();
    }
    std::fs::copy(&template, folder_copy.join("intro.fcproj")).unwrap();
    let open = |find: &str| {
        let mut u = Session::default();
        u.execute("prefs.set", json!({"key": "media.findMedia", "value": find})).unwrap();
        let r = u.execute("file.open", json!({"path": folder_copy.join("intro.fcproj").to_string_lossy()})).unwrap();
        assert_eq!(r["missingMedia"], json!(0), "{r}");
        file_paths(&u.project, item)
    };
    let (copy_media, copy_proxy) = open("relativeFirst");
    assert!(copy_media.starts_with(folder_copy.to_string_lossy().as_ref()) && copy_proxy.unwrap().starts_with(folder_copy.to_string_lossy().as_ref()));
    assert_eq!(open("savedLocationFirst"), in_memory);

    // A file written before the absolute paths has nothing to fall back to.
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&template).unwrap()).unwrap();
    doc["project"].as_object_mut().unwrap().remove("saved_media_paths");
    let older = episode.join("older.fcproj");
    std::fs::write(&older, serde_json::to_vec(&doc).unwrap()).unwrap();
    let mut w = Session::default();
    assert_ne!(w.execute("file.open", json!({"path": older.to_string_lossy()})).unwrap()["missingMedia"], json!(0));
    drop(w);
    let _ = std::fs::remove_dir_all(&d);
}

/// A project an older build saved holds absolute media paths: it opens with exactly those paths in
/// the session and every item reads its file, as before AV192; a path to a file that is not there
/// stays as stored and reads as missing; and the project file is left untouched until it is saved.
/// Saving then stores the media beside it relative to it, and the media elsewhere the way that
/// resolves back to the same file.
#[test]
fn projects_with_absolute_media_paths_open_and_resolve_as_before() {
    let d = temp_dir("abs-paths");
    let (inside, outside) = (d.join("project").join("media"), d.join("library"));
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let (a, b) = (inside.join("a.mov"), outside.join("b.mov"));
    crate::media_test_util::make_movie(&a, filmcraft_media::DemoScene::OceanSunset, 64, 36, 4);
    crate::media_test_util::make_movie(&b, filmcraft_media::DemoScene::CityNight, 64, 36, 4);
    let gone = outside.join("gone.mov");
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [a.to_string_lossy(), b.to_string_lossy()]})).unwrap();
    assert_eq!(r["errors"], json!([]), "{r}");
    let ids: Vec<filmcraft_project::ItemId> = r["items"].as_array().unwrap().iter().map(|v| filmcraft_project::ItemId(v.as_u64().unwrap())).collect();
    assert_eq!(ids.len(), 2);
    let proj = d.join("project").join("cut.fcproj");
    s.execute("file.saveAs", json!({"path": proj.to_string_lossy()})).unwrap();
    // the project as an older build wrote it: every path absolute, one of them to a missing file,
    // and no saved absolute paths to fall back to (AV324)
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&proj).unwrap()).unwrap();
    doc["project"].as_object_mut().unwrap().remove("saved_media_paths");
    let file = |id: filmcraft_project::ItemId| format!("/project/items/{}/kind/Media/media/File/path", id.0);
    *doc.pointer_mut(&file(ids[0])).unwrap() = json!(a.to_string_lossy());
    *doc.pointer_mut(&file(ids[1])).unwrap() = json!(b.to_string_lossy());
    let old = d.join("project").join("old.fcproj");
    let bytes = serde_json::to_vec(&doc).unwrap();
    std::fs::write(&old, &bytes).unwrap();
    let mut missing = doc.clone();
    *missing.pointer_mut(&file(ids[1])).unwrap() = json!(gone.to_string_lossy());
    let old_missing = d.join("project").join("old-missing.fcproj");
    std::fs::write(&old_missing, serde_json::to_vec(&missing).unwrap()).unwrap();

    let mut t = Session::default();
    let r = t.execute("file.open", json!({"path": old.to_string_lossy()})).unwrap();
    assert_eq!(r["missingMedia"], json!(0), "{r}");
    for (id, path) in ids.iter().zip([&a, &b]) {
        let m = t.project.item(*id).and_then(|i| i.as_media()).unwrap();
        assert_eq!(m.media, filmcraft_project::MediaRef::File { path: path.to_string_lossy().into_owned() }, "the stored absolute path, as it was");
        assert_eq!(t.media.follow(&path.to_string_lossy()), Ok(path.to_string_lossy().into_owned()));
        assert!(t.media.full_res_source(&t.project, *id, &*t.services).is_some(), "{} opens", path.display());
    }
    assert_eq!(std::fs::read(&old).unwrap(), bytes, "opening does not rewrite the file");

    let mut u = Session::default();
    let r = u.execute("file.open", json!({"path": old_missing.to_string_lossy()})).unwrap();
    assert_eq!(r["missingMedia"], json!(1), "{r}");
    let m = u.project.item(ids[1]).and_then(|i| i.as_media()).unwrap();
    assert_eq!(m.media, filmcraft_project::MediaRef::File { path: gone.to_string_lossy().into_owned() }, "a missing file keeps its stored path");

    // saved again: beside the project relative to it, elsewhere relative too where that resolves back
    t.execute("file.save", json!({})).unwrap();
    let loaded = filmcraft_format::decode(&std::fs::read(&old).unwrap()).unwrap();
    let stored = |id: filmcraft_project::ItemId| match &loaded.project.item(id).and_then(|i| i.as_media()).unwrap().media {
        filmcraft_project::MediaRef::File { path } => path.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(stored(ids[0]), "media/a.mov");
    let b_stored = stored(ids[1]);
    assert_eq!(crate::doc_path::resolve(&b_stored, Some(&old)), Ok(b.to_string_lossy().into_owned()), "{b_stored}");
    let _ = std::fs::remove_dir_all(&d);
}

/// Opening the demo after a saved project must not keep that path: Save would overwrite it.
#[test]
fn open_demo_project_clears_saved_path_so_save_does_not_overwrite() {
    let d = temp_dir("demo-path");
    let original = d.join("original.fcproj").to_string_lossy().to_string();
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Original"})).unwrap();
    s.execute("file.newBin", json!({"name": "ORIGINAL"})).unwrap();
    s.execute("file.saveAs", json!({"path": original})).unwrap();
    s.execute("file.openDemoProject", json!({})).unwrap();
    assert!(s.path.is_none(), "demo is unsaved, like New Project");
    let err = s.execute("file.save", json!({})).unwrap_err().to_string();
    assert!(err.contains("no path") || err.contains("Save As"), "{err}");
    let mut reopen = Session::default();
    reopen.execute("file.open", json!({"path": original})).unwrap();
    assert!(
        reopen.project.root.children.iter().any(|e| matches!(e, filmcraft_project::BinEntry::Bin(b) if b.name == "ORIGINAL")),
        "original.fcproj still has the ORIGINAL bin"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// Script items survive a save in the current schema and in a hand-stamped older one (upstream
/// 3a8b45b93, its Script half): opened, saved and reopened, the script reads back the same.
#[test]
fn saving_current_and_older_projects_preserves_scripts() {
    let d = temp_dir("script-saves");
    let mut source = demo();
    let script =
        source.execute("script.importText", json!({"name": "Camera notes", "text": "Opening shot\nHold on the slate"})).unwrap()["item"].as_u64().unwrap();
    let params = json!({"item": script});
    let before = source.execute("script.inspect", params.clone()).unwrap();
    for schema in [18, filmcraft_format::SCRIPT_SCHEMA] {
        let path = d.join(format!("script-v{schema}.fcproj"));
        source.execute("file.saveCopy", json!({"path": path})).unwrap();
        if schema < filmcraft_format::SCRIPT_SCHEMA {
            let mut document: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            document["schema_version"] = json!(schema);
            std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
        }
        let mut session = Session::default();
        assert_eq!(session.execute("file.open", json!({"path": path})).unwrap()["schemaVersion"], schema);
        session.execute("file.save", json!({})).unwrap();
        let mut reopened = Session::default();
        assert_eq!(reopened.execute("file.open", json!({"path": path})).unwrap()["schemaVersion"], filmcraft_format::SCRIPT_SCHEMA);
        assert_eq!(reopened.execute("script.inspect", params.clone()).unwrap(), before);
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A project without Script items is still written as schema 18, so builds from before Lined
/// Script (AutoCut 0.15.0) keep opening it, and opening it again is no upgrade. Adding a script
/// writes the Script schema, and the first such save keeps the schema 18 file as a backup.
#[test]
fn only_saves_with_scripts_use_the_script_schema_and_back_up_the_older_file() {
    let d = temp_dir("script-schema");
    let path = d.join("p.fcproj").to_string_lossy().to_string();
    let mut s = demo();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let read = |p: &str| -> Value { serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap() };
    assert_eq!(read(&path)["schema_version"], 18, "no raw settings or scripts: written as v18");
    let mut t = Session::default();
    let r = t.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!((r["schemaVersion"].as_u64(), r["migrated"].as_bool()), (Some(18), Some(false)));
    assert!(!t.drain_events().iter().any(|e| matches!(e, Event::Toast { message, .. } if message.contains("Upgraded"))));
    assert!(t.execute("file.save", json!({})).unwrap()["backup"].is_null(), "a schema 18 project saves as one, with no backup");
    t.execute("script.importText", json!({"name": "Scene 1", "text": "INT. HOUSE\nHello."})).unwrap();
    let r = t.execute("file.save", json!({})).unwrap();
    let backup = r["backup"].as_str().unwrap().to_string();
    assert!(backup.ends_with("p (schema v18 backup).fcproj"), "{backup}");
    assert_eq!(read(&backup)["schema_version"], 18);
    assert_eq!(read(&path)["schema_version"], filmcraft_format::SCRIPT_SCHEMA);
    assert!(t.execute("file.save", json!({})).unwrap()["backup"].is_null(), "only the first save makes a backup");
    let mut u = Session::default();
    let r = u.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!((r["schemaVersion"].as_u64(), r["migrated"].as_bool()), (Some(u64::from(filmcraft_format::SCRIPT_SCHEMA)), Some(false)));
    assert_eq!(*u.project, *t.project);
    let _ = std::fs::remove_dir_all(&d);
}

/// A one-second silent mono WAV, a file any launch can be asked to open.
fn silent_wav(dir: &std::path::Path) -> String {
    let data = vec![0u8; 16_000];
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    for v in [16u32, 0x0001_0001, 8000, 16_000, 0x0010_0002] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(data.len() as u32).to_le_bytes());
    b.extend_from_slice(&data);
    let path = dir.join("silence.wav");
    std::fs::write(&path, b).unwrap();
    path.to_string_lossy().to_string()
}

#[test]
fn opening_a_file_at_launch_does_not_mark_the_project_edited() {
    let d = temp_dir("startup-import");
    let wav = silent_wav(&d);
    // a clean project (the demo, or an empty one) stays clean, with the file imported
    for mut s in [demo(), Session::default()] {
        assert!(!s.is_dirty());
        let before = s.project.items.len();
        s.import_startup_media(std::slice::from_ref(&wav)).unwrap();
        assert!(s.project.items.len() > before, "the file is imported");
        assert!(!s.is_dirty(), "opening a file just to look at it is not an edit");
    }
    // a project opened from a file has the import only in memory: closing still asks to save
    let mut s = demo();
    let saved = temp_dir("startup-import-saved").join("saved.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    assert!(!s.is_dirty());
    s.import_startup_media(std::slice::from_ref(&wav)).unwrap();
    assert!(s.is_dirty(), "the import is not in the saved file");
    // unsaved changes stay unsaved, and a plain import is still an edit
    let mut s = demo();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    s.import_startup_media(std::slice::from_ref(&wav)).unwrap();
    assert!(s.is_dirty());
    let mut s = demo();
    s.execute("file.import", json!({"paths": [wav]})).unwrap();
    assert!(s.is_dirty());
    let _ = std::fs::remove_dir_all(&d);
}

/// The auto-save worker hears that the launch import left the project clean: it keeps no changed
/// snapshot to journal, which a crash before the first poll would offer to recover.
#[test]
fn opening_a_file_at_launch_tells_auto_save_the_project_is_clean() {
    let d = temp_dir("startup-import-autosave");
    let wav = silent_wav(&d);
    let mut s = Session::default();
    s.start_autosave(crate::autosave::AutosaveConfig::new(d.join("data"))).unwrap();
    s.import_startup_media(std::slice::from_ref(&wav)).unwrap();
    let sent = s.persistence.as_ref().and_then(|p| p.last_sent.clone()).unwrap();
    assert_eq!(sent.revision, sent.saved_revision, "the worker was last told the project is clean");
    s.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}
