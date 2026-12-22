//! A job's long commands never run on the thread that owns the session (in the app, its window):
//! they run as jobs of their own, which the host waits for. These send what AutoCut sends, with
//! `wait: true`, through the host's executor, while this thread serves the port as the app does
//! once per frame.

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

use filmcraft_autocut::Executor;
use filmcraft_autocut::host::PortExecutor;
use filmcraft_engine::Session;
use filmcraft_engine::cutout::{Cut, PersonCutter, Pick};
use filmcraft_engine::insta360::{Downloaded, Insta360Host, Recording};
use filmcraft_engine::interpolate::Tweener;
use filmcraft_engine::upscale::Enlarger;
use serde_json::{Value, json};

/// The threads a stand-in worked on. (A tool may do its work on helpers while the session waits,
/// so the thread alone does not tell: [`run`] says whether the session was free.)
#[derive(Clone, Default)]
struct Threads(Arc<Mutex<HashSet<ThreadId>>>);

impl Threads {
    /// Works here for a moment, so that its job is seen running.
    fn note(&self) {
        self.0.lock().unwrap().insert(std::thread::current().id());
        std::thread::sleep(Duration::from_millis(20));
    }
    fn worked(&self) -> bool {
        !self.0.lock().unwrap().is_empty()
    }
    fn here(&self) -> bool {
        self.0.lock().unwrap().contains(&std::thread::current().id())
    }
}

/// Someone standing still in the middle of the picture.
struct Cutter(Threads);

impl PersonCutter for Cutter {
    fn cut(&self, _: &[u8], w: usize, h: usize, _: Pick, _: Option<[f32; 4]>, points: usize) -> Result<Option<Cut>, String> {
        self.0.note();
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
        let turn = |i: usize| i as f32 / points as f32 * std::f32::consts::TAU;
        let outline = (0..points).map(|i| (cx + 30.0 * turn(i).sin(), cy - 40.0 * turn(i).cos())).collect();
        Ok(Some(Cut { bbox: [cx - 30.0, cy - 40.0, 60.0, 80.0], outline }))
    }
}

/// Insta360 Studio "downloading" recordings that are not on this disk.
struct Studio(Threads);

impl Insta360Host for Studio {
    fn default_folders(&self) -> Vec<String> {
        vec!["/nowhere".into()]
    }
    fn scan(&self, _: &[String]) -> Vec<Recording> {
        Vec::new()
    }
    fn studio_ready(&self) -> Result<(), String> {
        Ok(())
    }
    fn download(&self, names: &[String], _: bool, _: &filmcraft_engine::export::Progress) -> Result<Vec<Downloaded>, String> {
        self.0.note();
        Ok(names.iter().map(|n| Downloaded { name: n.clone(), requested: true, path: None, why: Some("not in the cloud".into()) }).collect())
    }
}

/// The demo project, its first clip's media taken as a 360° panorama: the session and the clip.
fn demo_360() -> (Session, u64) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let (clip, item) = {
        let it = &s.active_sequence().unwrap().video_tracks[0].items[0];
        (it.id.0, it.item.0)
    };
    s.execute("media.vrProperties", json!({"items": [item], "projection": "equirectangular"})).unwrap();
    (s, clip)
}

/// Runs `id` as a job of AutoCut's does, serving the port here: its answer, and whether this
/// thread was free while a job the command started was still running.
fn run(s: &mut Session, id: &'static str, params: Value) -> (Result<Value, String>, bool) {
    let before: Vec<u64> = s.jobs.iter().map(|j| j.id).collect();
    let ex = PortExecutor { port: s.autocut.port.handle(None), progress: Arc::default() };
    let job = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(ex.execute(id, params))
    });
    let mut free = false;
    while !job.is_finished() {
        s.pump_port(Duration::from_millis(8));
        free |= s.jobs.iter().any(|j| !before.contains(&j.id) && !j.progress.finished.load(Ordering::Relaxed));
    }
    (job.join().unwrap(), free)
}

#[test]
fn cutting_out_a_person_leaves_the_session_free() {
    let (mut s, clip) = demo_360();
    let threads = Threads::default();
    s.cutouts.cutter = Some(Arc::new(Cutter(threads.clone())));
    let (r, free) = run(&mut s, "clip.cutOut", json!({"clip": clip, "wait": true}));
    let r = r.unwrap();
    assert!(free && threads.worked() && !threads.here(), "the frames were looked at on the session's thread");
    // the director reports how many outlines there are, and puts the person in front next
    assert!(r["outlines"].as_u64().is_some_and(|n| n > 3), "{r}");
    s.execute("clip.personInFront", json!({"clip": clip})).unwrap();
}

#[test]
fn a_cloud_download_leaves_the_session_free() {
    let mut s = Session::default();
    let threads = Threads::default();
    s.insta360 = Some(Arc::new(Studio(threads.clone())));
    let (r, free) = run(&mut s, "insta360.download", json!({"names": ["VID_093"], "wait": true}));
    assert_eq!(r.unwrap()["downloads"][0]["why"], "not in the cloud");
    assert!(free && threads.worked() && !threads.here(), "Studio was driven on the session's thread");
}

