//! `audio.dereverb`: a copy of the media's sound without the room's echo, made once and mixed in
//! by the clips' DeReverb (WPE) effect; one undo step, reused when it covers the clips, `off`,
//! Essential Sound's WPE method, `audio.enhanceFile`'s dereverb mode, hostile parameters.

use std::sync::Arc;

use filmcraft_audio_dsp::room::{Room, convolve};
use filmcraft_project::{ClipId, ItemId, TrackItem};
use serde_json::json;

use super::*;

const SR: u32 = 48_000;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Syllables of a gliding pulse train through two resonators, pauses between.
fn speechlike(secs: f64) -> Vec<f32> {
    let fs = f64::from(SR);
    let n = (secs * fs) as usize;
    let mut rng = Rng(77);
    let mut x = vec![0f32; n];
    let mut at = (0.1 * fs) as usize;
    while at < n {
        let len = ((0.12 + 0.2 * rng.next()) * fs) as usize;
        let gap = ((0.08 + 0.25 * rng.next()) * fs) as usize;
        let (f0, f1, f2) = (100.0 + 100.0 * rng.next(), 300.0 + 500.0 * rng.next(), 900.0 + 1500.0 * rng.next());
        let res = |f: f64, bw: f64| {
            let r = (-std::f64::consts::PI * bw / fs).exp();
            (2.0 * r * (2.0 * std::f64::consts::PI * f / fs).cos(), -r * r)
        };
        let ((a1, a2), (b1, b2)) = (res(f1, 80.0), res(f2, 120.0));
        let (mut s1, mut s2, mut u1, mut u2, mut ph) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
        for i in 0..len {
            let Some(slot) = x.get_mut(at + i) else { break };
            ph += f0 / fs;
            let src = if ph >= 1.0 {
                ph -= 1.0;
                1.0
            } else {
                0.0
            };
            let v = src + a1 * s1 + a2 * s2;
            (s2, s1) = (s1, v);
            let w = v + b1 * u1 + b2 * u2;
            (u2, u1) = (u1, w);
            *slot = (0.01 * (v + 0.6 * w) * (std::f64::consts::PI * i as f64 / len as f64).sin()) as f32;
        }
        at += len + gap;
    }
    let peak = x.iter().fold(0f32, |m, v| m.max(v.abs())).max(1e-9);
    x.iter().map(|v| v * 0.4 / peak).collect()
}

