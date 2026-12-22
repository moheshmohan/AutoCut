//! AV548: no export writes over a file another export in the queue, or one still running, writes.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Session;

const WAV: &str = "Waveform Audio 48 kHz 16-bit";

/// A scratch directory under the workspace `target/`, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let d = filmcraft_testkit::workspace_root().join("target").join("export-tests").join(format!("outputs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Scratch(d)
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().to_string()
    }
    /// The folder as an export's `path`: the file is then named after its sequence.
    fn folder(&self) -> String {
        format!("{}/", self.0.display())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The demo project with a sequence of each name.
fn sequences(names: &[&str]) -> (Session, Vec<u64>) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let ids = names
        .iter()
        .map(|name| {
            let id = s.execute("file.newSequence", json!({"name": "New", "width": 320, "height": 180, "fps": 25})).unwrap()["sequence"].as_u64().unwrap();
            s.execute("clip.rename", json!({"item": id, "name": name})).unwrap();
            assert_eq!(s.project.item(filmcraft_project::ItemId(id)).unwrap().name, *name);
            id
        })
        .collect();
    (s, ids)
}

/// Queue `sequence`, `p` over a quarter second of WAV; the path it was given.
fn add(s: &mut Session, sequence: u64, p: Value) -> crate::Result<String> {
    let mut q = json!({"preset": WAV, "sequence": sequence, "range": "custom", "startSeconds": 0, "endSeconds": 0.25});
    for (k, v) in p.as_object().unwrap() {
        q[k] = v.clone();
    }
    let r = s.execute("export.queue.add", q)?;
    let id = r["added"][0].clone();
    Ok(r["items"].as_array().unwrap().iter().find(|i| i["id"] == id).unwrap()["path"].as_str().unwrap().to_string())
}

fn name(path: &str) -> &str {
    Path::new(path).file_name().unwrap().to_str().unwrap()
}

fn statuses(s: &mut Session) -> Vec<String> {
    let r = s.execute("export.queue.list", json!({})).unwrap();
    r["items"].as_array().unwrap().iter().map(|i| i["status"].as_str().unwrap().to_string()).collect()
}

#[test]
fn sequences_with_one_name_queue_to_files_of_their_own() {
    let (mut s, ids) = sequences(&["Cut", "Cut", "Cut"]);
    let dir = Scratch::new("same-name");
    // no path: beside the project
    s.path = Some(dir.path("edit.fcproj"));
    let a = add(&mut s, ids[0], json!({})).unwrap();
    let b = add(&mut s, ids[1], json!({"endSeconds": 0.5})).unwrap();
    let c = add(&mut s, ids[2], json!({"path": dir.folder(), "endSeconds": 0.75})).unwrap();
    assert_eq!([name(&a), name(&b), name(&c)], ["Cut.wav", "Cut_2.wav", "Cut_3.wav"]);
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert_eq!(statuses(&mut s), ["done"; 3]);
    let len = |p: &str| std::fs::metadata(p).unwrap().len();
    assert_eq!([len(&a), len(&b), len(&c)], [12_000, 24_000, 36_000].map(|n| 44 + n * 4), "each sequence's own sound");
    // a finished item keeps its file too
    let d = add(&mut s, ids[1], json!({"start": true, "wait": true})).unwrap();
    assert_eq!(name(&d), "Cut_4.wav");
    assert_eq!(len(&a), 44 + 12_000 * 4);
}

#[test]
fn one_call_for_several_sequences_of_one_name_gives_each_its_file() {
    let (mut s, ids) = sequences(&["Cut", "Cut"]);
    let dir = Scratch::new("same-name-batch");
    let r = s
        .execute(
            "export.queue.add",
            json!({"preset": WAV, "path": dir.folder(), "sequences": ids, "ranges": [{"startSeconds": 0, "endSeconds": 0.1}, {"startSeconds": 1, "endSeconds": 1.1}]}),
        )
        .unwrap();
    let mut names: Vec<&str> = r["items"].as_array().unwrap().iter().map(|i| name(i["path"].as_str().unwrap())).collect();
    assert_eq!(names[0], "Cut.wav");
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 4, "{names:?}");
    let r = s.execute("export.queue.add", json!({"preset": WAV, "path": dir.folder(), "sequences": ids})).unwrap();
    let names: std::collections::HashSet<&str> = r["items"].as_array().unwrap().iter().map(|i| name(i["path"].as_str().unwrap())).collect();
    assert_eq!(names.len(), 6, "{names:?}");
}

