//! A background job whose thread can't start ends at once as failed, with the reason, wherever a
//! job is started: `jobs.list` gives it finished with that error, the header stops counting it as
//! running, Cancel finds it over, and the lists of pending results that wait on it let go of it,
//! applying nothing.
//!
//! Ported from upstream FilmCraft c0a3cacb8 and c97bdf22a (#6142), with AutoCut's own jobs (the
//! outline jobs of Find the Sky and Cut Out the Person, the explainer's shots and the dub packs)
//! added. Before
//! the fix each of these jobs stayed `"finished": false` for good.

use std::sync::atomic::Ordering;

use filmcraft_media::DemoScene;
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::Session;
use crate::export_tools::REFUSE_NEXT_SPAWN;
use crate::media_test_util::{make_movie, session_with, tmp_dir};

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

/// Run `cmd` with the next job thread refused. The command fails, and the one job it listed is
/// over, failed with the reason the command gave, and stays so when cancelled; the job as
/// `jobs.list` gives it.
fn refused(s: &mut Session, cmd: &str, params: Value) -> Value {
    let before = s.jobs.len();
    REFUSE_NEXT_SPAWN.set(true);
    let e = s.execute(cmd, params).expect_err("the job's thread was refused").to_string();
    assert!(!REFUSE_NEXT_SPAWN.get(), "{cmd} started its job's thread through spawn_job");
    let listed = s.execute("jobs.list", json!({})).unwrap();
    let new = &listed.as_array().unwrap()[before..];
    assert_eq!(new.len(), 1, "{cmd} listed one job: {listed}");
    let job = new[0].clone();
    assert_eq!(job["finished"], json!(true), "{job}");
    let why = job["result"]["error"].as_str().unwrap_or_else(|| panic!("the job failed: {job}"));
    assert!(e.contains(why), "{cmd} fails with the job's reason: {e} / {job}");
    // what the header reads
    assert!(s.jobs[before].progress.finished.load(Ordering::Relaxed), "{job}");
    // Cancel finds it over: it stays failed, with its reason
    let id = job["id"].as_u64().unwrap();
    s.execute("jobs.cancel", json!({"job": id})).unwrap();
    let after = s.jobs[before].to_json();
    assert_eq!(after["finished"], json!(true), "{after}");
    assert_eq!(after["result"]["error"], json!(why), "{after}");
    job
}

/// A dub pack (AutoCut's `dub.plan` and `dub.make`). Its thread is joined when waiting, so it
/// starts through `spawn_job_joinable`. Before the fix the refused job stayed running, and every
/// later pack was refused as "a dub pack job is running".
#[test]
fn a_dub_pack_whose_thread_is_refused_fails_and_frees_the_next() {
    for wait in [false, true] {
        let mut s = demo();
        let params = json!({"languages": ["es"], "to": 4.0, "wait": wait});
        refused(&mut s, "dub.plan", params.clone());
        REFUSE_NEXT_SPAWN.set(true);
        let e = s.execute("dub.plan", params).expect_err("refused again").to_string();
        assert!(!e.contains("is running"), "the failed pack does not block the next: {e}");
        REFUSE_NEXT_SPAWN.set(false);
    }
}

/// Text to speech, as every other job `narration::spawn` starts (voice and model downloads,
/// background transcription, and AutoCut's generation, dereverb, interpolation, upload and
/// publishing jobs).
#[test]
fn speech_synthesis_whose_thread_is_refused_fails() {
    let mut s = Session::default();
    refused(&mut s, "tts.render", json!({"text": "Never spoken.", "voice": "basic-male"}));
}

