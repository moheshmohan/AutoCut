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
    std::fs::write(&p, filmcraft_media::wav::write_wav16(&[0.25f32; 4800], 1, 48_000)).unwrap();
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

#[test]
fn an_import_records_the_file_and_where_it_was() {
    let dir = tmp_dir("prov-import");
    let path = wav(&dir, "a.wav");
    let mut s = Session::default();
    let undo0 = s.history.undo.len();
    let item = import(&mut s, &path);
    assert_eq!(s.history.undo.len(), undo0 + 1, "the record is part of the import's step");
    let identity = s.project.item(item).unwrap().as_media().unwrap().identity.unwrap();
    let rec = pv::of_item(s.project.item(item).unwrap()).unwrap().unwrap().record;
    assert_eq!(rec.origin, Some(Origin::Local));
    let f = rec.file.unwrap();
    assert_eq!(f.name.as_deref(), Some("a.wav"));
    assert_eq!(f.identity(), Some(identity));
    assert_eq!(f.sha256, None, "imports are not hashed again");
    let local = rec.local.unwrap();
    assert_eq!(local.imported_from.as_deref(), Some(path.as_str()));
    assert!(local.imported_at.as_deref().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).is_some());
    assert!(rec.google_photos.is_none() && rec.recipe.is_none());
    // undone, the item and its record go
    s.undo();
    assert!(s.project.item(item).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_picker_sidecar_makes_a_google_photos_pick_and_a_bad_one_is_ignored() {
    let dir = tmp_dir("prov-picker");
    let mut s = Session::default();
    // a video: the picker's download is a re-encode
    let clip = wav(&dir, "clip.wav");
    let side = json!({"title": "clip.mp4", "created": "2024-05-17T09:30:00Z", "googlePhotosId": "made-up-item-1", "mimeType": "video/mp4"});
    std::fs::write(format!("{clip}.json"), side.to_string()).unwrap();
    let item = import(&mut s, &clip);
    let rec = pv::of_item(s.project.item(item).unwrap()).unwrap().unwrap().record;
    assert_eq!(rec.origin, Some(Origin::GooglePhotos));
    let g = rec.google_photos.unwrap();
    assert_eq!(g.media_item_id.as_deref(), Some("made-up-item-1"));
    assert_eq!(g.filename.as_deref(), Some("clip.mp4"));
    assert_eq!(g.download.as_deref(), Some("pickerReencode"));
    assert_eq!(rec.file.unwrap().captured.as_deref(), Some("2024-05-17T09:30:00Z"), "the capture date is the sidecar's");
    // a photo: no claim about how it came
    let photo = wav(&dir, "photo.wav");
    std::fs::write(format!("{photo}.json"), json!({"googlePhotosId": "made-up-item-2", "mimeType": "image/jpeg"}).to_string()).unwrap();
    let item = import(&mut s, &photo);
    let g = pv::of_item(s.project.item(item).unwrap()).unwrap().unwrap().record.google_photos.unwrap();
    assert_eq!((g.media_item_id.as_deref(), g.download), (Some("made-up-item-2"), None));
    // hostile sidecars: the import goes on as a plain one
    let long_id = "x".repeat(600);
    let big = format!("{{\"googlePhotosId\":\"id\",\"pad\":\"{}\"}}", "p".repeat(1 << 20));
    let sidecars = [
        "not json".to_string(),
        json!({"googlePhotosId": ""}).to_string(),
        json!({"googlePhotosId": 7}).to_string(),
        json!({"googlePhotosId": long_id}).to_string(),
        json!({"title": "no id"}).to_string(),
        big,
    ];
    for (i, text) in sidecars.iter().enumerate() {
        let f = wav(&dir, &format!("bad{i}.wav"));
        std::fs::write(format!("{f}.json"), text).unwrap();
        let item = import(&mut s, &f);
        let rec = pv::of_item(s.project.item(item).unwrap()).unwrap().unwrap().record;
        assert_eq!(rec.origin, Some(Origin::Local), "sidecar {i}");
        assert!(rec.google_photos.is_none(), "sidecar {i}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A pick imported before the picker's sidecar was read (or before records existed) gains its
/// media item when it is picked again (`file.import` with `reuse`, as photos pick and add do):
/// one step when the record changes, none after.
#[test]
fn a_reused_pick_gains_its_google_photos_item_once() {
    let dir = tmp_dir("prov-reuse");
    let mut s = Session::default();
    let clip = wav(&dir, "clip.wav");
    let item = import(&mut s, &clip);
    assert!(pv::of_item(s.project.item(item).unwrap()).unwrap().unwrap().record.google_photos.is_none());
    std::fs::write(format!("{clip}.json"), json!({"googlePhotosId": "made-up-item-3", "mimeType": "video/mp4"}).to_string()).unwrap();
    let steps = s.history.undo.len();
    let r = s.execute("file.import", json!({"paths": [clip], "reuse": true})).unwrap();
    assert_eq!(r["reused"], json!([item.0]));
    assert_eq!(s.history.undo.len(), steps + 1);
    let rec = pv::of_item(s.project.item(item).unwrap()).unwrap().unwrap().record;
    assert_eq!(rec.origin, Some(Origin::GooglePhotos));
    assert_eq!(rec.google_photos.and_then(|g| g.media_item_id).as_deref(), Some("made-up-item-3"));
    assert_eq!(rec.local.and_then(|l| l.imported_from).as_deref(), Some(clip.as_str()), "the first import's path stays");
    s.execute("file.import", json!({"paths": [clip], "reuse": true})).unwrap();
    assert_eq!(s.history.undo.len(), steps + 1, "nothing changed, no step");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Google Photos pick of hundreds of files (`file.import` of 300 paths with `reuse`, as photos
/// pick does) is one undo step with every file's record, even with the history full: undone once,
/// every item and its record go and only the oldest step made room; redone, all of it comes back.
/// Picked again after more sidecars appeared, the records the reuse adds are one step too
/// (upstream #5794 with the fork's provenance).
#[test]
fn an_import_of_300_files_is_one_undo_step_with_its_records() {
    let dir = tmp_dir("prov-300");
    let mut s = Session::default();
    let limit = s.history.limit;
    for n in 0..limit {
        s.edit("Rename", |p, _| {
            p.root.name = format!("R{n}");
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(s.history.undo.len(), limit, "the history is full");
    let side = |f: &str, i: usize| {
        std::fs::write(format!("{f}.json"), json!({"googlePhotosId": format!("made-up-item-{i}"), "mimeType": "video/mp4"}).to_string()).unwrap()
    };
    let paths: Vec<String> = (0..300)
        .map(|i| {
            // every file its own content (`reuse` finds a file by its content too): a tone of its
            // own pitch (a constant sample can read as another format: 0x2147 repeated puts
            // MPEG-TS sync bytes 188 bytes apart)
            let f = dir.join(format!("pick{i:03}.wav"));
            let tone: Vec<f32> = (0..4800).map(|k| (k as f32 * 0.01 * (i + 1) as f32).sin() * 0.25).collect();
            std::fs::write(&f, filmcraft_media::wav::write_wav16(&tone, 1, 48_000)).unwrap();
            let f = f.to_string_lossy().into_owned();
            if i % 3 == 0 {
                side(&f, i);
            }
            f
        })
        .collect();
    let before = s.project.clone();
    let second_oldest = s.history.undo[1].1.clone();
    let r = s.execute("file.import", json!({"paths": paths, "reuse": true})).unwrap();
    let items: Vec<ItemId> = r["items"].as_array().unwrap().iter().map(|i| ItemId(i.as_u64().unwrap())).collect();
    assert_eq!(items.len(), 300, "{}", r["errors"]);
    assert_eq!(r["reused"], json!([]));
    assert_eq!(s.history.undo.len(), limit, "one step in, one out");
    assert_eq!(s.history.undo.last().map(|h| h.0.as_str()), Some("Import"));
    assert!(std::sync::Arc::ptr_eq(&s.history.undo[0].1, &second_oldest), "only the oldest step made room");
    let pick = |s: &Session, item: ItemId| record_of(s, item).google_photos.and_then(|g| g.media_item_id);
    for (i, item) in items.iter().enumerate() {
        let rec = record_of(&s, *item);
        assert_eq!(rec.local.and_then(|l| l.imported_from).as_deref(), Some(paths[i].as_str()), "{i}");
        assert_eq!(pick(&s, *item), (i % 3 == 0).then(|| format!("made-up-item-{i}")), "{i}");
    }
    let imported = s.project.clone();

    // undone once: every item and its record go; the edits before it stay
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *before);
    assert!(items.iter().all(|i| s.project.item(*i).is_none()));
    assert_eq!(s.project.root.name, format!("R{}", limit - 1));
    // redone: all of it comes back, records included
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(*s.project, *imported);
    assert_eq!(pick(&s, items[3]).as_deref(), Some("made-up-item-3"));

    // picked again once the other sidecars appeared: every item reused, the records they gain one step
    for (i, f) in paths.iter().enumerate().filter(|(i, _)| i % 3 != 0) {
        side(f, i);
    }
    let steps = s.history.undo.len();
    let r = s.execute("file.import", json!({"paths": paths, "reuse": true})).unwrap();
    assert_eq!(r["reused"].as_array().map(Vec::len), Some(300), "{}", r["errors"]);
    assert_eq!(s.history.undo.len(), steps, "a full history: one step in, one out");
    assert_eq!(s.history.undo.last().map(|h| h.0.as_str()), Some("Import"));
    assert!(items.iter().enumerate().all(|(i, item)| pick(&s, *item) == Some(format!("made-up-item-{i}"))));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *imported, "one undo takes every added record back");
    assert_eq!(pick(&s, items[1]), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The record of `item`, read.
fn record_of(s: &Session, item: ItemId) -> Provenance {
    pv::of_item(s.project.item(item).unwrap()).unwrap().unwrap().record
}

/// The file identity of `item`.
fn identity(s: &Session, item: ItemId) -> filmcraft_project::MediaIdentity {
    s.project.item(item).unwrap().as_media().unwrap().identity.unwrap()
}

/// Generated audio replayed from its recorded recipe, in a fresh session and folder (as a restore
/// would), is the same file: a sound without a seed (the seed made concrete) and a short piece of
/// music with its stems.
#[test]
fn generated_audio_replayed_from_its_recipe_is_the_same_file() {
    for ask in [
        json!({"kind": "whoosh", "duration": 0.5, "intensity": 0.4, "place": false}),
        json!({"kind": "music", "duration": 3.0, "mood": "calm", "genre": "piano", "bpm": 96, "soundfont": "oscillators", "stems": true, "place": false}),
    ] {
        let (dir_a, dir_b) = (tmp_dir("prov-gen-a"), tmp_dir("prov-gen-b"));
        let mut a = Session::default();
        let mut p = ask.clone();
        p["dir"] = json!(dir_a.to_string_lossy());
        let r = a.execute("audio.generate", p).unwrap();
        let item = ItemId(r["item"].as_u64().unwrap());
        let rec = record_of(&a, item);
        assert_eq!(rec.origin, Some(Origin::Generated));
        let recipe = rec.recipe.clone().unwrap();
        assert_eq!(recipe.command, "audio.generate");
        assert!(recipe.deterministic);
        assert_eq!(recipe.seed, r["seed"].as_u64(), "the seed is concrete");
        assert_eq!(recipe.params["seed"], r["seed"]);
        for placement in ["place", "dir", "time", "seconds", "track"] {
            assert!(recipe.params.get(placement).is_none(), "{placement}: {}", recipe.params);
        }
        let bytes = std::fs::read(r["path"].as_str().unwrap()).unwrap();
        assert_eq!(rec.file.and_then(|f| f.sha256), Some(sha256_hex(&bytes)));
        if ask["kind"] == "music" {
            assert_eq!(recipe.params["soundfont"], "oscillators");
            assert_eq!(recipe.model.as_ref().map(|m| m.id.as_str()), Some("oscillators"));
            let stems = r["stems"].as_array().unwrap();
            assert!(!stems.is_empty());
            for st in stems {
                let srec = record_of(&a, ItemId(st["item"].as_u64().unwrap())).recipe.unwrap();
                assert_eq!(srec.output.as_deref(), st["stem"].as_str());
                assert_eq!(Recipe { output: None, ..srec }, recipe, "a stem is the same recipe");
            }
        }
        // the replay
        let mut b = Session::default();
        let mut q = recipe.params.clone();
        q["place"] = json!(false);
        q["dir"] = json!(dir_b.to_string_lossy());
        let again = b.execute(&recipe.command, q).unwrap();
        let replayed = ItemId(again["item"].as_u64().unwrap());
        assert_eq!(identity(&b, replayed), identity(&a, item), "{ask}");
        assert_eq!(std::fs::read(again["path"].as_str().unwrap()).unwrap(), bytes, "{ask}");
        if let (Some(x), Some(y)) = (r["stems"].as_array(), again["stems"].as_array()) {
            for (x, y) in x.iter().zip(y) {
                assert_eq!(identity(&b, ItemId(y["item"].as_u64().unwrap())), identity(&a, ItemId(x["item"].as_u64().unwrap())));
            }
        }
        let _ = (std::fs::remove_dir_all(&dir_a), std::fs::remove_dir_all(&dir_b));
    }
}

#[test]
fn a_narration_records_its_settings_model_and_hash() {
    let dir = tmp_dir("prov-tts");
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let r = s.execute("tts.create", json!({"text": "Hello from the record.", "voice": "basic-male", "time": 0, "dir": dir.to_string_lossy()})).unwrap();
    let item = ItemId(r["item"].as_u64().unwrap());
    assert!(s.project.narrations.contains_key(&item), "the script is the project's narration");
    let rec = record_of(&s, item);
    assert_eq!(rec.origin, Some(Origin::Generated));
    let bytes = std::fs::read(r["path"].as_str().unwrap()).unwrap();
    assert_eq!(rec.file.and_then(|f| f.sha256), Some(sha256_hex(&bytes)));
    let recipe = rec.recipe.unwrap();
    assert_eq!(recipe.command, "tts.create");
    assert_eq!(recipe.params["voice"], "basic-male");
    assert!(recipe.params.get("text").is_none(), "the script stays in the narration: {}", recipe.params);
    assert_eq!(recipe.model.map(|m| m.id).as_deref(), Some("formant"));
    assert!(recipe.deterministic, "the built-in voices are plain DSP");
    // an edit's new take names the take it replaced
    let clip = r["clip"].as_u64().unwrap();
    let e = s.execute("tts.edit", json!({"clip": clip, "text": "Hello again from the record.", "dir": dir.to_string_lossy()})).unwrap();
    let edited = record_of(&s, ItemId(e["item"].as_u64().unwrap())).recipe.unwrap();
    assert_eq!(edited.command, "tts.edit");
    assert_eq!(edited.inputs.first().and_then(|i| i.item), Some(item.0));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The record is the entry points' bookkeeping: not a Metadata panel field, not a column, not
/// found by Find's "All" search, not set by hand; its own column still reads it.
#[test]
fn the_record_is_hidden_from_the_panels_and_find_and_not_set_by_hand() {
    use filmcraft_project::find::{FindOp, FindQuery, metadata_id};
    let dir = tmp_dir("prov-hidden");
    let mut s = Session::default();
    let item = import(&mut s, &wav(&dir, "hidden.wav"));
    assert!(s.project.item(item).unwrap().metadata.contains_key(pv::METADATA_KEY));
    // the Metadata panel
    let got = s.execute("metadata.get", json!({"item": item.0})).unwrap();
    let fields = got["fields"].as_array().unwrap();
    assert!(!fields.iter().any(|f| f["name"] == pv::METADATA_KEY || f["id"] == metadata_id(pv::METADATA_KEY)), "{got:#}");
    // the Project panel's columns
    let columns = crate::project_panel::all_columns(&s.project);
    assert!(!columns.iter().any(|c| c.contains(pv::METADATA_KEY)), "{columns:?}");
    assert!(s.execute("project.columns.set", json!({"columns": ["Name", metadata_id(pv::METADATA_KEY)]})).is_err());
    // Find: "All" skips it, its own column reads it
    assert!(FindQuery::simple("All", FindOp::Contains, "importedFrom").find(&s.project).is_empty());
    assert_eq!(FindQuery::simple(&metadata_id(pv::METADATA_KEY), FindOp::Contains, "importedFrom").find(&s.project), vec![item]);
    // metadata.set refuses it, alone or with other fields, and changes nothing
    let before = s.project.clone();
    for p in [
        json!({"item": item.0, "field": metadata_id(pv::METADATA_KEY), "value": "{}"}),
        json!({"item": item.0, "fields": {"Scene": "4", metadata_id(pv::METADATA_KEY): ""}}),
    ] {
        assert!(s.execute("metadata.set", p.clone()).is_err(), "{p}");
        assert_eq!(*s.project, *before);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Hostile and oversized stored values: read as errors, replaced by the next record, never a panic.
#[test]
fn hostile_and_oversized_stored_values_never_panic() {
    let dir = tmp_dir("prov-hostile");
    let mut s = Session::default();
    let item = import(&mut s, &wav(&dir, "hostile.wav"));
    let values = [
        "x".repeat(pv::MAX_BYTES + 1),
        format!("{{\"format\":\"{}\",\"version\":1,\"pad\":\"{}\"}}", pv::FORMAT, "p".repeat(pv::MAX_BYTES)),
        format!("{}{}", "[".repeat(1_000), "]".repeat(1_000)),
        format!("{{\"recipe\":{{\"command\":\"c\",\"params\":{}0{}}}}}", "{\"a\":".repeat(120), "}".repeat(120)),
        json!({"format": pv::FORMAT, "version": u64::MAX, "origin": "local"}).to_string(),
        json!({"origin": [1], "file": 3, "recipe": {"seed": -1}, "copies": {"a": 1}, "backup": [null, 1]}).to_string(),
        "\u{0}\u{1}{".to_string(),
        String::new(),
    ];
    for (i, v) in values.iter().enumerate() {
        s.edit("t", |p, _| {
            p.item_mut(item).unwrap().metadata.insert(pv::METADATA_KEY.into(), v.clone());
            Ok(())
        })
        .unwrap();
        let row = shown(&mut s, item);
        assert!(row["error"].is_string() || row["provenance"].is_object(), "value {i}: {row}");
        // the next record replaces what does not read (a newer version's is kept)
        record(&mut s, item, Provenance::new(Origin::Generated));
        let stored = s.project.item(item).unwrap().metadata[pv::METADATA_KEY].clone();
        assert!(stored.len() <= pv::MAX_BYTES, "value {i}");
        if i != 4 {
            assert_eq!(record_of(&s, item).origin, Some(Origin::Generated), "value {i}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
