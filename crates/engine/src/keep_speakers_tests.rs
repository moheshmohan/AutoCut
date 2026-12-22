//! `audio.keepSpeakers` / `audio.removeSpeakers`: the other speakers' stretches faded down by a
//! Keep Speakers effect in one undo step, the main speaker found, transcript names honoured,
//! files processed straight, hostile parameters refused.

use std::sync::Arc;

use filmcraft_project::{ClipId, ItemId, Speaker, TrackItem, Transcript, Word};
use serde_json::json;

use super::*;

const SR: u32 = 48_000;

/// Two voices by their sound: a 220 Hz voice through a 700 Hz resonance (A), a 140 Hz voice
/// through one at 1.8 kHz (B).
fn voice(kind: usize, t: f64) -> f32 {
    let (f0, formant) = if kind == 0 { (220.0, 700.0) } else { (140.0, 1800.0) };
    let mut v = 0.0;
    let mut k = 1.0;
    while k * f0 < 4000.0 {
        let f = k * f0;
        v += (2.0 * std::f64::consts::PI * f * t).sin() / (1.0 + ((f - formant) / 300.0).powi(2));
        k += 1.0;
    }
    let syl = (0.5 - 0.5 * (2.0 * std::f64::consts::PI * 3.0 * t).cos()).max(0.05);
    (0.2 * v * syl) as f32
}

/// A 0–6 s, B 6–10 s, A 10–16 s (A talks most).
fn who(t: f64) -> Option<usize> {
    if t < 0.3 {
        None
    } else if t < 6.0 {
        Some(0)
    } else if t < 10.0 {
        Some(1)
    } else if t < 16.0 {
        Some(0)
    } else {
        None
    }
}

fn mixture() -> Vec<f32> {
    (0..(16.5 * f64::from(SR)) as usize)
        .map(|i| {
            let t = i as f64 / f64::from(SR);
            who(t).map_or(0.0, |k| voice(k, t))
        })
        .collect()
}

fn session() -> (Session, ClipId, ItemId) {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "talk", "audio": 2, "video": 1})).unwrap();
    let x = mixture();
    let inter: Vec<f32> = x.iter().flat_map(|v| [*v, *v]).collect();
    let bytes: Arc<[u8]> = crate::previews::write_wav_f32(&inter, SR).into();
    let item = crate::commands::import_bytes(&mut s, "/talk.wav", bytes, None).unwrap();
    let r = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    let c = ClipId(r["clips"][0].as_u64().unwrap());
    s.execute("edit.deselectAll", json!({})).unwrap();
    (s, c, item)
}

fn clip(s: &Session, c: ClipId) -> TrackItem {
    s.active_sequence().unwrap().find_item(c).unwrap().1.clone()
}

/// The clip's level (dB) over one second from `at`, against the media's own.
fn level_change(s: &Session, c: ClipId, at: f64) -> f64 {
    let it = clip(s, c);
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let a0 = (at * f64::from(SR)) as i64;
    let sig = filmcraft_render::audio::clip_signal(&it, a0, SR as usize, SR, &provider, &filmcraft_render::MixStream::new()).unwrap();
    let e: f64 = sig[0].iter().map(|v| f64::from(*v).powi(2)).sum();
    let own: f64 = (0..SR as usize).map(|i| f64::from(voice(who(at + i as f64 / f64::from(SR)).unwrap_or(0), at + i as f64 / f64::from(SR))).powi(2)).sum();
    10.0 * (e.max(1e-30) / own.max(1e-30)).log10()
}

fn undo_len(s: &mut Session) -> usize {
    s.execute("history.list", json!({})).unwrap()["undo"].as_array().unwrap().len()
}

