//! The model of aiming a 360° clip's camera by hand on the Program monitor (View ▸ Aim 360°
//! Camera, `view.aim360`): which clip a drag turns ([`target`]), how the view follows the pointer
//! ([`Aim::view_at`]: the picture follows it, as in a 360° player), and the `clip.aim360` commands
//! that record the turn as the camera's yaw and pitch keyframes while the sequence plays
//! ([`Aim::sample`]: one drag, one undo step) and smooth them when the button is let go
//! ([`Aim::finish`]).
//!
//! Whether aiming is on is the Program monitor's view state (`MonitorView::aim360`); the drag
//! under way lives with the view between frames.

use filmcraft_engine::Session;
use filmcraft_geom::Vec2;
use filmcraft_project::ClipId;
use filmcraft_project::vr::REFRAME;
use serde_json::{Value, json};

/// The command that keys the camera.
pub const CMD: &str = "clip.aim360";
/// The narrowest and widest field of view a drag works with, degrees.
pub const FOV: (f64, f64) = (10.0, 170.0);

/// The 360° clip a drag aims, and its view under the playhead (degrees).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub clip: ClipId,
    pub yaw: f64,
    pub pitch: f64,
    pub fov: f64,
}

/// The topmost 360° clip seen through a camera under the playhead (on a track that shows, both
/// enabled), and its yaw, pitch and field of view there.
pub fn target(session: &Session) -> Option<Target> {
    let seq = session.active_sequence()?;
    let ph = session.playhead();
    seq.video_tracks.iter().rev().filter(|t| t.enabled).find_map(|t| {
        t.items.iter().find_map(|it| {
            let e = it.effect(REFRAME).filter(|e| e.enabled && it.enabled && it.range().contains(ph))?;
            let mt = it.effect_time_at(ph);
            let fin = |v: f64, or: f64| if v.is_finite() { v } else { or };
            Some(Target {
                clip: it.id,
                yaw: fin(e.f64_at("yaw", mt), 0.0),
                pitch: fin(e.f64_at("pitch", mt), 0.0),
                fov: fin(e.f64_at("fov", mt), 90.0).clamp(FOV.0, FOV.1),
            })
        })
    })
}

/// A drag under way: the clip, where it started (screen points) and the view then, and the
/// samples so far (`[playhead seconds, yaw, pitch]`).
#[derive(Clone, Debug, PartialEq)]
pub struct Aim {
    pub clip: ClipId,
    pub start: Vec2,
    pub yaw: f64,
    pub pitch: f64,
    pub fov: f64,
    pub samples: Vec<[f64; 3]>,
}

impl Aim {
    /// A drag starting at `start` on the picture of `target`.
    pub fn new(target: Target, start: Vec2) -> Self {
        Aim { clip: target.clip, start, yaw: target.yaw, pitch: target.pitch, fov: target.fov, samples: Vec::new() }
    }

    /// The view (yaw, pitch) with the pointer at `p` over a picture `width` points wide: the
    /// picture follows the pointer, a drag of the picture's width turning by the field of view;
    /// the pitch stays within straight up and straight down.
    pub fn view_at(&self, p: Vec2, width: f64) -> (f64, f64) {
        let deg = self.fov / width.max(1.0);
        let yaw = self.yaw - (p.x - self.start.x) * deg;
        let pitch = (self.pitch + (p.y - self.start.y) * deg).clamp(-90.0, 90.0);
        (yaw, pitch)
    }

    /// The pointer at `p` with the playhead at `now` (seconds): a sample, and the parameters of
    /// the `clip.aim360` that keys it (the first one begins the drag's undo step); None when the
    /// view has not moved since the last sample.
    pub fn sample(&mut self, p: Vec2, width: f64, now: f64) -> Option<Value> {
        let (yaw, pitch) = self.view_at(p, width);
        if !(yaw.is_finite() && pitch.is_finite()) {
            return None;
        }
        let moved = self.samples.last().is_none_or(|l| l[0] != now || (l[1] - yaw).abs() > 1e-3 || (l[2] - pitch).abs() > 1e-3);
        if !moved {
            return None;
        }
        self.samples.push([now, yaw, pitch]);
        let first = self.samples.len() == 1;
        Some(json!({"clip": self.clip.0, "samples": self.samples, "smooth": 0, "merge": true, "begin": first}))
    }

    /// The button let go: the parameters of the `clip.aim360` that smooths what was recorded
    /// (with more than two samples; None otherwise).
    pub fn finish(&self) -> Option<Value> {
        (self.samples.len() > 2).then(|| json!({"clip": self.clip.0, "samples": self.samples, "smooth": filmcraft_engine::aim360::SMOOTH, "merge": true}))
    }
}