/// Speech-like sound in a room (RT60 0.7 s), stereo microphones 14 cm apart.
fn reverberant(secs: f64) -> (Vec<f32>, Vec<f32>) {
    let dry = speechlike(secs);
    let mut ch = Vec::new();
    for dx in [0.0, 0.14] {
        let room = Room { size: [6.0, 4.5, 3.0], source: [2.0, 2.2, 1.5], mic: [3.4 + dx, 2.6, 1.4], rt60: 0.7 };
        let mut w = convolve(&dry, &room.impulse_response(SR, 0.9).unwrap().samples);
        w.truncate(dry.len());
        ch.push(w);
    }
    let r = ch.pop().unwrap();
    (ch.pop().unwrap(), r)
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("filmcraft-dereverb-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn session(secs: f64) -> (Session, ClipId, ItemId) {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "echo", "audio": 2, "video": 1})).unwrap();
    let (l, r) = reverberant(secs);
    let inter: Vec<f32> = l.iter().zip(&r).flat_map(|(a, b)| [*a, *b]).collect();
    let bytes: Arc<[u8]> = crate::previews::write_wav_f32(&inter, SR).into();
    let item = crate::commands::import_bytes(&mut s, "/hall.wav", bytes, None).unwrap();
    let res = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    let c = ClipId(res["clips"][0].as_u64().unwrap());
    s.execute("edit.deselectAll", json!({})).unwrap();
    (s, c, item)
}

fn clip(s: &Session, c: ClipId) -> TrackItem {
    s.active_sequence().unwrap().find_item(c).unwrap().1.clone()
}

fn signal(s: &Session, c: ClipId, from: f64, secs: f64) -> Vec<f32> {
    let it = clip(s, c);
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let a0 = (from * f64::from(SR)) as i64;
    let sig = filmcraft_render::audio::clip_signal(&it, a0, (secs * f64::from(SR)) as usize, SR, &provider, &filmcraft_render::MixStream::new()).unwrap();
    sig[0].clone()
}

fn energy(x: &[f32]) -> f64 {
    x.iter().map(|v| f64::from(*v).powi(2)).sum()
}

fn undo_len(s: &mut Session) -> usize {
    s.execute("history.list", json!({})).unwrap()["undo"].as_array().unwrap().len()
}

#[test]
fn a_copy_is_made_once_and_mixed_in_by_the_clips_effect() {
    let dir = tmp("copy");
    let (mut s, c, item) = session(12.0);
    let before = signal(&s, c, 1.0, 10.0);
    let undo0 = undo_len(&mut s);
    let r = s.execute("audio.dereverb", json!({"clips": [c.0], "wait": true, "folder": dir.to_string_lossy()})).unwrap();
    assert!(r["job"].is_u64(), "{r}");
    let made = &r["outcome"]["made"][0];
    assert!(made["removedDb"].as_f64().unwrap() > 0.0, "{r}");
    assert_eq!(undo_len(&mut s), undo0 + 1, "one undo step");
    // the copy: beside nothing of the user's, in the folder, never over the media
    let copy = s.project.item(item).unwrap().as_media().unwrap().interpret.dereverbed.clone().unwrap();
    assert!(copy.path.ends_with("hall (echo removed).wav"), "{}", copy.path);
    assert!(std::path::Path::new(&copy.path).exists());
    assert_eq!(copy.method, method());
    assert_eq!(copy.start, Tick::ZERO);
    assert!(copy.duration >= Tick(11 * TICKS_PER_SECOND));
    // the effect, first in the chain, at 100 %
    let it = clip(&s, c);
    let e = it.effects.iter().find(|e| e.effect == EFFECT).unwrap();
    assert!(e.enabled && !e.essential);
    assert_eq!(e.f64_at("mix", Tick::ZERO), 100.0);
    // the clip hears the copy: less late energy, the same length
    let after = signal(&s, c, 1.0, 10.0);
    assert_eq!(after.len(), before.len());
    let removed = 10.0 * (energy(&before) / energy(&after)).log10();
    assert!(removed > 0.3, "{removed} dB");
    // mix 0: the clip's own sound again
    s.execute("effects.setParam", json!({"clip": c.0, "effect": EFFECT, "param": "mix", "value": 0.0})).ok();
    let it = clip(&s, c);
    if it.effects.iter().any(|e| e.effect == EFFECT && e.f64_at("mix", Tick::ZERO) == 0.0) {
        let zero = signal(&s, c, 1.0, 10.0);
        let diff = zero.iter().zip(&before).fold(0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(diff < 1e-5, "{diff}");
        s.execute("edit.undo", json!({})).unwrap();
    }
    // again: the copy covers the clip, so no job and no new file
    let r = s.execute("audio.dereverb", json!({"clips": [c.0], "amount": 60, "folder": dir.to_string_lossy()})).unwrap();
    assert!(r["job"].is_null(), "{r}");
    assert_eq!(r["reused"], json!([item.0]));
    assert_eq!(clip(&s, c).effects.iter().find(|e| e.effect == EFFECT).unwrap().f64_at("mix", Tick::ZERO), 60.0);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    // off: the effect goes, the copy stays with the media
    s.execute("audio.dereverb", json!({"clips": [c.0], "off": true})).unwrap();
    assert!(!clip(&s, c).effects.iter().any(|e| e.effect == EFFECT));
    assert!(s.project.item(item).unwrap().as_media().unwrap().interpret.dereverbed.is_some());
    let off = signal(&s, c, 1.0, 10.0);
    assert!(off.iter().zip(&before).all(|(a, b)| (a - b).abs() < 1e-5));
    // undo all the way back: no copy, no effect
    while undo_len(&mut s) > undo0 {
        s.execute("edit.undo", json!({})).unwrap();
    }
    assert!(s.project.item(item).unwrap().as_media().unwrap().interpret.dereverbed.is_none());
    assert!(!clip(&s, c).effects.iter().any(|e| e.effect == EFFECT));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_copy_plays_the_media_as_it_is() {
    let dir = tmp("missing");
    let (mut s, c, item) = session(6.0);
    let before = signal(&s, c, 0.5, 4.0);
    s.execute("audio.dereverb", json!({"clips": [c.0], "wait": true, "folder": dir.to_string_lossy()})).unwrap();
    let path = s.project.item(item).unwrap().as_media().unwrap().interpret.dereverbed.clone().unwrap().path;
    std::fs::remove_file(&path).unwrap();
    // the project opened where the copy is not (moved without it): the media's own sound
    let mut p = (*s.project).clone();
    if let Some(filmcraft_project::ItemKind::Media(m)) = p.item_mut(item).map(|i| &mut i.kind) {
        m.interpret.dereverbed.as_mut().unwrap().path = dir.join("elsewhere.wav").to_string_lossy().into_owned();
    }
    s.project = Arc::new(p);
    let after = signal(&s, c, 0.5, 4.0);
    assert!(after.iter().zip(&before).all(|(a, b)| (a - b).abs() < 1e-5));
    // asked again, the copy is made again
    let r = s.execute("audio.dereverb", json!({"clips": [c.0], "wait": true, "folder": dir.to_string_lossy()})).unwrap();
    assert!(r["job"].is_u64(), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn essential_sound_reduce_reverb_by_wpe() {
    let dir = tmp("essential");
    let (mut s, c, item) = session(6.0);
    s.execute("essentialSound.setType", json!({"clips": [c.0], "type": "dialogue"})).unwrap();
    s.execute("essentialSound.set", json!({"clips": [c.0], "values": {"repair.reverb.on": true}})).unwrap();
    assert!(clip(&s, c).effects.iter().any(|e| e.effect == "dereverb" && e.essential));
    assert!(s.execute("essentialSound.set", json!({"clips": [c.0], "key": "repair.reverbMethod", "value": "echo"})).is_err());
    // the copy is made where the app keeps media (beside it): point the test's at the folder
    let r = s.execute("essentialSound.set", json!({"clips": [c.0], "key": "repair.reverbMethod", "value": "wpe"})).unwrap();
    let it = clip(&s, c);
    assert!(!it.effects.iter().any(|e| e.effect == "dereverb"), "the live one goes");
    let e = it.effects.iter().find(|e| e.effect == EFFECT).unwrap();
    assert!(e.essential);
    assert_eq!(e.f64_at("mix", Tick::ZERO), 50.0, "amount 5 → 50 %");
    // a job was started for the copy (it may fail to write beside an in-memory file: then no copy)
    if let Some(job) = r["job"].as_u64() {
        while s.jobs.iter().find(|j| j.id == job).is_some_and(|j| !j.progress.finished.load(Ordering::Relaxed)) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        crate::dereverb::poll(&mut s);
    }
    // with a copy made explicitly, the essential effect is kept as it is (one effect)
    s.execute("audio.dereverb", json!({"clips": [c.0], "wait": true, "folder": dir.to_string_lossy()})).ok();
    let n = clip(&s, c).effects.iter().filter(|e| e.effect == EFFECT).count();
    assert_eq!(n, 1);
    assert!(s.project.item(item).unwrap().as_media().unwrap().interpret.dereverbed.is_some());
    // the copy is recorded with the item: how it was made, from the item by fingerprint
    let copy_path = s.project.item(item).unwrap().as_media().unwrap().interpret.dereverbed.clone().unwrap().path;
    let rec = filmcraft_project::provenance::of_item(s.project.item(item).unwrap()).unwrap().unwrap().record;
    let copy = rec.copies.iter().find(|c| c.kind == "dereverbed").expect("the copy is listed");
    assert_eq!(copy.path.as_deref(), Some(copy_path.as_str()));
    let r = copy.recipe.as_ref().unwrap();
    assert_eq!(r.command, CMD);
    assert!(r.params["method"].as_str().is_some_and(|m| m.starts_with("wpe")), "{}", r.params);
    assert_eq!(r.inputs[0].item, Some(item.0));
    // off sets Reduce Reverb back to the live method
    s.execute("audio.dereverb", json!({"clips": [c.0], "off": true})).unwrap();
    let it = clip(&s, c);
    assert!(it.effects.iter().any(|e| e.effect == "dereverb" && e.essential));
    assert!(!it.effects.iter().any(|e| e.effect == EFFECT));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hostile_parameters_are_refused() {
    let (mut s, c, _) = session(2.0);
    for bad in [json!(-1), json!(101), json!("lots"), json!(f64::MAX)] {
        assert!(s.execute("audio.dereverb", json!({"clips": [c.0], "amount": bad})).is_err(), "{bad}");
    }
    assert!(s.execute("audio.dereverb", json!({"clips": [999_999]})).is_err());
    assert!(s.execute("audio.dereverb", json!({})).is_err(), "nothing selected");
    let mut empty = Session::default();
    assert!(empty.execute("audio.dereverb", json!({"clips": [1]})).is_err(), "no sequence");
}

#[test]
fn files_lose_their_echo_with_enhance_file() {
    let dir = tmp("file");
    let (l, r) = reverberant(8.0);
    let inter: Vec<f32> = l.iter().zip(&r).flat_map(|(a, b)| [*a, *b]).collect();
    let input = dir.join("in.wav");
    std::fs::write(&input, crate::previews::write_wav_f32(&inter, SR)).unwrap();
    let out = dir.join("out.wav");
    let mut s = Session::default();
    let v = s.execute("audio.enhanceFile", json!({"path": input.to_string_lossy(), "out": out.to_string_lossy(), "mode": "dereverb", "lufs": "none"})).unwrap();
    assert_eq!(v["mode"], "dereverb");
    assert_eq!(v["dereverb"]["method"], json!(method()));
    assert!(v["dereverb"]["removedDb"].as_f64().unwrap() > 0.0, "{v}");
    assert!(out.exists());
    assert!(s.execute("audio.enhanceFile", json!({"path": input.to_string_lossy(), "out": out.to_string_lossy(), "mode": "echo"})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wav_header_sizes_saturate() {
    let h = wav_header(u64::MAX, 2, SR);
    assert_eq!(&h[0..4], b"RIFF");
    assert_eq!(u32::from_le_bytes([h[40], h[41], h[42], h[43]]), u32::MAX - 36);
    let h = wav_header(10, 3, SR);
    assert_eq!(u32::from_le_bytes([h[40], h[41], h[42], h[43]]), 120);
    assert_eq!(u16::from_le_bytes([h[22], h[23]]), 3);
}

#[test]
fn many_channels_go_one_by_one() {
    let x: Vec<Vec<f32>> = (0..3).map(|k| speechlike(1.0).iter().map(|v| v * (k + 1) as f32).collect()).collect();
    let y = wpe_planar(&x, SR).unwrap();
    assert_eq!(y.len(), 3);
    assert!(y.iter().zip(&x).all(|(a, b)| a.len() == b.len()));
    let mono = wpe_planar(&x[2..], SR).unwrap();
    assert_eq!(mono[0], y[2], "the third channel alone");
}
