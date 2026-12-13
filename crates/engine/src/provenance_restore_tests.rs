//! Tests of [`super`]: each step of `provenance.restore` with temporary folders and fakes (no
//! network, no Chrome): a moved file found by identity, the picker's cache by media item id,
//! FrameAtlas's local path, a deterministic replay (the real one) and one that differs, a lossy
//! replay and a re-pick only when allowed, a dry run that changes nothing, one undo step, a clean
//! cancel, hostile parameters and records, and the search's bounds.

use std::path::Path;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use filmcraft_project::provenance::{self as pv, Origin, Provenance};
use serde_json::{Value, json};

use super::*;
use crate::media_test_util::tmp_dir;
use crate::provenance_scan::AssetMatch;

/// A short mono WAV at `dir/rel` (folders made); `level` makes different content of one length.
fn wav_at(dir: &Path, rel: &str, level: f32) -> String {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, filmcraft_media::wav::write_wav16(&[level; 4800], 1, 48_000)).unwrap();
    p.to_string_lossy().into_owned()
}

fn wav(dir: &Path, rel: &str) -> String {
    wav_at(dir, rel, 0.25)
}

/// A 16×16 PNG at `dir/rel`, all one grey.
fn png(dir: &Path, rel: &str, grey: u8) -> String {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    image::save_buffer(&p, &[grey; 16 * 16 * 3], 16, 16, image::ColorType::Rgb8).unwrap();
    p.to_string_lossy().into_owned()
}

/// A session that searches nothing outside what each test names, with its own picker cache.
fn session(dir: &Path) -> Session {
    let mut s = Session::default();
    s.provenance.cache_root = Some(dir.join("cache"));
    s.provenance.media_roots = Some(Vec::new());
    s
}

fn import(s: &mut Session, path: &str) -> ItemId {
    let r = s.execute("file.import", json!({"paths": [path]})).unwrap();
    ItemId(r["items"][0].as_u64().unwrap())
}

fn path_of(s: &Session, item: ItemId) -> String {
    scan::file_path(s.project.item(item).unwrap().as_media().unwrap()).unwrap().to_string()
}

fn record(s: &Session, item: ItemId) -> Provenance {
    pv::of_item(s.project.item(item).unwrap()).unwrap().map(|p| p.record).unwrap_or_default()
}

/// Run a restore and wait for it: its report.
fn restore_now(s: &mut Session, mut p: Value) -> Value {
    p["wait"] = json!(true);
    let r = s.execute(RESTORE, p).unwrap();
    r["restore"].clone()
}

fn row(report: &Value, item: ItemId) -> Value {
    report["items"].as_array().unwrap().iter().find(|r| r["item"] == item.0).cloned().unwrap_or_else(|| panic!("no row for {}: {report:#}", item.0))
}

fn tried(row: &Value, step: &str) -> Vec<String> {
    row["tried"].as_array().unwrap().iter().filter(|t| t["step"] == step).map(|t| t["result"].as_str().unwrap_or_default().to_string()).collect()
}

