//! Tests of [`super`]: records join the undo step before them and merge, `provenance.show` reads
//! every state a record can be in and refuses hostile parameters, and importing a project keeps
//! its items' records.

use std::path::Path;

use filmcraft_project::provenance::{self as pv, Origin, Provenance};
use serde_json::{Value, json};

use super::*;
use crate::media_test_util::tmp_dir;

/// A short mono WAV `name` in `dir`.
fn wav(dir: &Path, name: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, filmcraft_media::wav::write_wav16(&vec![0.25; 4800], 1, 48_000)).unwrap();
    p.to_string_lossy().into_owned()
}

fn import(s: &mut Session, path: &str) -> ItemId {
    let r = s.execute("file.import", json!({"paths": [path]})).unwrap();
    ItemId(r["items"][0].as_u64().unwrap())
}

/// `provenance.show`'s row of `item`.
fn shown(s: &mut Session, item: ItemId) -> Value {
    let r = s.execute(SHOW, json!({"items": [item.0]})).unwrap();
    r["items"][0].clone()
}

#[test]
fn a_record_joins_the_undo_step_before_it_and_merges() {
    let dir = tmp_dir("prov-record");
    let path = wav(&dir, "take.wav");
    let mut s = Session::default();
    let undo0 = s.history.undo.len();
    let item = import(&mut s, &path);
    let steps = s.history.undo.len();
    record(&mut s, item, generated(Some(recipe("audio.generate", json!({"kind": "whoosh", "seed": 4}), Some(4), true)), Some("ab".into())));
    assert_eq!(s.history.undo.len(), steps, "no undo step of its own");
    let row = shown(&mut s, item);
    assert_eq!(row["provenance"]["format"], pv::FORMAT);
    assert_eq!(row["provenance"]["origin"], "generated");
    assert_eq!(row["provenance"]["recipe"]["seed"], 4);
    assert_eq!(row["provenance"]["recipe"]["app"]["version"], env!("CARGO_PKG_VERSION"));
    // a second record merges: the recipe stays, the file gains what it says
    record(&mut s, item, Provenance { file: Some(pv::FileInfo { captured: Some("2026-01-01T00:00:00Z".into()), ..Default::default() }), ..Default::default() });
    let row = shown(&mut s, item);
    assert_eq!(row["provenance"]["recipe"]["command"], "audio.generate");
    assert_eq!(row["provenance"]["file"]["sha256"], "ab");
    assert_eq!(row["provenance"]["file"]["captured"], "2026-01-01T00:00:00Z");
    // undoing the import takes the record with it; redoing brings both back
    while s.history.undo.len() > undo0 {
        s.undo();
    }
    assert!(s.project.item(item).is_none());
    while s.redo().is_some() {}
    assert_eq!(shown(&mut s, item)["provenance"]["recipe"]["seed"], 4);
    // an item that is not there records nothing, and nothing breaks
    let before = s.project.clone();
    record(&mut s, ItemId(999_999), Provenance::new(Origin::Local));
    assert_eq!(*s.project, *before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_record_that_cannot_be_written_leaves_the_item_alone() {
    let dir = tmp_dir("prov-newer");
    let mut s = Session::default();
    let item = import(&mut s, &wav(&dir, "a.wav"));
    let newer = json!({"format": pv::FORMAT, "version": 99, "origin": "local"}).to_string();
    s.edit("t", |p, _| {
        p.item_mut(item).unwrap().metadata.insert(pv::METADATA_KEY.into(), newer.clone());
        Ok(())
    })
    .unwrap();
    record(&mut s, item, Provenance::new(Origin::Generated));
    assert_eq!(s.project.item(item).unwrap().metadata[pv::METADATA_KEY], newer);
    assert!(shown(&mut s, item)["error"].as_str().is_some_and(|e| e.contains("newer")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn show_refuses_hostile_parameters_and_reports_broken_records() {
    let mut s = Session::default();
    for bad in [json!({"items": 3}), json!({"items": ["a"]}), json!({"items": [-1]}), json!({"items": [1.5]}), json!({"items": [999_999]})] {
        assert!(s.execute(SHOW, bad.clone()).is_err(), "{bad}");
    }
    let many: Vec<u64> = (0..=MAX_SHOW as u64).collect();
    assert!(s.execute(SHOW, json!({"items": many})).is_err());
    assert_eq!(s.execute(SHOW, json!({})).unwrap()["items"], json!([]));
    // records in every state
    let dir = tmp_dir("prov-show");
    let a = import(&mut s, &wav(&dir, "a.wav"));
    let b = import(&mut s, &wav(&dir, "b.wav"));
    let c = import(&mut s, &wav(&dir, "c.wav"));
    let damaged = json!({"format": pv::FORMAT, "version": 1, "origin": "local", "file": {"bytes": "many"}}).to_string();
    s.edit("t", |p, _| {
        p.item_mut(a).unwrap().metadata.insert(pv::METADATA_KEY.into(), "{broken".into());
        p.item_mut(b).unwrap().metadata.insert(pv::METADATA_KEY.into(), damaged);
        p.item_mut(c).unwrap().metadata.remove(pv::METADATA_KEY);
        Ok(())
    })
    .unwrap();
    let r = s.execute(SHOW, json!({})).unwrap();
    let rows = r["items"].as_array().unwrap().clone();
    let row = |id: ItemId| rows.iter().find(|x| x["item"] == id.0).cloned().unwrap();
    assert!(row(a)["error"].is_string() && row(a)["provenance"].is_null(), "{}", row(a));
    assert_eq!(row(b)["provenance"]["origin"], "local");
    assert_eq!(row(b)["issues"].as_array().map(Vec::len), Some(1), "{}", row(b));
    assert!(row(c)["provenance"].is_null() && row(c).get("error").is_none());
    // the record is the entry points' to write, not a metadata field to set by hand
    let key = filmcraft_project::find::metadata_id(pv::METADATA_KEY);
    assert!(s.execute("metadata.set", json!({"item": c.0, "field": key, "value": "{}"})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn importing_a_project_keeps_its_items_records() {
    let dir = tmp_dir("prov-project");
    let path = wav(&dir, "voice.wav");
    let mut a = Session::default();
    let item = import(&mut a, &path);
    record(&mut a, item, generated(Some(recipe("audio.generate", json!({"kind": "chime", "seed": 9}), Some(9), true)), None));
    let before = shown(&mut a, item)["provenance"].clone();
    assert_eq!(before["recipe"]["seed"], 9);
    let project = dir.join("Source.fcproj");
    a.execute("file.saveAs", json!({"path": project})).unwrap();
    let mut b = Session::default();
    let r = b.execute("file.import", json!({"paths": [project]})).unwrap();
    let ids: Vec<ItemId> = r["documents"][0]["items"].as_array().unwrap().iter().map(|v| ItemId(v.as_u64().unwrap())).collect();
    let copy = ids.into_iter().find(|id| b.project.item(*id).is_some_and(|it| it.name == "voice.wav")).expect("the media item came in");
    assert_eq!(shown(&mut b, copy)["provenance"], before);
    // and a reopened project reads it the same
    let mut c = Session::default();
    c.execute("file.open", json!({"path": project})).unwrap();
    assert_eq!(shown(&mut c, item)["provenance"], before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn catalogue_pins_do_not_depend_on_order() {
    let a = catalog_pin([("b.bin", "22"), ("a.bin", "11")]);
    let b = catalog_pin([("a.bin", "11"), ("b.bin", "22")]);
    assert_eq!(a, b);
    assert!(a.starts_with("catalog:") && a.len() == "catalog:".len() + 64);
    assert_ne!(a, catalog_pin([("a.bin", "11"), ("b.bin", "23")]));
    assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(rfc3339(0).as_deref(), Some("1970-01-01T00:00:00Z"));
    assert_eq!(rfc3339(i64::MAX), None);
}