#[test]
fn keeping_the_main_speaker_fades_the_other_down() {
    let (mut s, c, _) = session();
    let undo0 = undo_len(&mut s);
    let r = s.execute(KEEP, json!({"clips": [c.0], "wait": true})).unwrap();
    let m = &r["outcome"]["media"][0];
    println!("{m}");
    assert_eq!(m["speakers"].as_array().unwrap().len(), 2, "{m}");
    assert_eq!(m["main"], 1);
    assert_eq!(m["speakers"][0]["kept"], true);
    assert_eq!(m["speakers"][1]["kept"], false);
    assert!(m["silencedSeconds"].as_f64().unwrap() > 3.0, "{m}");
    assert_eq!(r["outcome"]["clips"], 1);
    assert_eq!(undo_len(&mut s), undo0 + 1, "one undo step");
    let it = clip(&s, c);
    let e = it.effects.iter().find(|e| e.effect == EFFECT).unwrap();
    assert!(e.param("level").unwrap().is_animated());
    // A untouched, B down by about the depth
    assert!(level_change(&s, c, 2.0).abs() < 0.5, "{}", level_change(&s, c, 2.0));
    assert!(level_change(&s, c, 7.5) < -40.0, "{}", level_change(&s, c, 7.5));
    assert!(level_change(&s, c, 13.0).abs() < 0.5);
    // again with a shallower depth: the same effect, new keyframes
    s.execute(KEEP, json!({"clips": [c.0], "wait": true, "depth": -12})).unwrap();
    assert_eq!(clip(&s, c).effects.iter().filter(|e| e.effect == EFFECT).count(), 1);
    let d = level_change(&s, c, 7.5);
    assert!((-14.0..-10.0).contains(&d), "{d}");
    // remove speaker 1 instead: A goes, B stays
    s.execute(REMOVE, json!({"clips": [c.0], "wait": true, "speakers": [1]})).unwrap();
    assert!(level_change(&s, c, 2.0) < -40.0);
    assert!(level_change(&s, c, 7.5).abs() < 0.5);
    // undo all the way: no effect
    while undo_len(&mut s) > undo0 {
        s.execute("edit.undo", json!({})).unwrap();
    }
    assert!(!clip(&s, c).effects.iter().any(|e| e.effect == EFFECT));
}

/// A `clips` / `clip` that is given but can't be read is refused, naming the key: it never
/// silences the selection's speakers instead (the #6492 rule, on AutoCut's own command).
#[test]
fn an_unreadable_target_is_refused_instead_of_silencing_the_selection() {
    let (mut s, c, _) = session();
    s.state.selection = vec![c];
    for bad in [json!({"clips": c.0}), json!({"clips": [c.0.to_string()]}), json!({"clips": []}), json!({"clip": [c.0]}), json!({"clip": null})] {
        let mut p = bad.clone();
        p["speakers"] = json!([1]);
        p["wait"] = json!(true);
        match s.execute(REMOVE, p) {
            Err(EngineError::BadParams { msg, .. }) => assert!(msg.contains("`clip"), "{bad}: {msg}"),
            other => panic!("{bad}: expected a refusal naming the key, got {other:?}"),
        }
        assert!(!clip(&s, c).effects.iter().any(|e| e.effect == EFFECT), "{bad} silenced the selection");
    }
    // with no target, the selection is acted on, as before
    s.execute(REMOVE, json!({"speakers": [1], "wait": true})).unwrap();
    assert!(clip(&s, c).effects.iter().any(|e| e.effect == EFFECT));
}

#[test]
fn analysing_only_changes_nothing() {
    let (mut s, c, _) = session();
    let undo0 = undo_len(&mut s);
    let r = s.execute(KEEP, json!({"clips": [c.0], "wait": true, "analyse": true})).unwrap();
    assert_eq!(r["outcome"]["clips"], 0);
    assert_eq!(r["outcome"]["media"][0]["speakers"].as_array().unwrap().len(), 2);
    assert_eq!(undo_len(&mut s), undo0);
    assert!(!clip(&s, c).effects.iter().any(|e| e.effect == EFFECT));
}

#[test]
fn transcript_speakers_are_used_by_name() {
    let (mut s, c, item) = session();
    let tick = |x: f64| filmcraft_time::Tick((x * TICKS_PER_SECOND as f64) as i64);
    let mut words = Vec::new();
    let mut t = 0.5;
    while t < 15.5 {
        let sp = who(t).unwrap_or(0) as u32;
        words.push(Word { text: "word".into(), start: tick(t), end: tick(t + 0.3), speaker: Some(sp), confidence: 1.0 });
        t += 0.4;
    }
    let tr =
        Transcript { language: "en".into(), source: "manual".into(), speakers: vec![Speaker { name: "Host".into() }, Speaker { name: "Guest".into() }], words };
    let mut p = (*s.project).clone();
    p.transcripts.insert(item, Arc::new(tr));
    s.project = Arc::new(p);
    let r = s.execute(REMOVE, json!({"clips": [c.0], "wait": true, "speakers": "guest"})).unwrap();
    let m = &r["outcome"]["media"][0];
    assert!(m["method"].as_str().unwrap().starts_with("transcript"), "{m}");
    assert_eq!(m["speakers"][1]["name"], "Guest");
    assert_eq!(m["speakers"][1]["kept"], false);
    assert!(level_change(&s, c, 7.5) < -40.0);
    assert!(level_change(&s, c, 2.0).abs() < 0.5);
    // a name nobody has is reported, nothing silenced for it
    let r = s.execute(REMOVE, json!({"clips": [c.0], "wait": true, "speakers": ["Nobody"]})).unwrap();
    assert_eq!(r["outcome"]["media"][0]["unknown"], json!(["Nobody"]));
}