/// `id` on the demo's 360° clip: free meanwhile, its keyframes in the project when it answers.
fn analysis_360(id: &'static str, mut p: Value, clip_key: &str, made: &str) {
    let (mut s, clip) = demo_360();
    p[clip_key] = if clip_key == "clip" { json!(clip) } else { json!([clip]) };
    p["wait"] = json!(true);
    let (r, free) = run(&mut s, id, p);
    let r = r.unwrap();
    assert!(free, "{id} held the session until it was done");
    assert_eq!(r.pointer(made).and_then(|m| m["clips"].as_array()).map(Vec::len), Some(1), "{r}");
    let it = s.active_sequence().unwrap().find_item(filmcraft_engine::project::ClipId(clip)).unwrap().1.clone();
    let keys = it.effects.iter().flat_map(|e| e.params.values()).map(|p| p.keyframes.len()).max();
    assert!(keys >= Some(2), "{id}: {keys:?} keyframes: {r}");
}

#[test]
fn stabilising_360_leaves_the_session_free() {
    analysis_360("clip.stabilize360", json!({"mode": "smooth"}), "clips", "/result");
}

#[test]
fn following_in_360_leaves_the_session_free() {
    analysis_360("clip.follow360", json!({"target": "box", "box": [0.45, 0.45, 0.1, 0.1]}), "clip", "/result");
}

#[test]
fn a_360_hyperlapse_leaves_the_session_free() {
    analysis_360("clip.hyperlapse360", json!({"speed": 400.0, "mode": "strong"}), "clips", "/stabilize/result");
}

#[test]
fn a_label_that_follows_leaves_the_session_free() {
    let (mut s, clip) = demo_360();
    let p = json!({"clip": clip, "box": [0.4, 0.4, 0.2, 0.2], "text": "R2-D2", "style": "callout", "wait": true});
    let (r, free) = run(&mut s, "track.label", p);
    let r = r.unwrap();
    assert!(free, "track.label held the session until it was done");
    // the showcase takes the callout's clip from here
    assert!(r["track"]["made"]["clip"].as_u64().is_some(), "{r}");
}

/// Each pixel a 4 × 4 block.
struct Blocks(Threads);

impl Enlarger for Blocks {
    fn enlarge(&self, rgba: &[u8], w: usize, h: usize, _: f32, _: &mut dyn FnMut(usize, usize) -> bool) -> Result<(Vec<u8>, usize, usize), String> {
        self.0.note();
        let px = |i: usize| rgba[i * 4..i * 4 + 4].to_vec();
        let out = (0..w * h * 16).flat_map(|o| px((o / (w * 4) / 4) * w + (o % (w * 4)) / 4)).collect();
        Ok((out, w * 4, h * 4))
    }
}

/// The first frame, held.
struct Held(Threads);

impl Tweener for Held {
    fn between(&self, a: &[u8], _: &[u8], _: usize, _: usize, _: f32) -> Result<Vec<u8>, String> {
        self.0.note();
        Ok(a.to_vec())
    }
}

/// Numbered pictures of a moving bar in a folder of their own; the folder.
fn pictures(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("fc-port-free-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for k in 0..8u32 {
        let bar = |x: u32| if x / 8 == k { 230 } else { 40 };
        image::RgbaImage::from_fn(96, 64, |x, _| image::Rgba([bar(x), 90, 120, 255])).save(dir.join(format!("bar{k:04}.png"))).unwrap();
    }
    dir
}

#[test]
fn upscaling_leaves_the_session_free() {
    let (dir, threads) = (pictures("upscale"), Threads::default());
    filmcraft_engine::upscale::use_stand_in(Arc::new(Blocks(threads.clone())));
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [dir.join("bar0000.png").to_string_lossy()]})).unwrap();
    let (r, free) = run(&mut s, "media.upscale", json!({"items": r["items"], "factor": 4, "folder": dir.to_string_lossy(), "wait": true}));
    let r = r.unwrap();
    assert!(free && threads.worked() && !threads.here(), "the picture was enlarged on the session's thread");
    assert!(r["outcome"].is_object() && r["outcome"]["error"].is_null(), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn smoothing_slow_motion_leaves_the_session_free() {
    let (dir, threads) = (pictures("interpolate"), Threads::default());
    filmcraft_engine::interpolate::use_stand_in(Arc::new(Held(threads.clone())));
    let mut s = Session::default();
    // (only videos are smoothed: half a second of the demo, exported)
    let movie = dir.join("demo.mp4").to_string_lossy().into_owned();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let size = json!({"path": movie, "format": "h264", "width": 160, "height": 90, "range": "custom", "startSeconds": 0, "endSeconds": 0.5, "wait": true});
    s.execute("file.exportMedia", size).unwrap();
    let r = s.execute("file.import", json!({"paths": [movie]})).unwrap();
    let (r, free) = run(&mut s, "media.interpolate", json!({"items": r["items"], "factor": 2, "folder": dir.to_string_lossy(), "wait": true}));
    let r = r.unwrap();
    assert!(free && threads.worked() && !threads.here(), "media.interpolate held the session until it was done");
    assert!(r["outcome"].is_object() && r["outcome"]["error"].is_null(), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}