/// Run `clip.aim360` with `params`: its error, for the status line.
pub fn run(session: &mut Session, params: Value) -> Result<(), String> {
    session.execute(CMD, params).map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The demo project's first clip's media as a 360° panorama, placed on V1 of a new sequence
    /// at the start; the playhead at one second. The clip seen through a camera.
    fn session_360() -> (Session, ClipId) {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let item = s.active_sequence().and_then(|q| q.video_tracks.first()?.items.first()).map(|it| it.item.0).unwrap();
        s.execute("media.vrProperties", json!({"items": [item], "projection": "equirectangular"})).unwrap();
        s.execute("file.newSequence", json!({"name": "aim", "width": 1920, "height": 1080, "fps": 24})).unwrap();
        s.execute("timeline.place", json!({"item": item, "track": "V1", "seconds": 0})).unwrap();
        let clip = s.active_sequence().and_then(|q| q.video_tracks.first()?.items.first()).map(|it| it.id).unwrap();
        s.execute("playhead.set", json!({"seconds": 1})).unwrap();
        (s, clip)
    }

    /// A field of view of 64° over a picture 1024 points wide: 1/16° a point, exact in binary.
    fn aim() -> Aim {
        Aim::new(Target { clip: ClipId(3), yaw: 10.0, pitch: 5.0, fov: 64.0 }, Vec2::new(512.0, 256.0))
    }

    const W: f64 = 1024.0;

    #[test]
    fn the_picture_follows_the_pointer() {
        let a = aim();
        assert_eq!(a.view_at(Vec2::new(512.0, 256.0), W), (10.0, 5.0), "where it started");
        // a quarter of the width to the left turns right by a quarter of the field of view
        assert_eq!(a.view_at(Vec2::new(256.0, 256.0), W), (26.0, 5.0));
        // down looks up, never past straight up or down
        assert_eq!(a.view_at(Vec2::new(512.0, 356.0), W), (10.0, 11.25));
        assert_eq!(a.view_at(Vec2::new(512.0, 1e9), W).1, 90.0);
        assert_eq!(a.view_at(Vec2::new(512.0, -1e9), W).1, -90.0);
        // a picture with no width turns as one a point wide, not by infinity
        assert_eq!(a.view_at(Vec2::new(513.0, 256.0), 0.0), (-54.0, 5.0));
    }

    #[test]
    fn samples_key_the_camera_and_the_release_smooths() {
        let mut a = aim();
        let p = a.sample(Vec2::new(384.0, 256.0), W, 2.0).unwrap();
        assert_eq!(p, json!({"clip": 3, "samples": [[2.0, 18.0, 5.0]], "smooth": 0, "merge": true, "begin": true}));
        assert_eq!(a.sample(Vec2::new(384.0, 256.0), W, 2.0), None, "the view has not moved");
        assert_eq!(a.finish(), None, "too few samples to smooth");
        let p = a.sample(Vec2::new(384.0, 256.0), W, 2.5).unwrap();
        assert_eq!(p["begin"], false, "one drag, one undo step");
        assert_eq!(p["samples"].as_array().map(Vec::len), Some(2));
        assert!(a.sample(Vec2::new(300.0, 256.0), W, 2.5).is_some());
        let f = a.finish().unwrap();
        assert_eq!((f["smooth"].as_f64(), f["merge"].as_bool(), f.get("begin")), (Some(filmcraft_engine::aim360::SMOOTH), Some(true), None));
        assert_eq!(f["samples"].as_array().map(Vec::len), Some(3));
        assert_eq!(a.sample(Vec2::new(f64::NAN, 256.0), W, 3.0), None, "a pointer that is not a number");
        assert_eq!(a.samples.len(), 3);
    }

    #[test]
    fn a_drag_turns_the_clip_under_the_playhead() {
        assert_eq!(target(&Session::default()), None, "no sequence");
        let (mut s, clip) = session_360();
        let t = target(&s).expect("the 360° clip");
        assert_eq!(t.clip, clip);
        assert!((FOV.0..=FOV.1).contains(&t.fov), "{t:?}");
        let mut a = Aim::new(t, Vec2::new(500.0, 300.0));
        let now = s.playhead().seconds();
        let p = a.sample(Vec2::new(250.0, 300.0), 1000.0, now).unwrap();
        run(&mut s, p).unwrap();
        let after = target(&s).unwrap();
        assert!((after.yaw - (t.yaw + t.fov / 4.0)).abs() < 1.5, "turned right by a quarter of the view: {t:?} → {after:?}");
        assert!((after.pitch - t.pitch).abs() < 1.5, "{after:?}");
        // the clip under the playhead only
        s.set_playhead(filmcraft_time::Tick(3600 * filmcraft_time::TICKS_PER_SECOND));
        assert_eq!(target(&s), None);
        let e = run(&mut s, json!({"clip": u64::MAX, "samples": [[0.0, 0.0, 0.0]]})).unwrap_err();
        assert!(!e.is_empty());
    }
}
