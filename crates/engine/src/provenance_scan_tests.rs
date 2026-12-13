//! Tests of [`super`]: `provenance.scan` infers records from cache paths, sidecars, narrations,
//! Log Notes, generated folders and a fake FrameAtlas, writes only when asked and then as one
//! undo step, and takes hostile paths, sidecars, notes and catalogue answers without a panic;
//! `provenance.atRisk` and the `delivery.preflight` check name what a cleanup would lose.

use std::path::Path;
use std::sync::Mutex;

use filmcraft_project::provenance::{self as pv, Origin, Provenance};
use serde_json::{Value, json};

use super::*;
use crate::media_test_util::tmp_dir;

/// A short mono WAV at `dir/rel` (folders made).
fn wav(dir: &Path, rel: &str) -> String {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, filmcraft_media::wav::write_wav16(&[0.25f32; 4800], 1, 48_000)).unwrap();
    p.to_string_lossy().into_owned()
}

fn import(s: &mut Session, path: &str) -> ItemId {
    let r = s.execute("file.import", json!({"paths": [path]})).unwrap();
    ItemId(r["items"][0].as_u64().unwrap())
}

/// Take the record off `items`, as a project from before records were kept (one step).
fn forget(s: &mut Session, items: &[ItemId]) {
    s.edit("forget", |p, _| {
        for id in items {
            p.item_mut(*id).unwrap().metadata.remove(pv::METADATA_KEY);
        }
        Ok(())
    })
    .unwrap();
}

fn record(s: &Session, item: ItemId) -> Provenance {
    pv::of_item(s.project.item(item).unwrap()).unwrap().map(|p| p.record).unwrap_or_default()
}

fn row(r: &Value, item: ItemId) -> Value {
    r["items"].as_array().unwrap().iter().find(|x| x["item"] == item.0).cloned().unwrap()
}

fn finding(row: &Value, source: &str) -> Option<Value> {
    row["findings"].as_array().and_then(|a| a.iter().find(|f| f["source"] == source).cloned())
}

#[test]
fn cache_paths_name_their_media_item_and_hostile_ones_do_not() {
    assert_eq!(cache_path_id("/data/google-photos/cache/made-up_ID-1/clip.mp4").as_deref(), Some("made-up_ID-1"));
    assert_eq!(cache_path_id(r"C:\data\google-photos\cache\made-up-2\clip.mp4").as_deref(), Some("made-up-2"));
    let long = format!("/d/google-photos/cache/{}/f.mp4", "a".repeat(MAX_ID_CHARS + 1));
    for bad in [
        "/d/google-photos/cache/../f.mp4",
        "/d/google-photos/cache/./f.mp4",
        "/d/google-photos/cache/___/f.mp4",
        "/d/google-photos/cache/id with space/f.mp4",
        "/d/google-photos/cache/idé/f.mp4",
        "/d/google-photos/cache/id/",
        "/d/google-photos/cache/f.mp4",
        "/d/google-photos/other/id/f.mp4",
        "/d/photos/cache/id/f.mp4",
        "google-photos/cache",
        "",
        "\0",
        long.as_str(),
    ] {
        assert_eq!(cache_path_id(bad), None, "{bad}");
    }
    assert_eq!(clean_id("  ok-1_ "), Some("ok-1_".into()));
    assert_eq!(clean_id("a/b"), None);
}

#[test]
fn generated_folders_and_names_are_recognised() {
    assert_eq!(generated_by_name("/p/Generated Audio/Whoosh 1.wav"), Some(Origin::Generated));
    assert_eq!(generated_by_name("/p/Narrations/Narration 2.wav"), Some(Origin::Generated));
    assert_eq!(generated_by_name("/p/Generated/Generated Image 3.png"), Some(Origin::Generated));
    assert_eq!(generated_by_name("/p/x/Generated Video 12.mp4"), Some(Origin::Generated));
    assert_eq!(generated_by_name(r"C:\p\Voice-over Recordings\Voice-over 1.wav"), Some(Origin::Recorded));
    for plain in ["/p/clip.mp4", "/p/Generated Video.mp4", "/p/Generated Video x.mp4", "/p/Generated Videos 2.mp4", "", "/"] {
        assert_eq!(generated_by_name(plain), None, "{plain}");
    }
}