/// A moved and renamed file is found by its identity and relinked in one undo step; the record
/// says how; an undo takes both back.
#[test]
fn a_moved_file_is_found_by_identity_and_relinked_in_one_step() {
    let dir = tmp_dir("prov-restore-search");
    let mut s = session(&dir);
    let old = wav(&dir, "a/clip.wav");
    let item = import(&mut s, &old);
    std::fs::create_dir_all(dir.join("b/deeper")).unwrap();
    let moved = dir.join("b/deeper/renamed.wav");
    std::fs::rename(&old, &moved).unwrap();
    // a decoy of the same name and size elsewhere is not it
    wav_at(&dir, "b/clip.wav", 0.5);
    let steps = s.history.undo.len();
    let report = restore_now(&mut s, json!({"items": [item.0], "roots": [dir.join("b")], "dir": dir.join("out")}));
    let r = row(&report, item);
    assert_eq!((r["status"].as_str(), r["method"].as_str(), r["exact"].as_bool()), (Some("restored"), Some("search"), Some(true)), "{report:#}");
    assert_eq!(path_of(&s, item), moved.to_string_lossy());
    assert_eq!(s.history.undo.len(), steps + 1, "one undo step");
    let restored = record(&s, item).restored.unwrap();
    assert_eq!((restored.method.as_str(), restored.exact), ("search", true));
    assert!(s.offline.missing.is_empty());
    assert_eq!(report["summary"]["restored"], 1);
    // jobs.list carries the report too
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    assert!(jobs.as_array().unwrap().iter().any(|j| j["restore"]["summary"]["restored"] == 1), "{jobs:#}");
    // undone: the old path and no `restored`
    s.undo();
    assert_eq!(path_of(&s, item), old);
    assert!(record(&s, item).restored.is_none());
    s.redo();
    assert_eq!(record(&s, item).restored.map(|r| r.method).as_deref(), Some("search"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A dry run finds what it can on disk, says what each step would do, and changes nothing: no
/// relink, no record, no step, no file written.
#[test]
fn a_dry_run_changes_nothing() {
    let dir = tmp_dir("prov-restore-dry");
    let mut s = session(&dir);
    let old = wav(&dir, "a/clip.wav");
    let item = import(&mut s, &old);
    std::fs::create_dir_all(dir.join("b")).unwrap();
    std::fs::rename(&old, dir.join("b/clip.wav")).unwrap();
    let r = s.execute("audio.generate", json!({"kind": "whoosh", "duration": 0.5, "place": false, "dir": dir.join("gen").to_string_lossy()})).unwrap();
    let made = ItemId(r["item"].as_u64().unwrap());
    std::fs::remove_file(r["path"].as_str().unwrap()).unwrap();
    let (before, steps, revision) = (s.project.clone(), s.history.undo.len(), s.revision);
    let report = restore_now(&mut s, json!({"all": true, "dryRun": true, "roots": [dir.join("b")], "dir": dir.join("out")}));
    assert_eq!(report["dryRun"], true);
    let r = row(&report, item);
    assert_eq!((r["status"].as_str(), r["method"].as_str()), (Some("wouldRestore"), Some("search")));
    let r = row(&report, made);
    assert_eq!((r["status"].as_str(), r["method"].as_str()), (Some("wouldRestore"), Some("replay")));
    assert!(Arc::ptr_eq(&before, &s.project), "the project is untouched");
    assert_eq!((s.history.undo.len(), s.revision), (steps, revision));
    assert!(!dir.join("out").exists(), "nothing written");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The picker's cache gives the original back by media item id; a cached file that is another
/// download is not used unless `allowLossy`.
#[test]
fn the_picker_cache_gives_it_back_by_media_item_id() {
    let dir = tmp_dir("prov-restore-cache");
    let mut s = session(&dir);
    let same = import(&mut s, &wav(&dir, "x/same.wav"));
    let other = import(&mut s, &wav(&dir, "x/other.wav"));
    for (id, gid) in [(same, "made-up-item-1"), (other, "made-up-item-2")] {
        let mut rec = Provenance::new(Origin::GooglePhotos);
        rec.google_photos = Some(pv::GooglePhotos { media_item_id: Some(gid.into()), ..Default::default() });
        crate::provenance::record(&mut s, id, rec);
    }
    std::fs::copy(dir.join("x/same.wav"), dir.join("keep.bin")).unwrap();
    std::fs::remove_dir_all(dir.join("x")).unwrap();
    // the cache: the same bytes for one, another download (same length) for the other, and junk
    std::fs::create_dir_all(dir.join("cache/made-up-item-1")).unwrap();
    std::fs::write(dir.join("cache/made-up-item-1/.hidden"), b"x").unwrap();
    std::fs::write(dir.join("cache/made-up-item-1/a.wav.json"), b"{}").unwrap();
    std::fs::create_dir_all(dir.join("cache/made-up-item-1/a dir")).unwrap();
    std::fs::rename(dir.join("keep.bin"), dir.join("cache/made-up-item-1/same.wav")).unwrap();
    wav_at(&dir, "cache/made-up-item-2/other.wav", 0.5);
    std::fs::write(dir.join("cache/made-up-item-2/other.wav.part"), b"half").unwrap();
    let report = restore_now(&mut s, json!({"all": true, "dir": dir.join("out")}));
    let r = row(&report, same);
    assert_eq!((r["status"].as_str(), r["method"].as_str(), r["exact"].as_bool()), (Some("restored"), Some("googlePhotosCache"), Some(true)), "{report:#}");
    let r = row(&report, other);
    assert_eq!(r["status"], "missing", "{report:#}");
    assert!(r["differs"].as_array().is_some_and(|d| d.len() == 1));
    assert!(r["still"].as_str().is_some_and(|s| s.contains("not the same file")));
    assert!(scan::is_missing(&s, s.project.item(other).unwrap().as_media().unwrap()));
    // allowed, the other download stands in, marked not exact
    let report = restore_now(&mut s, json!({"items": [other.0], "allowLossy": true, "dir": dir.join("out")}));
    let r = row(&report, other);
    assert_eq!((r["status"].as_str(), r["exact"].as_bool()), (Some("restored"), Some(false)), "{report:#}");
    let restored = record(&s, other).restored.unwrap();
    assert_eq!((restored.method.as_str(), restored.exact), ("googlePhotosCache", false));
    let _ = std::fs::remove_dir_all(&dir);
}

struct FakeAtlas(Vec<AssetMatch>);

impl AssetCatalog for FakeAtlas {
    fn lookup(&self, q: &AssetQuery) -> std::result::Result<Vec<AssetMatch>, String> {
        Ok(self.0.iter().filter(|m| q.asset_id.as_deref().is_none_or(|a| a == m.asset_id)).cloned().collect())
    }
}

#[test]
fn frame_atlas_knows_where_the_file_is_now() {
    let dir = tmp_dir("prov-restore-atlas");
    let mut s = session(&dir);
    let item = import(&mut s, &wav(&dir, "x/clip.wav"));
    crate::provenance::record(
        &mut s,
        item,
        Provenance { frame_atlas: Some(pv::FrameAtlas { asset_id: Some("asset-9".into()), ..Default::default() }), ..Default::default() },
    );
    std::fs::create_dir_all(dir.join("library")).unwrap();
    std::fs::rename(dir.join("x/clip.wav"), dir.join("library/kept.wav")).unwrap();
    let kept = dir.join("library/kept.wav").to_string_lossy().into_owned();
    s.provenance.catalog = Some(Arc::new(FakeAtlas(vec![
        AssetMatch { asset_id: "asset-other".into(), local_path: Some(kept.clone()), ..Default::default() },
        AssetMatch { asset_id: "asset-9".into(), local_path: Some("relative/path.wav".into()), ..Default::default() },
        AssetMatch { asset_id: "asset-9".into(), local_path: Some(kept.clone()), ..Default::default() },
    ])));
    let report = restore_now(&mut s, json!({"items": [item.0], "dir": dir.join("out")}));
    let r = row(&report, item);
    assert_eq!((r["status"].as_str(), r["method"].as_str(), r["exact"].as_bool()), (Some("restored"), Some("frameAtlas"), Some(true)), "{report:#}");
    assert_eq!(path_of(&s, item), kept);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Generated audio is made again from its recipe by the real replayer (a fresh session): the
/// same file, relinked.
#[test]
fn generated_audio_is_replayed_bit_exact_and_relinked() {
    let dir = tmp_dir("prov-restore-replay");
    let mut s = session(&dir);
    let r = s.execute("audio.generate", json!({"kind": "whoosh", "duration": 0.5, "place": false, "dir": dir.join("gen").to_string_lossy()})).unwrap();
    let item = ItemId(r["item"].as_u64().unwrap());
    let bytes = std::fs::read(r["path"].as_str().unwrap()).unwrap();
    std::fs::remove_dir_all(dir.join("gen")).unwrap();
    let report = restore_now(&mut s, json!({"items": [item.0], "dir": dir.join("out")}));
    let r = row(&report, item);
    assert_eq!((r["status"].as_str(), r["method"].as_str(), r["exact"].as_bool()), (Some("restored"), Some("replay"), Some(true)), "{report:#}");
    let now = path_of(&s, item);
    assert!(now.starts_with(&*dir.join("out").to_string_lossy()), "{now}");
    assert_eq!(std::fs::read(&now).unwrap(), bytes);
    assert_eq!(record(&s, item).restored.map(|r| (r.method, r.exact)), Some(("replay".to_string(), true)));
    assert_eq!(record(&s, item).recipe.map(|r| r.command).as_deref(), Some("audio.generate"), "the recipe stays");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A replayer that writes `bytes` and counts its calls.
struct FakeReplayer {
    bytes: Vec<u8>,
    calls: Mutex<Vec<String>>,
}

impl Replayer for FakeReplayer {
    fn replay(&self, recipe: &Recipe, _extra: &Value, dir: &Path, _cancelled: &dyn Fn() -> bool) -> std::result::Result<PathBuf, String> {
        self.calls.lock().unwrap().push(recipe.command.clone());
        let p = dir.join("again.wav");
        std::fs::write(&p, &self.bytes).map_err(|e| e.to_string())?;
        Ok(p)
    }
}

fn different_wav() -> Vec<u8> {
    filmcraft_media::wav::write_wav16(&[0.5f32; 4800], 1, 48_000)
}

/// A deterministic replay whose identity differs is reported as "regenerated, differs" and not
/// relinked; a lossy recipe runs only with `allowLossy`, and its copy is marked not exact.
#[test]
fn a_replay_that_differs_is_reported_and_lossy_ones_wait_for_leave() {
    let dir = tmp_dir("prov-restore-differs");
    let mut s = session(&dir);
    let exact = import(&mut s, &wav(&dir, "gen/Whoosh 1.wav"));
    let lossy = import(&mut s, &wav(&dir, "gen/Music 1.wav"));
    crate::provenance::record(
        &mut s,
        exact,
        crate::provenance::generated(Some(crate::provenance::recipe("audio.generate", json!({"kind": "whoosh", "seed": 1}), Some(1), true)), None),
    );
    crate::provenance::record(
        &mut s,
        lossy,
        crate::provenance::generated(Some(crate::provenance::recipe("music.generateNeural", json!({"prompt": "made-up", "seed": 2}), Some(2), false)), None),
    );
    std::fs::remove_dir_all(dir.join("gen")).unwrap();
    let fake = Arc::new(FakeReplayer { bytes: different_wav(), calls: Mutex::new(Vec::new()) });
    s.provenance.replayer = Some(fake.clone());
    let (before, steps) = (s.project.clone(), s.history.undo.len());
    let report = restore_now(&mut s, json!({"all": true, "dir": dir.join("out")}));
    let r = row(&report, exact);
    assert_eq!(r["status"], "missing", "{report:#}");
    assert!(tried(&r, "replay").iter().any(|t| t.starts_with("regenerated, differs")), "{r:#}");
    let differs = r["differs"].as_array().unwrap();
    assert!(differs[0]["path"].as_str().is_some_and(|p| Path::new(p).exists()), "the regenerated file is kept and named");
    let r = row(&report, lossy);
    assert_eq!(r["status"], "missing");
    assert!(tried(&r, "lossyReplay")[0].contains("allowLossy"));
    assert!(r["still"].as_str().is_some_and(|s| s.contains("allowLossy")));
    assert_eq!(*fake.calls.lock().unwrap(), vec!["audio.generate".to_string()], "the lossy recipe did not run");
    assert!(Arc::ptr_eq(&before, &s.project) && s.history.undo.len() == steps, "nothing relinked");
    // with leave, the close copy stands in
    let report = restore_now(&mut s, json!({"all": true, "allowLossy": true, "dir": dir.join("out")}));
    let r = row(&report, lossy);
    assert_eq!((r["status"].as_str(), r["method"].as_str(), r["exact"].as_bool()), (Some("restored"), Some("lossyReplay"), Some(false)), "{report:#}");
    assert_eq!(row(&report, exact)["status"], "missing", "a deterministic replay that differs is still never relinked");
    assert_eq!(record(&s, lossy).restored.map(|r| (r.method, r.exact)), Some(("lossyReplay".to_string(), false)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A picker agent stand-in: answers with copies of `files`, records what it was asked, and can
/// be held until the test lets it go.
struct FakePicker {
    files: Vec<(String, PathBuf)>,
    asked: Mutex<Vec<Vec<RepickWanted>>>,
    hold: Option<(Mutex<mpsc::Sender<()>>, Mutex<mpsc::Receiver<()>>)>,
}

impl Repicker for FakePicker {
    fn ready(&self) -> std::result::Result<(), String> {
        Ok(())
    }

    fn repick(&self, wanted: &[RepickWanted], progress: &mut dyn FnMut(&str), _cancelled: &dyn Fn() -> bool) -> std::result::Result<Vec<Repicked>, String> {
        progress("made-up picker at work");
        self.asked.lock().unwrap().push(wanted.to_vec());
        if let Some((started, release)) = &self.hold {
            started.lock().unwrap().send(()).unwrap();
            release.lock().unwrap().recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        }
        Ok(self.files.iter().map(|(id, p)| Repicked { path: p.clone(), media_item_id: Some(id.clone()), captured: None }).collect())
    }
}

/// Two photos from Google Photos, gone; what the picker brings back: (session, items, picked files).
fn picked_photos(dir: &Path) -> (Session, [ItemId; 2], Vec<(String, PathBuf)>) {
    let mut s = session(dir);
    let a = import(&mut s, &png(dir, "x/a.png", 100));
    let b = import(&mut s, &png(dir, "x/b.png", 150));
    for (id, gid) in [(a, "made-up-item-a"), (b, "made-up-item-b")] {
        let mut rec = Provenance::new(Origin::GooglePhotos);
        rec.google_photos = Some(pv::GooglePhotos { media_item_id: Some(gid.into()), created: Some("2024-05-17T09:30:00Z".into()), ..Default::default() });
        crate::provenance::record(&mut s, id, rec);
    }
    std::fs::remove_dir_all(dir.join("x")).unwrap();
    // the picker's downloads: a's bytes again, b re-encoded
    let files = vec![
        ("made-up-item-a".to_string(), PathBuf::from(png(dir, "picked/a.png", 100))),
        ("made-up-item-b".to_string(), PathBuf::from(png(dir, "picked/b.png", 151))),
    ];
    (s, [a, b], files)
}

#[test]
fn the_picker_runs_only_with_allow_chrome_and_once_for_all() {
    let dir = tmp_dir("prov-restore-picker");
    let (mut s, [a, b], files) = picked_photos(&dir);
    let picker = Arc::new(FakePicker { files, asked: Mutex::new(Vec::new()), hold: None });
    s.provenance.repicker = Some(picker.clone());
    let report = restore_now(&mut s, json!({"all": true, "dir": dir.join("out")}));
    for id in [a, b] {
        let r = row(&report, id);
        assert_eq!(r["status"], "missing");
        assert!(tried(&r, "picker")[0].contains("allowChrome"), "{r:#}");
    }
    assert!(picker.asked.lock().unwrap().is_empty(), "no Chrome without leave");
    let report = restore_now(&mut s, json!({"all": true, "allowChrome": true, "dir": dir.join("out")}));
    assert_eq!(picker.asked.lock().unwrap().len(), 1, "one picking session for both");
    let asked = picker.asked.lock().unwrap()[0].clone();
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(|w| w.kind == "photo" && w.captured == "2024-05-17T09:30:00Z"));
    let r = row(&report, a);
    assert_eq!((r["status"].as_str(), r["method"].as_str(), r["exact"].as_bool()), (Some("restored"), Some("picker"), Some(true)), "{report:#}");
    let r = row(&report, b);
    assert_eq!((r["status"].as_str(), r["exact"].as_bool()), (Some("restored"), Some(false)), "a re-encode is relinked, marked not exact");
    assert_eq!(record(&s, b).restored.map(|r| (r.method, r.exact)), Some(("picker".to_string(), false)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Cancelling a restore while the picker is at work stops it cleanly: nothing relinked, no
/// record, no undo step, and the job says so.
#[test]
fn a_cancelled_restore_changes_nothing() {
    let dir = tmp_dir("prov-restore-cancel");
    let (mut s, [a, b], files) = picked_photos(&dir);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let picker = Arc::new(FakePicker { files, asked: Mutex::new(Vec::new()), hold: Some((Mutex::new(started_tx), Mutex::new(release_rx))) });
    s.provenance.repicker = Some(picker);
    let (before, steps) = (s.project.clone(), s.history.undo.len());
    let r = s.execute(RESTORE, json!({"all": true, "allowChrome": true, "dir": dir.join("out")})).unwrap();
    let job = r["job"].as_u64().unwrap();
    started_rx.recv_timeout(std::time::Duration::from_secs(30)).expect("the picker started");
    s.execute("jobs.cancel", json!({"job": job})).unwrap();
    release_tx.send(()).unwrap();
    let mut entry = Value::Null;
    for _ in 0..600 {
        let jobs = s.execute("jobs.list", json!({})).unwrap();
        entry = jobs.as_array().unwrap().iter().find(|j| j["id"] == job).cloned().unwrap();
        if entry["finished"] == true && !entry["restore"].is_null() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(entry["finished"], true, "{entry:#}");
    assert!(entry["result"]["error"].as_str().is_some_and(|e| e.contains("cancelled")), "{entry:#}");
    assert_eq!(entry["restore"]["cancelled"], true);
    for id in [a, b] {
        assert_eq!(row(&entry["restore"], id)["status"], "notApplied");
        assert!(record(&s, id).restored.is_none());
    }
    assert!(Arc::ptr_eq(&before, &s.project), "the project is untouched");
    assert_eq!(s.history.undo.len(), steps);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hostile_parameters_and_records_are_refused_or_reported() {
    let dir = tmp_dir("prov-restore-hostile");
    let mut s = session(&dir);
    let here = import(&mut s, &wav(&dir, "here.wav"));
    for bad in [
        json!({}),
        json!({"items": [here.0], "all": true}),
        json!({"items": 3}),
        json!({"items": ["a"]}),
        json!({"items": [999_999]}),
        json!({"all": "yes"}),
        json!({"all": true, "dryRun": 1}),
        json!({"all": true, "allowLossy": "true"}),
        json!({"all": true, "roots": "/"}),
        json!({"all": true, "roots": ["relative/folder"]}),
        json!({"all": true, "roots": ["/a\u{0}b"]}),
        json!({"all": true, "roots": [7]}),
        json!({"all": true, "searchSeconds": 0}),
        json!({"all": true, "searchSeconds": 1e9}),
        json!({"all": true, "maxFiles": -1}),
        json!({"all": true, "maxDepth": 33}),
        json!({"all": true, "dir": ""}),
        json!({"all": true, "dir": 5}),
    ] {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(RESTORE, bad.clone()))).expect("no panic");
        assert!(r.is_err(), "{bad}");
    }
    let many: Vec<u64> = (0..=MAX_ITEMS as u64).collect();
    assert!(s.execute(RESTORE, json!({"items": many})).is_err());
    let roots: Vec<String> = (0..=MAX_ROOTS).map(|i| format!("/r{i}")).collect();
    assert!(s.execute(RESTORE, json!({"all": true, "roots": roots})).is_err());
    // hostile records: ids that would leave the cache, huge and broken values
    let gone = import(&mut s, &wav_at(&dir, "x/gone.wav", 0.3));
    let broken = import(&mut s, &wav_at(&dir, "x/broken.wav", 0.35));
    let evil = json!({"format": pv::FORMAT, "version": 1, "origin": "googlePhotos",
        "googlePhotos": {"mediaItemId": "../../outside", "created": "not a time"},
        "frameAtlas": {"assetId": "a".repeat(5000)},
        "file": {"bytes": u64::MAX, "fingerprint": "zz", "captured": "9999-99-99"},
        "recipe": {"command": "x".repeat(3000), "params": [1, 2], "deterministic": true}})
    .to_string();
    s.edit("t", |p, _| {
        p.item_mut(gone).unwrap().metadata.insert(pv::METADATA_KEY.into(), evil.clone());
        p.item_mut(broken).unwrap().metadata.insert(pv::METADATA_KEY.into(), "{not json".into());
        Ok(())
    })
    .unwrap();
    std::fs::create_dir_all(dir.join("outside")).unwrap();
    std::fs::write(dir.join("outside/gone.wav"), b"not it").unwrap();
    std::fs::remove_dir_all(dir.join("x")).unwrap();
    let seq = ItemId(s.execute("file.newSequence", json!({})).unwrap()["sequence"].as_u64().unwrap());
    let report = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        restore_now(&mut s, json!({"items": [here.0, gone.0, broken.0, seq.0], "dir": dir.join("out")}))
    }))
    .expect("no panic");
    assert_eq!(row(&report, here)["status"], "notMissing");
    assert_eq!(row(&report, seq)["status"], "skipped");
    for id in [gone, broken] {
        assert_eq!(row(&report, id)["status"], "missing", "{report:#}");
    }
    assert!(tried(&row(&report, gone), "googlePhotosCache").is_empty(), "an id that would leave the cache is never looked up");
    assert!(tried(&row(&report, gone), "replay")[0].starts_with("failed"), "a recipe without parameters does not run");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The search stops at its depth and file count, and says so.
#[test]
fn the_search_is_bounded() {
    let dir = tmp_dir("prov-restore-bounds");
    let mut s = session(&dir);
    let old = wav(&dir, "a/clip.wav");
    let item = import(&mut s, &old);
    let deep = dir.join("deep/1/2/3/4");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::rename(&old, deep.join("clip moved.wav")).unwrap();
    let report = restore_now(&mut s, json!({"items": [item.0], "roots": [dir.join("deep")], "maxDepth": 2, "dir": dir.join("out")}));
    assert_eq!(row(&report, item)["status"], "missing", "too deep: {report:#}");
    for i in 0..20 {
        std::fs::write(dir.join(format!("deep/f{i:02}.bin")), b"x").unwrap();
    }
    let report = restore_now(&mut s, json!({"items": [item.0], "roots": [dir.join("deep")], "maxFiles": 5, "dir": dir.join("out")}));
    assert_eq!(report["search"]["stopped"], "file limit", "{report:#}");
    assert!(tried(&row(&report, item), "search")[0].contains("file limit"));
    let report = restore_now(&mut s, json!({"items": [item.0], "roots": [dir.join("deep")], "dir": dir.join("out")}));
    assert_eq!(row(&report, item)["status"], "restored", "within the bounds: {report:#}");
    let _ = std::fs::remove_dir_all(&dir);
}
