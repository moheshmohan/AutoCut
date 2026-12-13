//! Tests of [`super`]: the record round-trips, hostile and oversize values are refused or capped
//! without a panic, unknown fields are kept (top level) or ignored (inside a block), and merging
//! keeps what a newer record does not say.

use super::*;
use crate::{ItemKind, Label, Project};
use serde_json::json;

fn full() -> Provenance {
    Provenance {
        origin: Some(Origin::Generated),
        file: Some(FileInfo {
            name: Some("Whoosh 1.wav".into()),
            bytes: Some(192_044),
            fingerprint: Some("00112233445566ff".into()),
            sha256: Some("ab".repeat(32)),
            captured: Some("2026-12-06T10:00:00Z".into()),
        }),
        google_photos: Some(GooglePhotos {
            media_item_id: Some("made-up-item-1".into()),
            filename: Some("clip.mp4".into()),
            created: Some("2024-05-17T09:30:00Z".into()),
            mime_type: Some("video/mp4".into()),
            download: Some("pickerReencode".into()),
        }),
        frame_atlas: Some(FrameAtlas {
            asset_id: Some("asset-1".into()),
            provider: Some("google_photos".into()),
            source_id: Some("source-1".into()),
            library_media_id: Some("library-1".into()),
        }),
        insta360: Some(Insta360 {
            recording: Some("VID_20260101_100000_00_001".into()),
            captured: Some("2026-01-01T10:00:00".into()),
            lens: None,
            camera: Some("a camera".into()),
            from_cloud: Some(true),
        }),
        local: Some(Local { imported_from: Some("/media/clip.mp4".into()), imported_at: Some("2026-12-06T10:00:00Z".into()) }),
        recipe: Some(Recipe {
            command: "audio.generate".into(),
            params: json!({"kind": "whoosh", "duration": 0.5, "seed": 3}),
            seed: Some(3),
            output: None,
            model: Some(ModelRef { id: "oscillators".into(), weights: Some("oscillators".into()) }),
            provider: Some(ProviderRef { id: "tool".into(), name: Some("A tool".into()), version: None }),
            steps: vec![ToolStep { provider: "tool".into(), args: vec!["--seed".into(), "3".into()] }],
            app: Some(AppRef { version: "0.16.0".into(), build: Some("abc".into()), commit: None }),
            inputs: vec![Input { item: Some(4), bytes: Some(10), fingerprint: Some("0000000000000063".into()), role: Some("source".into()) }],
            deterministic: true,
        }),
        copies: vec![DerivedCopy { kind: "upscaled".into(), path: Some("/media/clip (upscaled).mp4".into()), file: None, recipe: None }],
        backup: vec![BackupEntry { service: Some("googlePhotos".into()), media_item_id: Some("made-up-backup".into()), ..Default::default() }],
        restored: Some(Restored { method: "search".into(), exact: true, at: Some("2026-12-13T10:00:00Z".into()), path: Some("/media/moved/clip.mp4".into()) }),
        extra: BTreeMap::new(),
    }
}

fn item_with(meta: Option<&str>) -> ProjectItem {
    let mut p = Project::new("t");
    let id = p.add_item("a", Label::Iris, ItemKind::Graphic { width: 16, height: 16, rate: Default::default() }, None);
    let mut it = p.item(id).unwrap().clone();
    if let Some(m) = meta {
        it.metadata.insert(METADATA_KEY.into(), m.into());
    }
    it
}

#[test]
fn a_full_record_round_trips() {
    let r = full();
    let text = r.to_metadata().unwrap();
    assert!(text.len() <= MAX_BYTES);
    let back = parse(&text).unwrap();
    assert!(back.issues.is_empty(), "{:?}", back.issues);
    assert_eq!(back.record, r);
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["format"], FORMAT);
    assert_eq!(v["version"], VERSION);
    assert_eq!(v["origin"], "generated");
    assert_eq!(v["googlePhotos"]["mediaItemId"], "made-up-item-1");
    assert_eq!(v["recipe"]["deterministic"], true);
}

