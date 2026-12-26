//! `export.queue.addBin`: a bin's clips and sequences in the export queue.

use std::path::{Path, PathBuf};

use filmcraft_export::{SampleFormat, image_sequence_path, write_wav};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::Session;
use crate::media_test_util::tmp_dir;

const WAV: &str = "Waveform Audio 48 kHz 16-bit";

fn make_bin(s: &mut Session, name: &str) -> Value {
    s.execute("file.newBin", json!({"name": name})).unwrap()["bin"].clone()
}

/// A mono WAV file of `samples`, imported.
fn import_wav(s: &mut Session, path: &Path, samples: &[f32]) -> Value {
    std::fs::write(path, write_wav(samples, 1, 48_000, SampleFormat::Int16).unwrap()).unwrap();
    s.execute("file.import", json!({"paths": [path]})).unwrap()["items"][0].clone()
}

fn matte(s: &mut Session, name: &str) -> Value {
    let p = json!({"name": name, "color": "#ff0000", "width": 64, "height": 36, "seconds": 0.2});
    s.execute("file.newColorMatte", p).unwrap()["item"].clone()
}

fn move_to(s: &mut Session, bin: &Value, items: Value) {
    s.execute("project.moveToBin", json!({"bin": bin, "items": items})).unwrap();
}

fn file_name(job: &Value) -> String {
    PathBuf::from(job["path"].as_str().unwrap()).file_name().unwrap().to_string_lossy().into_owned()
}

/// The first sample of the middle of a sound file, and its length in seconds.
fn middle(path: &str) -> (f32, f64) {
    let m = filmcraft_media::open_path(Path::new(path), &[]).unwrap();
    let seconds = m.info().duration.seconds();
    (m.audio((seconds * 24_000.0) as i64, 1, 48_000).unwrap().channels[0][0], seconds)
}