#[test]
fn files_are_processed_straight() {
    let dir = std::env::temp_dir().join(format!("filmcraft-speakers-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let x = mixture();
    let input = dir.join("talk.wav");
    std::fs::write(&input, crate::previews::write_wav_f32(&x.iter().flat_map(|v| [*v, *v]).collect::<Vec<_>>(), SR)).unwrap();
    let out = dir.join("kept.wav");
    let mut s = Session::default();
    let r = s.execute(KEEP, json!({"path": input.to_string_lossy(), "out": out.to_string_lossy()})).unwrap();
    assert!(out.exists());
    assert_eq!(r["media"][0]["main"], 1, "{r}");
    // without the separation model overlaps stay as they are, and the result says so
    let m = &r["media"][0];
    assert!(["kept", "separated"].contains(&m["overlapMethod"].as_str().unwrap()), "{m}");
    assert!(m["separated"].is_array());
    for o in ["keep", "separate"] {
        let r = s.execute(KEEP, json!({"path": input.to_string_lossy(), "out": out.to_string_lossy(), "overlaps": o})).unwrap();
        assert!(r["media"][0]["overlapMethod"].is_string());
    }
    let r = s.execute(KEEP, json!({"path": input.to_string_lossy(), "out": out.to_string_lossy(), "overlaps": "silence"})).unwrap();
    assert_eq!(r["media"][0]["overlapMethod"], "silenced");
    let a = s.execute(KEEP, json!({"path": input.to_string_lossy(), "analyse": true})).unwrap();
    assert_eq!(a["media"][0]["speakers"].as_array().unwrap().len(), 2);
    assert!(s.execute(KEEP, json!({"path": input.to_string_lossy()})).is_err(), "no out");
    // asked not to wait it is a job, and what that says is the same answer: agents no longer hold
    // up the app's window for as long as the file takes
    for p in [
        json!({"path": input.to_string_lossy(), "out": out.to_string_lossy(), "overlaps": "silence"}),
        json!({"path": input.to_string_lossy(), "analyse": true}),
    ] {
        let now = s.execute(KEEP, p.clone()).unwrap();
        std::fs::remove_file(&out).unwrap_or_default();
        let mut later = crate::waited::tests::polled(&mut s, KEEP, p.clone()).unwrap();
        assert!(later["job"].is_u64(), "{later}");
        later.as_object_mut().unwrap().remove("job");
        assert_eq!(later, now);
        assert_eq!(out.exists(), p.get("out").is_some());
    }
    assert!(s.execute(KEEP, json!({"path": input.to_string_lossy(), "out": dir.join("x.mp3").to_string_lossy()})).is_err());
    assert!(s.execute(KEEP, json!({"path": dir.join("missing.wav").to_string_lossy(), "out": out.to_string_lossy()})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hostile_parameters_are_refused() {
    let (mut s, c, _) = session();
    for bad in [
        json!({"speakers": ""}),
        json!({"speakers": 0}),
        json!({"speakers": 65}),
        json!({"speakers": []}),
        json!({"speakers": [true]}),
        json!({"speakers": "x".repeat(300)}),
        json!({"depth": 5}),
        json!({"depth": "deep"}),
        json!({"fade": 10}),
        json!({"overlaps": "maybe"}),
        json!({"maxSpeakers": 0}),
    ] {
        let mut p = bad.clone();
        p["clips"] = json!([c.0]);
        assert!(s.execute(KEEP, p).is_err(), "{bad}");
    }
    assert!(s.execute(REMOVE, json!({"clips": [c.0]})).is_err(), "remove needs speakers");
    assert!(s.execute(KEEP, json!({})).is_err(), "nothing selected");
    assert!(s.execute(KEEP, json!({"clips": [987_654]})).is_err());
}

/// A real conversation (`FILMCRAFT_KEEP_LIVE_WAV`, two voices with overlaps) with the models in
/// the data folder: the overlaps are separated in the file written, and `overlaps: "keep"` leaves
/// them.
#[test]
fn a_file_keeps_its_speaker_through_overlaps_when_live() {
    let Some(input) = std::env::var_os("FILMCRAFT_KEEP_LIVE_WAV") else { return };
    let dir = std::env::temp_dir().join(format!("filmcraft-speakers-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("kept.wav");
    let mut s = Session::default();
    let p = json!({"path": input.to_string_lossy(), "out": out.to_string_lossy()});
    let r = s.execute(KEEP, p.clone()).unwrap();
    let m = &r["media"][0];
    println!("{m}");
    assert_eq!(m["overlapMethod"], "separated", "{m}");
    assert!(!m["separated"].as_array().unwrap().is_empty());
    let mut keep = p.clone();
    keep["overlaps"] = json!("keep");
    let r = s.execute(KEEP, keep).unwrap();
    assert_eq!(r["media"][0]["overlapMethod"], "kept");
    let _ = std::fs::remove_dir_all(&dir);
}