#[test]
fn neural_music_log_notes_read_and_hostile_ones_do_not() {
    let model = filmcraft_acestep::catalog::DEFAULT_MODEL;
    let note = format!("{model} · seed 9 · 20.0 s · shift 3 · 96 BPM · A minor · 4/4");
    let r = neural_music_recipe(&note, Some("calm piano")).unwrap();
    assert_eq!(r.command, "music.generateNeural");
    assert_eq!(r.seed, Some(9));
    assert!(!r.deterministic, "a neural replay is not bit-exact");
    assert_eq!(r.params["seed"], 9);
    assert_eq!(r.params["seconds"], 20.0);
    assert_eq!(r.params["bpm"], 96);
    assert_eq!(r.params["key"], "A minor");
    assert_eq!(r.params["timeSignature"], 4);
    assert_eq!(r.params["prompt"], "calm piano");
    assert!(r.model.as_ref().is_some_and(|m| m.id == model && m.weights.as_deref().is_some_and(|w| w.starts_with("catalog:"))));
    // the note alone: no prompt, still the seed
    let bare = neural_music_recipe(&format!("{model} · seed 0 · 5 s · shift 1"), None).unwrap();
    assert!(bare.params.get("prompt").is_none());
    assert_eq!(bare.seed, Some(0));
    let huge_seed = format!("{model} · seed 99999999999999999999999 · 20.0 s");
    let long = format!("{model} · seed 1 · {}", "x".repeat(MAX_NOTE_CHARS));
    for bad in [
        "made-up-model · seed 9 · 20.0 s".to_string(),
        format!("{model} · 20.0 s · shift 3"),
        format!("{model} · seed -1"),
        format!("{model} · seed 1.5"),
        huge_seed,
        format!("{model} · seed 1 · NaN s"),
        format!("{model} · seed 1 · inf s"),
        format!("{model} · seed 1 · -3 s"),
        format!("{model} · seed 1 · shift 9"),
        format!("{model} · seed 1 · 9000 BPM"),
        format!("{model} · seed 1 · 5/4"),
        format!("{model} · seed 1 · A minor · B major"),
        long,
        String::new(),
        "my own note about seed 4".to_string(),
    ] {
        assert!(neural_music_recipe(&bad, Some("x")).is_none(), "{bad}");
    }
}