/// Mac and Windows disks keep one file for names that differ only in case, and a Mac disk one for
/// the two ways to write an accented letter.
#[test]
fn names_that_are_one_file_on_a_mac_or_windows_disk_are_one_name() {
    let (mut s, ids) = sequences(&["Cut", "CUT", "Caf\u{e9}", "cafe\u{301}"]);
    let dir = Scratch::new("case");
    let names: Vec<String> = ids.iter().map(|&q| name(&add(&mut s, q, json!({"path": dir.folder()})).unwrap()).to_string()).collect();
    assert_eq!(names, ["Cut.wav", "CUT_2.wav", "Caf\u{e9}.wav", "cafe\u{301}_2.wav"]);
    let e = add(&mut s, ids[0], json!({"path": dir.path("cut.WAV")})).unwrap_err().to_string();
    assert!(e.contains("Cut.wav"), "{e}");
}

/// Stills are numbered straight after the name: 1,200 frames of `Shot 1` are `Shot 10000.png` to
/// `Shot 11199.png`, and `Shot 10` starts at `Shot 10000.png` too.
#[test]
fn numbered_stills_of_two_sequences_do_not_mix() {
    let (mut s, ids) = sequences(&["Shot 1", "Shot 10", "Shot 2", "Shot 2"]);
    let dir = Scratch::new("stills");
    let mut still = |q: u64, seconds: f64| {
        let p = add(&mut s, q, json!({"preset": null, "format": "png", "path": dir.folder(), "endSeconds": seconds})).unwrap();
        name(&p).to_string()
    };
    assert_eq!(still(ids[0], 48.0), "Shot 1.png");
    assert_eq!(still(ids[1], 1.0), "Shot 10_2.png");
    assert_eq!(still(ids[2], 1.0), "Shot 2.png");
    assert_eq!(still(ids[3], 1.0), "Shot 2_2.png");
}

/// The caption sidecar is `<name>.srt` whatever the video's format: two sequences of one name would
/// share it. One sequence's exports of the same range write the same captions, so they may.
#[test]
fn caption_sidecars_of_two_sequences_do_not_mix() {
    let (mut s, ids) = sequences(&["Cut", "Cut"]);
    let dir = Scratch::new("sidecars");
    for &q in &ids {
        s.execute("sequence.open", json!({"item": q})).unwrap();
        s.execute("captions.add", json!({"text": format!("line of {q}"), "seconds": 0, "durationSeconds": 0.2})).unwrap();
    }
    let srt = json!({"path": dir.folder(), "captionSidecar": "srt"});
    let mut flac = srt.clone();
    flac["preset"] = Value::Null;
    flac["format"] = json!("flac");
    let a = add(&mut s, ids[0], srt.clone()).unwrap();
    let again = add(&mut s, ids[0], flac.clone()).unwrap();
    let b = add(&mut s, ids[1], flac).unwrap();
    assert_eq!([name(&a), name(&again), name(&b)], ["Cut.wav", "Cut.flac", "Cut_2.flac"]);
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert_eq!(statuses(&mut s), ["done"; 3]);
    let read = |n: &str| std::fs::read_to_string(dir.path(n)).unwrap();
    assert!(read("Cut.srt").contains(&format!("line of {}", ids[0])), "{}", read("Cut.srt"));
    assert!(read("Cut_2.srt").contains(&format!("line of {}", ids[1])), "{}", read("Cut_2.srt"));
}

#[test]
fn a_named_file_another_export_will_write_is_refused() {
    let (mut s, ids) = sequences(&["A", "B"]);
    let dir = Scratch::new("explicit");
    let out = dir.path("out.wav");
    add(&mut s, ids[0], json!({"path": out})).unwrap();
    // the same file, spelled another way
    for path in [out.clone(), dir.path("./sub/../out.wav"), dir.path("OUT.wav")] {
        let e = add(&mut s, ids[1], json!({"path": path})).unwrap_err().to_string();
        assert!(e.contains("queued export 1") && e.contains("out.wav"), "{e}");
    }
    // several ranges: nothing is queued when one can't be
    let ranges = json!([{"startSeconds": 0, "endSeconds": 0.1}, {"startSeconds": 1, "endSeconds": 1.1}]);
    assert!(add(&mut s, ids[1], json!({"path": out, "ranges": ranges})).is_err());
    assert_eq!(statuses(&mut s), ["ready"]);
    // exporting there now would be written over when the queue gets to it
    for cmd in ["file.exportMedia", "export.quick"] {
        let e =
            s.execute(cmd, json!({"preset": WAV, "path": out, "range": "custom", "startSeconds": 0, "endSeconds": 0.1, "wait": true})).unwrap_err().to_string();
        assert!(e.contains("queued export 1"), "{cmd}: {e}");
    }
    assert!(!Path::new(&out).exists());
    // once it is written, naming the file again replaces it, as before
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert_eq!(add(&mut s, ids[1], json!({"path": out, "endSeconds": 0.5})).unwrap(), out);
    // and the first can't be retried over the one that now waits
    let e = s.execute("export.queue.retry", json!({"id": 1})).unwrap_err().to_string();
    assert!(e.contains("queued export 2"), "{e}");
    assert_eq!(statuses(&mut s), ["done", "ready"]);
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert_eq!(std::fs::metadata(&out).unwrap().len(), 44 + 24_000 * 4);
    s.execute("export.queue.retry", json!({"id": 1})).unwrap();
}

