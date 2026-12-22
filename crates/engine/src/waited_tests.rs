//! Each command answers the same waited for on the session's thread and as a job of its own, and
//! leaves the same edit behind.

use std::sync::Arc;
use std::time::{Duration, Instant};

use filmcraft_media::DemoScene;

use super::*;
use crate::Session;
use crate::cutout::{Cut, PersonCutter, Pick};
use crate::media_test_util::{make_movie, session_with, tmp_dir};
use crate::vr360::tests_support::{demo_360, first_clip};

/// `id` started as a job, `jobs.list` asked for until it has the answer.
fn polled(s: &mut Session, id: &str, mut params: Value) -> Result<Value, String> {
    as_job(id, &mut params);
    assert_eq!(params["wait"], false);
    let start = s.execute(id, params).map_err(|e| e.to_string())?;
    let mut w = Waiter::new(id, start).unwrap_or_else(|v| panic!("{id} started no job: {v}"));
    let t0 = Instant::now();
    loop {
        let jobs = s.execute("jobs.list", json!({})).unwrap();
        let entry = jobs.as_array().unwrap().iter().find(|j| j["id"].as_u64() == Some(w.job())).unwrap().clone();
        if let Some(r) = w.see(&entry) {
            return r;
        }
        assert!(t0.elapsed() < Duration::from_secs(120), "{id}: {entry}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// `v` without what differs from run to run: times, and the folders files are in.
fn steady(v: &Value) -> Value {
    match v {
        Value::Object(o) => o
            .iter()
            .filter(|(k, _)| !["seconds", "etaSeconds", "renderFps", "render_fps", "status"].contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), steady(v)))
            .collect(),
        Value::Array(a) => a.iter().map(steady).collect(),
        Value::String(s) if s.contains(['/', '\\']) => json!(s.rsplit(['/', '\\']).next()),
        v => v.clone(),
    }
}

/// Runs `id` both ways, each on a session of its own from `make`: the same answer, the same edit.
pub(crate) fn both_ways(make: impl Fn() -> Session, id: &str, params: &Value) -> Value {
    let (mut a, mut b) = (make(), make());
    let mut p = params.clone();
    p["wait"] = json!(true);
    let waited = a.execute(id, p).unwrap_or_else(|e| panic!("{id}: {e}"));
    let answer = polled(&mut b, id, params.clone()).unwrap_or_else(|e| panic!("{id} as a job: {e}"));
    assert_eq!(steady(&answer), steady(&waited), "{id}");
    let edit = |s: &Session| steady(&serde_json::to_value(&*s.project).unwrap());
    assert!(edit(&a) == edit(&b), "{id}: another edit as a job");
    answer
}

/// Someone standing still, or no one.
struct Person(bool);

impl PersonCutter for Person {
    fn cut(&self, _: &[u8], w: usize, h: usize, _: Pick, _: Option<[f32; 4]>, points: usize) -> std::result::Result<Option<Cut>, String> {
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
        let turn = |i: usize| i as f32 / points as f32 * std::f32::consts::TAU;
        let outline = (0..points).map(|i| (cx + 30.0 * turn(i).sin(), cy - 40.0 * turn(i).cos())).collect();
        Ok(self.0.then_some(Cut { bbox: [cx - 30.0, cy - 40.0, 60.0, 80.0], outline }))
    }
}

/// A 2 s clip on V1, with `there` saying whether a person is in it.
fn walk(there: bool) -> Session {
    let movie = tmp_dir("waited-cutout").join("walk.mp4");
    make_movie(&movie, DemoScene::Aurora, 320, 180, 48);
    let (mut s, _, _) = session_with(&[&movie]);
    s.cutouts.cutter = Some(Arc::new(Person(there)));
    s
}

fn clip_of(s: &Session) -> u64 {
    s.active_sequence().unwrap().video_tracks[0].items[0].id.0
}

#[test]
fn the_360_analyses_answer_the_same_as_jobs() {
    let clip = first_clip(&demo_360()).0.0;
    let r = both_ways(demo_360, "clip.stabilize360", &json!({"clips": [clip], "mode": "smooth"}));
    assert_eq!(r["result"]["clips"][0]["clip"], json!(clip), "{r}");
    let r = both_ways(demo_360, "clip.follow360", &json!({"clip": clip, "target": "box", "box": [0.45, 0.45, 0.1, 0.1]}));
    assert!(r["result"]["clips"].is_array(), "{r}");
    let r = both_ways(demo_360, "clip.hyperlapse360", &json!({"clips": [clip], "speed": 400.0, "mode": "strong"}));
    assert!(r["stabilize"]["result"]["clips"].is_array(), "{r}");
}

#[test]
fn a_cut_out_answers_the_same_as_a_job() {
    let clip = clip_of(&walk(true));
    let r = both_ways(|| walk(true), "clip.cutOut", &json!({"clip": clip}));
    assert!(r["outlines"].as_u64().is_some_and(|n| n > 5), "{r}");
    // no one there: the reason, as a failure
    let e = polled(&mut walk(false), "clip.cutOut", json!({"clip": clip})).unwrap_err();
    assert!(e.contains("no one to cut out"), "{e}");
}

#[test]
fn tracking_answers_the_same_as_a_job() {
    let clip = clip_of(&walk(true));
    let area = json!([0.4, 0.4, 0.2, 0.2]);
    for (id, extra) in [
        ("track.create", json!({})),
        ("track.label", json!({"text": "Hi", "style": "callout"})),
        ("track.blurObject", json!({})),
        ("track.spotlight", json!({})),
    ] {
        let mut p = extra;
        p["clip"] = json!(clip);
        p["box"] = area.clone();
        let r = both_ways(|| walk(true), id, &p);
        assert!(r["track"].is_object(), "{id}: {r}");
        assert_eq!(r["track"]["made"].is_null(), id == "track.create", "{id}: {r}");
    }
    let tracked = || {
        let mut s = walk(true);
        s.execute("track.create", json!({"clip": clip, "box": area, "wait": true})).unwrap();
        s
    };
    let id = tracked().project.motion_tracks.keys().next().unwrap().0;
    let r = both_ways(tracked, "track.refine", &json!({"track": id, "box": [0.42, 0.4, 0.2, 0.2], "at": 0.5}));
    assert!(r["track"].is_object(), "{r}");
}

#[test]
fn a_stopped_job_is_a_failure() {
    let mut s = demo_360();
    let clip = first_clip(&s).0.0;
    let mut p = json!({"clips": [clip]});
    as_job("clip.stabilize360", &mut p);
    let before = serde_json::to_value(s.active_sequence()).unwrap();
    let mut w = Waiter::new("clip.stabilize360", s.execute("clip.stabilize360", p).unwrap()).unwrap();
    s.execute("jobs.cancel", json!({"job": w.job()})).unwrap();
    let r = loop {
        let jobs = s.execute("jobs.list", json!({})).unwrap();
        if let Some(r) = jobs.as_array().unwrap().iter().find(|j| j["id"].as_u64() == Some(w.job())).and_then(|j| w.see(j)) {
            break r;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(r.unwrap_err().contains("nothing was changed"));
    assert!(serde_json::to_value(s.active_sequence()).unwrap() == before);
}

#[test]
fn a_waiter_reads_what_the_job_made_when_it_is_there() {
    let done = |more: Value| {
        let mut e = json!({"id": 7, "finished": true, "result": {"frames": 3}});
        e.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        e
    };
    let waiter = |id: &str, start: Value| Waiter::new(id, start).unwrap_or_else(|v| panic!("{v}"));
    // running, then finished between applying the jobs and listing them, then there
    let mut w = waiter("media.upscale", json!({"job": 7, "items": [], "outcome": null}));
    assert!(w.see(&json!({"id": 7, "finished": false, "result": null})).is_none());
    assert!(w.see(&done(json!({}))).is_none());
    assert_eq!(w.see(&done(json!({"upscale": {"made": [1]}}))).unwrap().unwrap(), json!({"job": 7, "items": [], "outcome": {"made": [1]}}));
    // the job ended well, but what it made could not be put into the project
    assert_eq!(w.see(&done(json!({"upscale": {"error": "the item is gone"}}))).unwrap(), Err("media.upscale: the item is gone".into()));
    assert_eq!(w.see(&json!({"finished": true, "result": {"error": "no disk"}})).unwrap(), Err("media.upscale: no disk".into()));
    // it never says: not forever; a download that is still importing is given its time
    let e = std::iter::repeat_with(|| w.see(&done(json!({})))).take(1000).flatten().next().unwrap().unwrap_err();
    assert!(e.contains("without saying what it made"), "{e}");
    let mut w = waiter("insta360.download", json!({"job": 7}));
    assert!((0..1000).rev().all(|n| w.see(&done(json!({"insta360": {"importing": n}}))).is_none()));
    // no job: the answer is the answer
    assert_eq!(Waiter::new("media.upscale", json!({"off": [3]})).err(), Some(json!({"off": [3]})));
    assert_eq!(Waiter::new("file.exportMedia", json!({"job": 1})).err(), Some(json!({"job": 1})));
}

#[test]
fn every_shape_is_a_command_that_waits() {
    for s in SHAPES {
        let c = crate::find_command(s.command).unwrap_or_else(|| panic!("no command {}", s.command));
        assert!(c.params.contains("\"wait\""), "{} takes no `wait`", s.command);
    }
}