#[test]
fn identities_read_back_from_the_file_block() {
    let id = MediaIdentity { size: 10, fingerprint: 99 };
    let f = FileInfo::of("a.wav", Some(id));
    assert_eq!(f.fingerprint.as_deref(), Some("0000000000000063"));
    assert_eq!(f.identity(), Some(id));
    assert_eq!(FileInfo { fingerprint: Some("not hex".into()), bytes: Some(1), ..Default::default() }.identity(), None);
    assert_eq!(FileInfo::of("", None), FileInfo::default());
}

#[test]
fn oversize_values_are_refused_and_never_written() {
    let big = format!("{{\"format\":\"autocut.provenance\",\"version\":1,\"x\":\"{}\"}}", "a".repeat(MAX_BYTES));
    assert!(matches!(parse(&big), Err(ProvenanceError::TooLarge(_))));
    // too many unknown fields: let go before the record is written
    let mut r = Provenance::new(Origin::Local);
    for i in 0..40 {
        r.extra.insert(format!("k{i}"), json!("b".repeat(MAX_PARAM_TEXT_CHARS)));
    }
    let text = r.to_metadata().unwrap();
    assert!(text.len() <= MAX_BYTES);
    assert!(parse(&text).unwrap().record.extra.is_empty());
    // a recipe that is too large even after capping is refused, and the item keeps its record
    let mut it = item_with(Some(&full().to_metadata().unwrap()));
    let mut huge = Provenance::new(Origin::Generated);
    huge.recipe = Some(Recipe {
        command: "x".into(),
        params: Value::Array((0..MAX_JSON_ENTRIES).map(|_| json!("c".repeat(MAX_PARAM_TEXT_CHARS))).collect()),
        ..Default::default()
    });
    let before = it.metadata.clone();
    assert!(matches!(merge_into_item(&mut it, huge), Err(ProvenanceError::TooLarge(_))));
    assert_eq!(it.metadata, before);
}

#[test]
fn long_strings_and_lists_are_capped() {
    let mut r = Provenance::new(Origin::Generated);
    r.file = Some(FileInfo { name: Some("n".repeat(MAX_TEXT_CHARS * 2)), ..Default::default() });
    r.recipe = Some(Recipe {
        command: "c".into(),
        params: json!({"prompt": "é".repeat(MAX_PARAM_TEXT_CHARS + 10)}),
        inputs: (0..MAX_LIST as u64 * 2).map(|i| Input { item: Some(i), ..Default::default() }).collect(),
        ..Default::default()
    });
    let back = parse(&r.to_metadata().unwrap()).unwrap().record;
    assert_eq!(back.file.unwrap().name.unwrap().chars().count(), MAX_TEXT_CHARS);
    let recipe = back.recipe.unwrap();
    assert_eq!(recipe.params["prompt"].as_str().unwrap().chars().count(), MAX_PARAM_TEXT_CHARS);
    assert_eq!(recipe.inputs.len(), MAX_LIST);
}

#[test]
fn hostile_values_never_panic_and_keep_what_reads() {
    for bad in ["", "null", "[]", "3", "\"text\"", "{", "{\"format\":\"something.else\"}", "{\"version\":\"one\"}", "{\"version\":-1}"] {
        assert!(matches!(parse(bad), Err(ProvenanceError::Invalid(_))), "{bad}");
    }
    assert_eq!(parse("{\"version\": 7}"), Err(ProvenanceError::Newer(7)));
    // a block of the wrong shape is dropped and said; the rest stays
    let text = json!({
        "format": FORMAT, "version": 1, "origin": 5,
        "file": {"bytes": "many"}, "local": {"importedFrom": "/a.mov"},
        "recipe": [1, 2], "copies": [{"kind": "upscaled"}, 7], "backup": "none",
    })
    .to_string();
    let p = parse(&text).unwrap();
    assert_eq!(p.record.origin, None);
    assert_eq!(p.record.file, None);
    assert_eq!(p.record.recipe, None);
    assert_eq!(p.record.local.unwrap().imported_from.as_deref(), Some("/a.mov"));
    assert_eq!(p.record.copies.len(), 1);
    assert!(p.record.backup.is_empty());
    assert_eq!(p.issues.len(), 5, "{:?}", p.issues);
    // nesting deeper than serde_json reads is an error, not a stack overflow
    let deep = format!("{{\"x\":{}{}}}", "[".repeat(10_000), "]".repeat(10_000));
    assert!(parse(&deep).is_err());
    // nesting that reads is cut at the depth cap
    let nested = format!("{{\"recipe\":{{\"command\":\"c\",\"params\":{}1{}}}}}", "[".repeat(40), "]".repeat(40));
    let r = parse(&nested).unwrap().record.recipe.unwrap();
    let mut v = &r.params;
    let mut depth = 0;
    while let Some(next) = v.get(0) {
        v = next;
        depth += 1;
    }
    assert!(v.is_null() && depth == MAX_JSON_DEPTH, "{depth} {v}");
}