#[test]
fn quick_export_leaves_the_queues_and_a_running_exports_file_alone() {
    let (mut s, ids) = sequences(&["Cut"]);
    let dir = Scratch::new("quick");
    s.path = Some(dir.path("edit.fcproj"));
    let queued = add(&mut s, ids[0], json!({})).unwrap();
    // long enough to be still running for the calls below
    let long = |p: Value| {
        let mut q = json!({"preset": "Apple ProRes 422 HQ", "range": "custom", "startSeconds": 0, "endSeconds": 3000});
        for (k, v) in p.as_object().unwrap() {
            q[k] = v.clone();
        }
        q
    };
    let quick = |s: &mut Session, p: Value| s.execute("export.quick", p).map(|r| r["path"].as_str().unwrap().to_string());
    let wav = quick(&mut s, json!({"preset": WAV, "range": "custom", "startSeconds": 0, "endSeconds": 0.1, "wait": true})).unwrap();
    assert_eq!([name(&queued), name(&wav)], ["Cut.wav", "Cut_2.wav"]);
    let first = quick(&mut s, long(json!({}))).unwrap();
    let second = quick(&mut s, long(json!({}))).unwrap();
    assert_eq!([name(&first), name(&second)], ["Cut.mov", "Cut_2.mov"]);
    let e = s.execute("file.exportMedia", long(json!({"path": first}))).unwrap_err().to_string();
    assert!(e.contains("still being written") && e.contains("Cut.mov"), "{e}");
    let e = add(&mut s, ids[0], long(json!({"path": second}))).unwrap_err().to_string();
    assert!(e.contains("still being written"), "{e}");
    for j in &s.jobs {
        j.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let t0 = std::time::Instant::now();
    while s.jobs.iter().any(|j| j.result.lock().unwrap().is_none()) {
        assert!(t0.elapsed().as_secs() < 60, "the exports stop when cancelled");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // over, so the name is free again
    assert_eq!(name(&add(&mut s, ids[0], long(json!({"path": first}))).unwrap()), "Cut.mov");
}

/// AV552: every project exports to the Default Output Folder, so a name FilmCraft fills in there is
/// not another project's file. Beside its own project an export replaces the one before, as ever.
#[test]
fn the_default_output_folder_keeps_each_projects_export() {
    let dir = Scratch::new("shared-folder");
    let shared = dir.path("Renders");
    let quarter = |p: Value| {
        let mut q = json!({"preset": WAV, "range": "custom", "startSeconds": 0, "endSeconds": 0.25, "wait": true});
        for (k, v) in p.as_object().unwrap() {
            q[k] = v.clone();
        }
        q
    };
    let quick = |s: &mut Session, p: Value| s.execute("export.quick", quarter(p)).map(|r| r["path"].as_str().unwrap().to_string()).unwrap();
    let project = |setting: &str| {
        let (mut s, _) = sequences(&["Sequence 01"]);
        s.path = Some(dir.path("edit.fcproj"));
        s.execute("prefs.set", json!({"key": "general.defaultOutputFolder", "value": setting})).unwrap();
        s
    };
    let mut a = project(&shared);
    assert_eq!(quick(&mut a, json!({})), Path::new(&shared).join("Sequence 01.wav").to_string_lossy());
    // another project, another day: nothing is queued or running
    let mut b = project(&shared);
    assert_eq!(name(&quick(&mut b, json!({"endSeconds": 0.5}))), "Sequence 01_2.wav");
    // a form's own suggestion is not a choice, a path is
    let shown = Path::new(&shared).join("Sequence 01.wav").to_string_lossy().to_string();
    let queued = b.execute("export.queue.add", quarter(json!({"path": shown, "uniqueName": true}))).unwrap();
    assert_eq!(name(queued["items"][0]["path"].as_str().unwrap()), "Sequence 01_3.wav");
    assert_eq!(std::fs::metadata(&shown).unwrap().len(), 44 + 12_000 * 4, "the first project's file is untouched");
    assert_eq!(quick(&mut b, json!({"path": shown, "endSeconds": 0.5})), shown);
    assert_eq!(std::fs::metadata(&shown).unwrap().len(), 44 + 24_000 * 4);
    // with no folder set
    let mut c = project("");
    for _ in 0..2 {
        assert_eq!(quick(&mut c, json!({})), dir.path("Sequence 01.wav"));
    }
}