/// A scan without `write` reports and changes nothing; with it, every finding is written in one
/// undo step, and an undo takes them all back.
#[test]
fn a_scan_reports_first_and_writes_in_one_step() {
    let dir = tmp_dir("prov-scan");
    let mut s = Session::default();
    // a pick in the cache, a pick elsewhere with its sidecar, generated audio, a voice-over take
    let cached = import(&mut s, &wav(&dir, "data/google-photos/cache/made-up-item-1/clip.wav"));
    let side = wav(&dir, "copies/clip2.wav");
    std::fs::write(format!("{side}.json"), json!({"googlePhotosId": "made-up-item-2", "created": "2024-05-17T09:30:00Z", "mimeType": "video/mp4"}).to_string())
        .unwrap();
    let picked = import(&mut s, &side);
    let made = import(&mut s, &wav(&dir, "Generated Audio/Whoosh 1.wav"));
    let take = import(&mut s, &wav(&dir, "Voice-over Recordings/Voice-over 1.wav"));
    let plain = import(&mut s, &wav(&dir, "plain.wav"));
    let all = [cached, picked, made, take, plain];
    forget(&mut s, &all);
    let (before, steps, revision) = (s.project.clone(), s.history.undo.len(), s.revision);
    let r = s.execute(SCAN, json!({})).unwrap();
    assert_eq!(r["write"], false);
    assert!(Arc::ptr_eq(&before, &s.project), "a report changes nothing");
    assert_eq!((s.history.undo.len(), s.revision), (steps, revision));
    assert!(r["frameAtlas"].as_str().is_some_and(|f| f.starts_with("not connected")), "{r}");
    let f = finding(&row(&r, cached), "googlePhotosCache").unwrap();
    assert_eq!((f["confidence"].as_str(), f["detail"]["mediaItemId"].as_str()), (Some("certain"), Some("made-up-item-1")));
    let f = finding(&row(&r, picked), "pickerSidecar").unwrap();
    assert_eq!(f["detail"]["mediaItemId"], "made-up-item-2");
    assert_eq!(finding(&row(&r, made), "generatedFolder").unwrap()["confidence"], "likely");
    assert_eq!(finding(&row(&r, take), "generatedFolder").unwrap()["detail"]["origin"], "recorded");
    assert!(finding(&row(&r, plain), "file").is_some(), "the identity recorded at import");
    assert!(finding(&row(&r, plain), "generatedFolder").is_none());
    assert_eq!(r["summary"]["changes"], 5);
    // written: one step for all of them
    let r = s.execute(SCAN, json!({"write": true})).unwrap();
    assert_eq!(r["summary"]["written"], 5);
    assert_eq!(s.history.undo.len(), steps + 1);
    let g = record(&s, cached);
    assert_eq!(g.origin, Some(Origin::GooglePhotos));
    assert_eq!(g.google_photos.and_then(|g| g.media_item_id).as_deref(), Some("made-up-item-1"));
    let g = record(&s, picked);
    assert_eq!(g.file.as_ref().and_then(|f| f.captured.as_deref()), Some("2024-05-17T09:30:00Z"));
    assert_eq!(g.google_photos.and_then(|g| g.download).as_deref(), Some("pickerReencode"));
    assert_eq!(record(&s, made).origin, Some(Origin::Generated));
    assert!(record(&s, made).recipe.is_none(), "a folder says made, not how");
    assert_eq!(record(&s, take).origin, Some(Origin::Recorded));
    let identity = s.project.item(plain).unwrap().as_media().unwrap().identity;
    assert_eq!(record(&s, plain).file.and_then(|f| f.identity()), identity);
    // a second scan has nothing left to write: no step
    let r = s.execute(SCAN, json!({"write": true})).unwrap();
    assert_eq!((r["summary"]["changes"].as_u64(), r["summary"]["written"].as_u64()), (Some(0), Some(0)));
    assert_eq!(s.history.undo.len(), steps + 1);
    // one undo takes every record back
    s.undo();
    for id in all {
        assert!(record(&s, id).is_empty(), "item {}", id.0);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Narrations and neural music Log Notes give recipes; a record that already has one keeps it.
#[test]
fn narrations_and_log_notes_give_recipes() {
    let dir = tmp_dir("prov-scan-recipes");
    let mut s = Session::default();
    let spoken = import(&mut s, &wav(&dir, "voice.wav"));
    let music = import(&mut s, &wav(&dir, "song.wav"));
    let kept = import(&mut s, &wav(&dir, "kept.wav"));
    let model = filmcraft_acestep::catalog::DEFAULT_MODEL;
    let narration: filmcraft_project::Narration =
        serde_json::from_value(json!({"text": "Hello there.", "language": "en-US", "voice": "made-up-voice", "pace": 1.0, "speechDuration": 0})).unwrap();
    s.edit("t", |p, _| {
        p.narrations.insert(spoken, narration.clone());
        p.narrations.insert(kept, narration.clone());
        let it = p.item_mut(music).unwrap();
        it.metadata.insert("Log Note".into(), format!("{model} · seed 7 · 12.0 s · shift 3"));
        it.metadata.insert("Description".into(), "warm folk".into());
        Ok(())
    })
    .unwrap();
    forget(&mut s, &[spoken, music]);
    crate::provenance::record(&mut s, kept, crate::provenance::generated(Some(crate::provenance::recipe("tts.edit", json!({"voice": "x"}), None, true)), None));
    let r = s.execute(SCAN, json!({"items": [spoken.0, music.0, kept.0]})).unwrap();
    let f = finding(&row(&r, spoken), "narration").unwrap();
    assert_eq!((f["confidence"].as_str(), f["detail"]["voice"].as_str()), (Some("certain"), Some("made-up-voice")));
    let f = finding(&row(&r, music), "logNote").unwrap();
    assert_eq!((f["detail"]["seed"].as_u64(), f["detail"]["prompt"].as_bool()), (Some(7), Some(true)));
    assert!(finding(&row(&r, kept), "narration").is_none(), "a recipe already recorded stays");
    s.execute(SCAN, json!({"items": [spoken.0, music.0, kept.0], "write": true})).unwrap();
    let n = record(&s, spoken).recipe.unwrap();
    assert_eq!(n.command, "tts.create");
    assert!(n.params.get("text").is_none(), "the script stays in the project's narrations");
    let m = record(&s, music).recipe.unwrap();
    assert_eq!((m.command.as_str(), m.seed, m.params["prompt"].as_str()), ("music.generateNeural", Some(7), Some("warm folk")));
    assert_eq!(record(&s, kept).recipe.unwrap().command, "tts.edit");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A FrameAtlas stand-in: answers from a list, counts its calls, can fail.
struct FakeAtlas {
    answer: Mutex<Vec<AssetMatch>>,
    fail: bool,
    calls: Mutex<Vec<AssetQuery>>,
}

impl FakeAtlas {
    fn new(answer: Vec<AssetMatch>) -> Arc<FakeAtlas> {
        Arc::new(FakeAtlas { answer: Mutex::new(answer), fail: false, calls: Mutex::new(Vec::new()) })
    }
}

impl AssetCatalog for FakeAtlas {
    fn lookup(&self, q: &AssetQuery) -> std::result::Result<Vec<AssetMatch>, String> {
        self.calls.lock().unwrap().push(q.clone());
        if self.fail {
            return Err("made-up failure ".repeat(100));
        }
        Ok(self.answer.lock().unwrap().clone())
    }
}

fn asset(id: &str, name: &str, seconds: Option<f64>, bytes: Option<u64>) -> AssetMatch {
    AssetMatch {
        asset_id: id.into(),
        provider: Some("google_photos".into()),
        file_name: Some(name.into()),
        duration_seconds: seconds,
        bytes,
        ..Default::default()
    }
}

#[test]
fn frame_atlas_matches_by_name_time_and_length() {
    let dir = tmp_dir("prov-scan-atlas");
    let mut s = Session::default();
    let clip = import(&mut s, &wav(&dir, "clip.wav"));
    let made = import(&mut s, &wav(&dir, "Generated Audio/Riser 1.wav"));
    forget(&mut s, &[clip, made]);
    let secs = s.project.item(clip).unwrap().as_media().unwrap().info.duration.seconds();
    let size = s.project.item(clip).unwrap().as_media().unwrap().identity.unwrap().size;
    // one asset, same name and length: likely; written
    let atlas = FakeAtlas::new(vec![asset("asset-1", "CLIP.wav", Some(secs + 0.1), None), asset("asset-x", "other.wav", Some(secs), None)]);
    s.provenance.catalog = Some(atlas.clone());
    let r = s.execute(SCAN, json!({"items": [clip.0, made.0]})).unwrap();
    let f = finding(&row(&r, clip), "frameAtlas").unwrap();
    assert_eq!((f["confidence"].as_str(), f["detail"]["assetId"].as_str()), (Some("likely"), Some("asset-1")));
    assert!(finding(&row(&r, made), "frameAtlas").is_none(), "what AutoCut made is not looked up");
    assert_eq!(atlas.calls.lock().unwrap().len(), 1);
    let q = atlas.calls.lock().unwrap()[0].clone();
    assert_eq!((q.file_name.as_deref(), q.bytes), (Some("clip.wav"), Some(size)));
    // the same size too: certain
    *atlas.answer.lock().unwrap() = vec![asset("asset-2", "clip.wav", Some(secs), Some(size))];
    let r = s.execute(SCAN, json!({"items": [clip.0]})).unwrap();
    assert_eq!(finding(&row(&r, clip), "frameAtlas").unwrap()["confidence"], "certain");
    // two that fit equally: possible, reported and not written
    *atlas.answer.lock().unwrap() = vec![asset("asset-3", "clip.wav", Some(secs), None), asset("asset-4", "clip.wav", Some(secs), None)];
    let r = s.execute(SCAN, json!({"items": [clip.0], "write": true})).unwrap();
    let f = finding(&row(&r, clip), "frameAtlas").unwrap();
    assert_eq!((f["confidence"].as_str(), f["written"].as_bool()), (Some("possible"), Some(false)));
    assert!(record(&s, clip).frame_atlas.is_none());
    // a unique one is written, and then not asked again
    *atlas.answer.lock().unwrap() = vec![asset("asset-5", "clip.wav", Some(secs), None)];
    s.execute(SCAN, json!({"items": [clip.0], "write": true})).unwrap();
    assert_eq!(record(&s, clip).frame_atlas.and_then(|f| f.asset_id).as_deref(), Some("asset-5"));
    let calls = atlas.calls.lock().unwrap().len();
    s.execute(SCAN, json!({"items": [clip.0]})).unwrap();
    assert_eq!(atlas.calls.lock().unwrap().len(), calls);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hostile_catalogue_answers_and_failures_never_break_a_scan() {
    let dir = tmp_dir("prov-scan-hostile-atlas");
    let mut s = Session::default();
    let ids: Vec<ItemId> = (0..5).map(|i| import(&mut s, &wav(&dir, &format!("c{i}.wav")))).collect();
    forget(&mut s, &ids);
    let mut junk = vec![
        AssetMatch { asset_id: String::new(), file_name: Some("c0.wav".into()), ..Default::default() },
        AssetMatch { asset_id: "\0".into(), file_name: Some("c0.wav".into()), ..Default::default() },
        AssetMatch {
            asset_id: "a".repeat(10_000),
            file_name: Some("x".repeat(100_000)),
            duration_seconds: Some(f64::NAN),
            local_path: Some("relative/x".into()),
            ..Default::default()
        },
        AssetMatch {
            asset_id: "neg".into(),
            file_name: Some("c0.wav".into()),
            duration_seconds: Some(-1.0),
            captured: Some("not a time".into()),
            bytes: Some(u64::MAX),
            ..Default::default()
        },
    ];
    junk.extend((0..1000).map(|i| asset(&format!("many-{i}"), "c0.wav", None, None)));
    s.provenance.catalog = Some(FakeAtlas::new(junk));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(SCAN, json!({"write": true})))).expect("no panic").unwrap();
    let f = finding(&row(&r, ids[0]), "frameAtlas").unwrap();
    assert_eq!(f["confidence"], "possible", "a name alone, among many: {f}");
    assert!(f["detail"]["candidates"].as_u64().unwrap() <= MAX_MATCHES as u64);
    // a catalogue that fails is asked three times, then not again; the scan goes on
    let failing = Arc::new(FakeAtlas { answer: Mutex::new(Vec::new()), fail: true, calls: Mutex::new(Vec::new()) });
    s.provenance.catalog = Some(failing.clone());
    let r = s.execute(SCAN, json!({})).unwrap();
    assert_eq!(failing.calls.lock().unwrap().len(), MAX_LOOKUP_FAILURES);
    assert!(r["frameAtlas"].as_str().is_some_and(|f| f.starts_with("stopped asking")), "{r}");
    assert!(row(&r, ids[4])["issues"].as_array().is_some_and(|i| !i.is_empty()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hostile_parameters_records_and_sidecars_are_refused_or_reported() {
    let dir = tmp_dir("prov-scan-hostile");
    let mut s = Session::default();
    for bad in [json!({"items": 3}), json!({"items": ["a"]}), json!({"items": [-1]}), json!({"items": [999_999]}), json!({"write": "yes"}), json!({"write": 1})]
    {
        assert!(s.execute(SCAN, bad.clone()).is_err(), "{bad}");
    }
    let many: Vec<u64> = (0..=MAX_ITEMS as u64).collect();
    assert!(s.execute(SCAN, json!({"items": many})).is_err());
    // a record a newer build wrote is left alone; a broken one is replaced and said so
    let newer = import(&mut s, &wav(&dir, "data/google-photos/cache/made-up-item-9/a.wav"));
    let broken = import(&mut s, &wav(&dir, "data/google-photos/cache/made-up-item-8/b.wav"));
    let newer_text = json!({"format": pv::FORMAT, "version": 99}).to_string();
    s.edit("t", |p, _| {
        p.item_mut(newer).unwrap().metadata.insert(pv::METADATA_KEY.into(), newer_text.clone());
        p.item_mut(broken).unwrap().metadata.insert(pv::METADATA_KEY.into(), "{broken".into());
        Ok(())
    })
    .unwrap();
    // hostile sidecars beside files: read as nothing
    let side = wav(&dir, "side.wav");
    std::fs::write(format!("{side}.json"), format!("{{\"googlePhotosId\":\"{}\"}}", "z".repeat(5000))).unwrap();
    let sided = import(&mut s, &side);
    let binary = wav(&dir, "bin.wav");
    std::fs::write(format!("{binary}.json"), [0xffu8, 0xfe, 0x00, 0x7b]).unwrap();
    let bin = import(&mut s, &binary);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(SCAN, json!({"write": true})))).expect("no panic").unwrap();
    assert!(row(&r, newer)["error"].as_str().is_some_and(|e| e.contains("newer")));
    assert_eq!(s.project.item(newer).unwrap().metadata[pv::METADATA_KEY], newer_text);
    assert!(row(&r, broken)["issues"].as_array().is_some_and(|i| !i.is_empty()));
    assert_eq!(record(&s, broken).google_photos.and_then(|g| g.media_item_id).as_deref(), Some("made-up-item-8"));
    assert!(finding(&row(&r, sided), "pickerSidecar").is_none());
    assert!(finding(&row(&r, bin), "pickerSidecar").is_none());
    // not a media item
    let seq = ItemId(s.execute("file.newSequence", json!({})).unwrap()["sequence"].as_u64().unwrap());
    let r = s.execute(SCAN, json!({"items": [seq.0]})).unwrap();
    assert_eq!(row(&r, seq)["skipped"], "not a media item");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sequence with `items` on audio tracks, one track each.
fn sequence_of(s: &mut Session, items: &[ItemId]) -> ItemId {
    let seq = ItemId(s.execute("file.newSequence", json!({"audio": items.len().max(1)})).unwrap()["sequence"].as_u64().unwrap());
    for (k, id) in items.iter().enumerate() {
        s.execute("timeline.place", json!({"item": id.0, "track": format!("A{}", k + 1), "time": 0})).unwrap();
    }
    seq
}

#[test]
fn at_risk_names_what_a_cleanup_would_lose_nests_followed() {
    let dir = tmp_dir("prov-at-risk");
    let mut s = Session::default();
    let own = import(&mut s, &wav(&dir, "own.wav"));
    let gone = import(&mut s, &wav(&dir, "gone.wav"));
    let picked = import(&mut s, &wav(&dir, "data/google-photos/cache/made-up-item-5/p.wav"));
    s.execute(SCAN, json!({"items": [picked.0], "write": true})).unwrap();
    let r = s.execute("audio.generate", json!({"kind": "whoosh", "duration": 0.5, "place": false, "dir": dir.join("gen").to_string_lossy()})).unwrap();
    let made = ItemId(r["item"].as_u64().unwrap());
    let nested_own = import(&mut s, &wav(&dir, "nested.wav"));
    let outer = sequence_of(&mut s, &[own, gone, picked, made, nested_own]);
    // the last one goes into a nest: only the nest is on the outer sequence's tracks
    let clip = s.active_sequence().unwrap().audio_tracks[4].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    s.execute("clip.nest", json!({"name": "Inner"})).unwrap();
    let direct: Vec<ItemId> = s.project.sequence(outer).unwrap().audio_tracks.iter().flat_map(|t| &t.items).map(|c| c.item).collect();
    assert!(!direct.contains(&nested_own), "the clip is in the nest now");
    std::fs::remove_file(dir.join("gone.wav")).unwrap();
    std::fs::remove_file(r["path"].as_str().unwrap()).unwrap();
    let v = s.execute(AT_RISK, json!({"sequence": outer.0})).unwrap();
    let risky: Vec<u64> = v["atRisk"].as_array().unwrap().iter().map(|r| r["item"].as_u64().unwrap()).collect();
    assert!(risky.contains(&own.0) && risky.contains(&gone.0) && risky.contains(&nested_own.0), "{v:#}");
    assert!(!risky.contains(&picked.0) && !risky.contains(&made.0), "{v:#}");
    assert_eq!(v["lost"], 1, "the missing one is gone for good");
    let g = v["atRisk"].as_array().unwrap().iter().find(|r| r["item"] == gone.0).unwrap();
    assert_eq!(g["missing"], true);
    let restorable = v["restorable"].as_array().unwrap();
    assert_eq!(restorable.len(), 1, "{v:#}");
    assert_eq!((restorable[0]["item"].as_u64(), restorable[0]["via"][0].as_str()), (Some(made.0), Some("recipe")));
    // the active sequence by default; hostile sequences refused
    s.execute("sequence.open", json!({"item": outer.0})).unwrap();
    assert_eq!(s.execute(AT_RISK, json!({})).unwrap()["atRisk"], v["atRisk"]);
    for bad in [json!({"sequence": own.0}), json!({"sequence": 999_999}), json!({"sequence": "x"}), json!({"sequence": -1})] {
        assert!(s.execute(AT_RISK, bad.clone()).is_err(), "{bad}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `delivery.preflight` names the at-risk items at the Reflex tier, as a warning that never blocks.
#[test]
fn the_delivery_gate_warns_about_items_at_risk() {
    let dir = tmp_dir("prov-preflight");
    let mut s = Session::default();
    let own = import(&mut s, &wav(&dir, "own take.wav"));
    sequence_of(&mut s, &[own]);
    let quick = json!({"privacy": false, "narration": false, "mix": false, "motionEnergy": false, "craft": false, "motionCraft": false, "copy": false});
    let r = s.execute("delivery.preflight", quick.clone()).unwrap();
    let c = r["checks"].as_array().unwrap().iter().find(|c| c["check"] == "provenance").cloned().unwrap();
    assert_eq!((c["state"].as_str(), c["tier"].as_str()), (Some("warning"), Some("reflex")), "{c:#}");
    let f = &c["detail"]["findings"][0];
    assert_eq!((f["code"].as_str(), f["tier"].as_str(), f["count"].as_u64()), (Some("atRisk"), Some("reflex"), Some(1)));
    assert!(f["message"].as_str().is_some_and(|m| m.contains("own take.wav")), "{f}");
    assert!(!r["blocking"].as_array().unwrap().iter().any(|b| b == "provenance"));
    assert!(r["summary"]["reflex"].as_u64().unwrap() >= 1);
    // once it has a source pointer, it passes; and the check can be turned off
    s.edit("t", |p, _| {
        let mut rec = Provenance::new(Origin::GooglePhotos);
        rec.google_photos = Some(pv::GooglePhotos { media_item_id: Some("made-up-item-6".into()), ..Default::default() });
        crate::provenance::record_in(p, own, rec);
        Ok(())
    })
    .unwrap();
    let r = s.execute("delivery.preflight", quick.clone()).unwrap();
    assert_eq!(r["checks"].as_array().unwrap().iter().find(|c| c["check"] == "provenance").unwrap()["state"], "pass");
    let mut off = quick;
    off["provenance"] = json!(false);
    let r = s.execute("delivery.preflight", off).unwrap();
    assert_eq!(r["checks"].as_array().unwrap().iter().find(|c| c["check"] == "provenance").unwrap()["state"], "skipped");
    let _ = std::fs::remove_dir_all(&dir);
}