#[test]
fn truncated_and_flipped_records_never_panic() {
    let text = full().to_metadata().unwrap();
    let bytes = text.as_bytes();
    for n in 0..bytes.len() {
        if let Ok(t) = std::str::from_utf8(&bytes[..n]) {
            let _ = parse(t);
        }
    }
    for i in 0..bytes.len() {
        for bit in [0x01u8, 0x20, 0x80] {
            let mut b = bytes.to_vec();
            b[i] ^= bit;
            if let Ok(t) = std::str::from_utf8(&b)
                && let Ok(p) = parse(t)
            {
                // whatever reads writes back within the cap
                assert!(p.record.to_metadata().is_ok_and(|m| m.len() <= MAX_BYTES));
            }
        }
    }
}

#[test]
fn unknown_fields_are_kept_at_the_top_and_ignored_in_blocks() {
    let text = json!({
        "format": FORMAT, "version": 1, "origin": "fromTheFuture",
        "file": {"name": "a.wav", "newField": 1},
        "futureBlock": {"a": [1, 2, 3]},
    })
    .to_string();
    let p = parse(&text).unwrap();
    assert!(p.issues.is_empty(), "{:?}", p.issues);
    assert_eq!(p.record.origin, Some(Origin::Other("fromTheFuture".into())));
    assert_eq!(p.record.extra.get("futureBlock"), Some(&json!({"a": [1, 2, 3]})));
    let again: Value = serde_json::from_str(&p.record.to_metadata().unwrap()).unwrap();
    assert_eq!(again["origin"], "fromTheFuture");
    assert_eq!(again["futureBlock"], json!({"a": [1, 2, 3]}));
    assert!(again["file"].get("newField").is_none());
}

#[test]
fn merging_keeps_what_the_newer_record_does_not_say() {
    let mut r = Provenance::new(Origin::Local);
    r.local = Some(Local { imported_from: Some("/a.wav".into()), imported_at: Some("then".into()) });
    r.file = Some(FileInfo::of("a.wav", Some(MediaIdentity { size: 1, fingerprint: 2 })));
    let mut made = Provenance::new(Origin::Generated);
    made.file = Some(FileInfo { sha256: Some("ff".into()), ..Default::default() });
    made.recipe = Some(Recipe { command: "audio.generate".into(), ..Default::default() });
    r.merge(made);
    assert_eq!(r.origin, Some(Origin::Generated));
    let f = r.file.clone().unwrap();
    assert_eq!((f.name.as_deref(), f.bytes, f.sha256.as_deref()), (Some("a.wav"), Some(1), Some("ff")));
    assert_eq!(r.local.clone().unwrap().imported_from.as_deref(), Some("/a.wav"));
    // a later plain import or catalogue handoff never takes a more specific origin away
    r.merge(Provenance::new(Origin::Local));
    r.merge(Provenance::new(Origin::FrameAtlas));
    assert_eq!(r.origin, Some(Origin::Generated));
    let mut handed = Provenance::new(Origin::Local);
    handed.merge(Provenance::new(Origin::FrameAtlas));
    assert_eq!(handed.origin, Some(Origin::FrameAtlas));
    handed.merge(Provenance::new(Origin::GooglePhotos));
    assert_eq!(handed.origin, Some(Origin::GooglePhotos));
    // a copy replaces the copy of its kind; backups are added once
    let copy = |path: &str| DerivedCopy { kind: "upscaled".into(), path: Some(path.into()), ..Default::default() };
    let backup = BackupEntry { service: Some("googlePhotos".into()), media_item_id: Some("x".into()), ..Default::default() };
    for path in ["/one.mp4", "/two.mp4"] {
        r.merge(Provenance { copies: vec![copy(path)], backup: vec![backup.clone()], ..Default::default() });
    }
    assert_eq!(r.copies, vec![copy("/two.mp4")]);
    assert_eq!(r.backup.len(), 1);
}