#[test]
fn a_bin_of_subclips_exports_each_ones_own_part() {
    let dir = tmp_dir("bin-subclips");
    let mut s = Session::default();
    // quiet, then loud
    let mut samples = vec![0.125; 24_000];
    samples.extend(vec![0.5; 12_000]);
    let source = import_wav(&mut s, &dir.join("Shot.wav"), &samples);
    let original = std::fs::read(dir.join("Shot.wav")).unwrap();
    let cut = Tick::from_seconds_f64(0.5).0;
    let subclip =
        |s: &mut Session, a: i64, b: i64| s.execute("clip.makeSubclip", json!({"item": source, "name": "Shot", "start": a, "end": b})).unwrap()["item"].clone();
    let parts = [subclip(&mut s, 0, cut), subclip(&mut s, cut, Tick::from_seconds_f64(0.75).0)];
    let bin = make_bin(&mut s, "Shots");
    move_to(&mut s, &bin, json!(parts));
    let (project, undo) = (s.project.clone(), s.history.undo.len());

    // into the folder the source is in: its file is not written over
    let r = s.execute("export.queue.addBin", json!({"bin": bin, "path": dir, "preset": WAV})).unwrap();
    assert_eq!(r["added"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(r["skipped"], json!([]));
    assert!(std::sync::Arc::ptr_eq(&s.project, &project) && s.history.undo.len() == undo, "the project is as it was");
    let jobs = r["items"].as_array().unwrap();
    assert_eq!([file_name(&jobs[0]), file_name(&jobs[1])], ["Shot_2.wav", "Shot_3.wav"]);
    assert_eq!([&jobs[0]["sourceItem"], &jobs[1]["sourceItem"]], [&parts[0], &parts[1]]);
    assert_eq!((&jobs[0]["sequenceName"], &jobs[0]["preset"], &jobs[0]["status"]), (&json!("Shot"), &json!(WAV), &json!("ready")));

    let r = s.execute("export.queue.start", json!({"wait": true})).unwrap();
    let jobs = r["items"].as_array().unwrap();
    let out: Vec<(f32, f64)> = jobs
        .iter()
        .map(|j| {
            assert_eq!(j["status"], "done", "{j}");
            middle(j["path"].as_str().unwrap())
        })
        .collect();
    assert!((out[0].1 - 0.5).abs() < 1e-3 && (out[1].1 - 0.25).abs() < 1e-3, "{out:?}");
    assert!(out[0].0 > 0.0 && out[1].0 > out[0].0 * 2.0, "the quiet part, then the loud one: {out:?}");
    assert_eq!(std::fs::read(dir.join("Shot.wav")).unwrap(), original);
}

#[test]
fn a_bin_exports_the_bins_inside_it_and_its_sequences_between_their_marks() {
    let dir = tmp_dir("bin-nested");
    let mut s = Session::default();
    let bin = make_bin(&mut s, "Shots");
    let inner = s.execute("file.newBin", json!({"name": "Inner", "parent": bin})).unwrap()["bin"].clone();
    let clip = matte(&mut s, "Shot");
    let made = s.execute("file.newSequenceFromClip", json!({"items": [clip]})).unwrap();
    s.execute("effects.setParam", json!({"clip": made["clips"][0], "effect": "opacity", "param": "opacity", "value": 20.0})).unwrap();
    s.execute("markers.markIn", json!({"frame": 1})).unwrap();
    s.execute("markers.markOut", json!({"frame": 2})).unwrap();
    let empty = s.execute("file.newSequence", json!({"name": "Empty"})).unwrap()["sequence"].clone();
    move_to(&mut s, &bin, json!([clip, empty]));
    move_to(&mut s, &inner, json!([made["sequence"]]));

    let r = s.execute("export.queue.addBin", json!({"bin": bin, "path": dir, "format": "png", "start": true, "wait": true})).unwrap();
    assert_eq!(r["skipped"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!((&r["skipped"][0]["item"], &r["skipped"][0]["name"]), (&empty, &json!("Empty")));
    let jobs = r["items"].as_array().unwrap();
    assert_eq!(jobs.len(), 2);
    let of_clip = jobs.iter().find(|j| j["sourceItem"] == clip).unwrap();
    let of_sequence = jobs.iter().find(|j| j["sequence"] == made["sequence"]).unwrap();
    assert_eq!(of_sequence["sourceItem"], Value::Null);
    let red = |j: &Value| {
        assert_eq!(j["status"], "done", "{j}");
        // numbered pictures, the first one
        let first = image_sequence_path(j["result"]["path"].as_str().unwrap(), 0, j["result"]["frames"].as_u64().unwrap());
        let image = image::open(first).unwrap().to_rgb8();
        assert_eq!(image.dimensions(), (64, 36), "the clip's own size");
        image.get_pixel(32, 18)[0]
    };
    assert!(red(of_sequence) < red(of_clip), "the sequence with its effects, the clip without");
    assert_eq!(of_sequence["result"]["frames"], 2);
}

#[test]
fn what_the_format_cannot_take_is_left_out_and_named() {
    let dir = tmp_dir("bin-streams");
    let mut s = Session::default();
    let picture = matte(&mut s, "Plate");
    let sound = import_wav(&mut s, &dir.join("tone.wav"), &[0.125; 12_000]);
    let bin = make_bin(&mut s, "Sources");
    move_to(&mut s, &bin, json!([picture, sound]));
    let out = dir.join("Out");
    for (format, taken, left, file) in [("wav", &sound, &picture, "tone.wav"), ("mov", &picture, &sound, "Plate.mov")] {
        let r = s.execute("export.queue.addBin", json!({"bin": bin, "path": out, "format": format})).unwrap();
        let added = r["added"][0].clone();
        let job = r["items"].as_array().unwrap().iter().find(|j| j["id"] == added).unwrap();
        assert_eq!((&job["sourceItem"], file_name(job).as_str()), (taken, file), "without the clip file's extension");
        assert_eq!(r["skipped"].as_array().unwrap().len(), 1, "{r}");
        assert_eq!(&r["skipped"][0]["item"], left);
        assert!(r["skipped"][0]["reason"].as_str().unwrap().starts_with("no "), "{r}");
    }
}

#[test]
fn a_bin_that_cannot_be_queued_says_why() {
    let file = tmp_dir("bin-errors").join("a file.png");
    std::fs::write(&file, b"x").unwrap();
    let mut s = Session::default();
    let bin = make_bin(&mut s, "Shots");
    let mut fails = |p: Value, why: &str| {
        let e = s.execute("export.queue.addBin", p.clone()).unwrap_err().to_string();
        assert!(e.contains(why), "{p}: {e}");
    };
    for id in [json!(null), json!([1]), json!(-1), json!(1.25), json!("1")] {
        fails(json!({"bin": id}), "need `bin`");
    }
    fails(json!({"bin": u64::MAX}), "no bin");
    fails(json!({"bin": bin}), "is empty");
    let clip = matte(&mut s, "Plate");
    move_to(&mut s, &bin, json!([clip]));
    let mut fails = |p: Value, why: &str| {
        let mut q = json!({"bin": bin, "format": "png"});
        q.as_object_mut().unwrap().extend(p.as_object().unwrap().clone());
        let e = s.execute("export.queue.addBin", q).unwrap_err().to_string();
        assert!(e.contains(why), "{p}: {e}");
        assert!(s.export_queue.items.is_empty());
    };
    // a range is refused, also one that can't be read
    for p in [json!({"range": "entire"}), json!({"ranges": []}), json!({"startSeconds": 0}), json!({"endFrame": "soon"}), json!({"endTimecode": 7})] {
        fails(p, "its own range");
    }
    for path in [json!(7), json!(" "), json!(file)] {
        fails(json!({"path": path}), "is the folder");
    }
    fails(json!({"format": "wav"}), "can be exported (no sound");
}