#[test]
fn a_proxy_job_whose_thread_is_refused_fails_and_attaches_nothing() {
    let root = tmp_dir("spawn-refused-proxies");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, 64, 36, 6);
    let (mut s, items, _) = session_with(&[&a]);
    refused(&mut s, "media.createProxies", json!({"items": [items[0].0]}));
    crate::proxies::poll(&mut s);
    assert!(s.media_jobs.is_empty(), "the job left the pending list");
    assert_eq!(s.project.item(items[0]).unwrap().as_media().unwrap().proxy, None, "nothing was attached");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_export_whose_thread_is_refused_fails() {
    let mut s = demo();
    let root = tmp_dir("spawn-refused-export");
    refused(&mut s, "file.exportMedia", json!({"path": root.join("out.mov").to_string_lossy(), "format": "mjpeg"}));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_preview_render_whose_thread_is_refused_fails() {
    let mut s = demo();
    let root = tmp_dir("spawn-refused-previews");
    s.previews.set_dir(Some(root.clone()));
    refused(&mut s, "sequence.renderInToOut", json!({}));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_audio_preview_render_whose_thread_is_refused_fails() {
    let mut s = demo();
    let root = tmp_dir("spawn-refused-audio-previews");
    s.previews.set_dir(Some(root.clone()));
    refused(&mut s, "sequence.renderAudio", json!({}));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_project_manager_job_whose_thread_is_refused_fails() {
    let mut s = demo();
    let root = tmp_dir("spawn-refused-project-manager");
    refused(&mut s, "file.projectManager", json!({"destination": root.join("Collected").to_string_lossy()}));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn scene_detection_whose_thread_is_refused_fails_and_applies_nothing() {
    let mut s = demo();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let undo = s.history.undo.len();
    refused(&mut s, "clip.sceneEditDetection", json!({}));
    crate::scene_detect::poll(&mut s);
    assert!(s.scene_jobs.is_empty(), "the job left the pending list");
    assert_eq!(s.history.undo.len(), undo, "nothing was applied");
}

#[test]
fn mask_tracking_whose_thread_is_refused_fails_and_writes_no_keyframe() {
    let mut s = demo();
    let it = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    s.set_playhead(it.start + Tick(it.duration.0 / 2));
    s.state.selection = vec![it.id];
    s.execute("masks.add", json!({"effect": "opacity", "shape": "ellipse"})).unwrap();
    let undo = s.history.undo.len();
    refused(&mut s, "masks.track", json!({"direction": "forward"}));
    crate::masks::poll(&mut s);
    assert!(s.mask_jobs.is_empty(), "the job left the pending list");
    assert_eq!(s.history.undo.len(), undo, "no keyframe was written");
}

/// AutoCut's outline jobs (Find the Sky here; Cut Out the Person and the object masks start theirs
/// the same way): the job fails and the mask it would have filled stops waiting for it.
#[test]
fn an_outline_job_whose_thread_is_refused_fails_and_leaves_the_pending_list() {
    let mut s = demo();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    refused(&mut s, "clip.findSky", json!({"clip": clip.0}));
    crate::masks::poll(&mut s);
    assert!(s.mask_jobs.is_empty(), "the job left the pending list");
}

/// AutoCut's explainer shots (`script.shots`), rendered through a stand-in RAEA.
#[cfg(unix)]
#[test]
fn explainer_shots_whose_thread_is_refused_fail() {
    let script = "# Why the sky is blue\n[shot: sunlight and a prism]\nSunlight looks white.\n\n[shot: the air]\nAir scatters blue light the most.\n";
    let mut b = crate::motion_graphics::tests::bench("spawn-refused-explainer-shots");
    b.s.execute("script.timeline", json!({"text": script, "estimate": true, "place": {"width": 128, "height": 72, "fps": 30}})).unwrap();
    let out = b.dir.join("renders");
    let params = json!({"source": b.source(), "output": out.to_string_lossy(), "exact": false});
    refused(&mut b.s, crate::explainer_shots::CMD, params);
    assert!(b.calls().iter().all(|c| !c.starts_with("render ")), "nothing was rendered: {:?}", b.calls());
}

/// Uses at least `frames` times 64 KiB of stack and returns how many frames it went down.
fn use_stack(frames: usize) -> usize {
    let frame = std::hint::black_box([0u8; 64 << 10]);
    let below = if frames <= 1 { 0 } else { use_stack(frames - 1) };
    // read after the call, so the frame stays on the stack while the ones below it run
    std::hint::black_box(&frame);
    below + 1
}

/// A job finishes with twice the stack std gives a thread. Without room for it the process ends
/// here, as the app would.
#[test]
fn a_job_has_room_for_a_deep_call_chain() {
    const FRAMES: usize = 64;
    let (done, result) = std::sync::mpsc::channel();
    crate::export_tools::spawn_thread("deep-job", move || {
        let _ = done.send(use_stack(FRAMES));
    })
    .unwrap();
    // (a job that panicked closes the channel, so this does not wait for ever)
    assert_eq!(result.recv(), Ok(FRAMES));
}