#[test]
fn items_merge_and_a_newer_or_broken_record_is_handled() {
    let mut it = item_with(None);
    assert_eq!(of_item(&it), Ok(None));
    assert_eq!(merge_into_item(&mut it, Provenance::new(Origin::Recorded)), Ok(Vec::new()));
    assert_eq!(of_item(&it).unwrap().unwrap().record.origin, Some(Origin::Recorded));
    // a newer build's record is left alone
    let newer = json!({"format": FORMAT, "version": 9, "origin": "local"}).to_string();
    let mut it = item_with(Some(&newer));
    assert_eq!(merge_into_item(&mut it, Provenance::new(Origin::Generated)), Err(ProvenanceError::Newer(9)));
    assert_eq!(it.metadata[METADATA_KEY], newer);
    // a broken one is replaced, and says so
    let mut it = item_with(Some("{not json"));
    let issues = merge_into_item(&mut it, Provenance::new(Origin::Generated)).unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(of_item(&it).unwrap().unwrap().record.origin, Some(Origin::Generated));
}

/// How an item was restored is replaced by the next restore, capped, and a hostile value is
/// dropped and said without losing the rest.
#[test]
fn a_restore_is_recorded_replaced_and_checked() {
    let mut r = full();
    r.merge(Provenance { restored: Some(Restored { method: "picker".into(), exact: false, ..Default::default() }), ..Default::default() });
    let back = parse(&r.to_metadata().unwrap()).unwrap().record;
    assert_eq!(back.restored, Some(Restored { method: "picker".into(), exact: false, at: None, path: None }));
    assert!(back.recipe.is_some(), "the rest stays");
    let long =
        json!({"format": FORMAT, "version": 1, "restored": {"method": "m".repeat(MAX_TEXT_CHARS * 3), "exact": true, "path": "p".repeat(MAX_TEXT_CHARS + 1)}})
            .to_string();
    let r = parse(&long).unwrap().record.restored.unwrap();
    assert_eq!((r.method.chars().count(), r.path.unwrap().chars().count(), r.exact), (MAX_TEXT_CHARS, MAX_TEXT_CHARS, true));
    for bad in [json!("search"), json!({"exact": "yes"}), json!([1]), json!({"method": 7})] {
        let text = json!({"format": FORMAT, "version": 1, "origin": "local", "restored": bad}).to_string();
        let p = parse(&text).unwrap();
        assert_eq!((p.record.restored.as_ref(), p.record.origin.clone()), (None, Some(Origin::Local)), "{bad}");
        assert_eq!(p.issues.len(), 1, "{bad}");
    }
}

#[test]
fn the_record_survives_a_project_file_round_trip() {
    let mut p = Project::new("t");
    let id = p.add_item("a", Label::Iris, ItemKind::Graphic { width: 16, height: 16, rate: Default::default() }, None);
    let it = p.item_mut(id).unwrap();
    merge_into_item(it, full()).unwrap();
    let back: Project = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
    assert_eq!(of_item(back.item(id).unwrap()).unwrap().unwrap().record, full());
}

#[test]
fn find_all_skips_the_record_and_its_own_column_reads_it() {
    use crate::find::{FindOp, FindQuery};
    let mut p = Project::new("t");
    // (graphic sources never match a search: a sequence does)
    let id = p.new_sequence("a", crate::SequenceSettings::default(), 1, 1, None);
    merge_into_item(p.item_mut(id).unwrap(), full()).unwrap();
    assert!(FindQuery::simple("All", FindOp::Contains, "importedFrom").find(&p).is_empty());
    assert_eq!(FindQuery::simple(&crate::find::metadata_id(METADATA_KEY), FindOp::Contains, "importedFrom").find(&p), vec![id]);
}
