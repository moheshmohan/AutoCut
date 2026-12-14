//! The Program monitor's Track tool's model (CapCut-style motion tracking): the clip it tracks,
//! the box drawn, the method, the tracking job it follows and the track it shows, and the
//! commands its buttons run (`track.create`, `jobs.cancel`, `track.add`, `track.attach`).
//!
//! The Track Object button opens the tool on the clip to track ([`toggle`]: the first selected
//! video clip with a picture, else the top-most one under the playhead). A drag on the picture
//! draws the box around the object ([`drag_box`]; shares of the sequence frame). Track backward,
//! both ways or forward run `track.create` ([`create_params`], [`run`]) as a background job,
//! which [`poll`] follows until the track it made is shown. The track's path and the object at the
//! playhead are placed on the screen by [`path_on_screen`] and [`object_on_screen`]; the Attach
//! menu ([`attach_menu`]) adds what follows it: a text callout, the selected clip as a sticker, a
//! blur, a mosaic, a spotlight (`track.add`), an effect's point or a mask (`track.attach`).
//!
//! The tool's state is UI state (`UiState::track_tool`) under the same serde names as before the
//! model/view split.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use filmcraft_engine::Session;
use filmcraft_geom::{Affine, Vec2};
use filmcraft_project::{ClipId, ItemKind, MotionTrack, MotionTrackId, ParamKind, TrackItem, TrackKind, TrackingMethod};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The command that tracks the box.
pub const CREATE: &str = "track.create";
/// The tracking methods, as `track.create` takes them: the whole subject, or points on it (which
/// also follow its turn).
pub const METHODS: [&str; 2] = ["subject", "points"];
/// The directions to track in from the playhead, as `track.create` takes them.
pub const DIRECTIONS: [&str; 3] = ["backward", "both", "forward"];
/// The smallest box the tool takes, a share of the frame each way.
pub const MIN_BOX: f64 = 0.004;

/// The Track tool on the Program monitor: the clip it tracks, the box drawn (shares of the
/// sequence frame: x, y, w, h), the method (`subject` or `points`), the tracking job running and
/// the track shown (its path, and what Attach attaches to).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrackToolState {
    pub clip: u64,
    pub rect: Option<[f64; 4]>,
    pub method: String,
    pub job: Option<u64>,
    pub track: Option<u64>,
}

/// Whether the clip shows a picture to track.
pub fn trackable(session: &Session, it: &TrackItem) -> bool {
    match session.project.item(it.item).map(|i| &i.kind) {
        Some(ItemKind::Media(m)) => m.info.has_video(),
        Some(ItemKind::Subclip { .. }) => session.project.resolve_media(it.item).is_some_and(|(_, m, _)| m.info.has_video()),
        _ => false,
    }
}

/// The clip the tool tracks: the first selected video clip with a picture, else the topmost one
/// under the playhead.
pub fn pick_clip(session: &Session) -> Option<ClipId> {
    let q = session.active_sequence()?;
    let ph = session.playhead();
    let selected = session
        .state
        .selection
        .iter()
        .filter_map(|c| q.find_item(*c))
        .find(|(t, it)| q.track(*t).is_some_and(|t| t.kind == TrackKind::Video) && trackable(session, it));
    if let Some((_, it)) = selected {
        return Some(it.id);
    }
    q.video_tracks.iter().rev().filter_map(|t| t.item_at(ph)).find(|it| trackable(session, it)).map(|it| it.id)
}

/// The Track Object button: close the tool, or open it (`Ok(true)`) on the clip to track, showing
/// the clip's newest track. Opened, the view turns the Comment tool off: both tools own the
/// picture.
pub fn toggle(session: &Session, tool: &mut Option<TrackToolState>) -> Result<bool, String> {
    if tool.take().is_some() {
        return Ok(false);
    }
    let clip = pick_clip(session).ok_or_else(|| tl!("Select a video clip to track").to_string())?;
    let track = session.project.motion_tracks.values().filter(|t| t.clip == clip).map(|t| t.id.0).max();
    *tool = Some(TrackToolState { clip: clip.0, rect: None, method: METHODS[0].into(), job: None, track });
    Ok(true)
}

/// The clip the tool tracks, as it is now in the active sequence (None: it is gone, and the tool
/// closes).
pub fn clip(session: &Session, st: &TrackToolState) -> Option<TrackItem> {
    session.active_sequence().and_then(|q| q.find_item(ClipId(st.clip))).map(|(_, i)| i.clone())
}

/// Whether the playhead `at` is over the clip (it tracks from there).
pub fn over_clip(it: &TrackItem, at: Tick) -> bool {
    at >= it.start && at < it.end()
}

/// How far the tracking job on `clip` is (0..1), for the bar along the clip in the timeline; None
/// while no job tracks it.
pub fn clip_progress(session: &Session, clip: ClipId) -> Option<f32> {
    let jobs = session.motion_tracks.jobs_on(clip);
    let job = jobs.first().and_then(|id| session.jobs.iter().find(|j| j.id == *id))?;
    Some(job.progress.fraction().clamp(0.0, 1.0))
}

/// "Tracking… n%" for a job `f` (0..1) of the way.
pub fn tracking_label(f: f32) -> String {
    tlf!("Tracking… {n}%", n = format!("{:.0}", f * 100.0))
}

/// How far the tool's tracking job is (0..1), while it is listed.
pub fn running(session: &Session, st: &TrackToolState) -> Option<f32> {
    st.job.and_then(|j| session.jobs.iter().find(|x| x.id == j)).map(|j| j.progress.fraction())
}

/// Whether the track buttons can track: a box is drawn and no job is running.
pub fn can_track(st: &TrackToolState, running: Option<f32>) -> bool {
    st.rect.is_some() && running.is_none()
}

/// Follow the tool's tracking job: once it has finished, show the track it made (the box goes),
/// or return its error for the status line; a job that is gone is forgotten.
pub fn poll(session: &Session, st: &mut TrackToolState) -> Option<String> {
    let job = st.job?;
    let running = session.jobs.iter().find(|j| j.id == job).is_some_and(|j| !j.progress.finished.load(Ordering::Relaxed));
    if !running && let Some(o) = filmcraft_engine::motion_track::outcome_json(session, job) {
        st.job = None;
        match (o.get("id").and_then(Value::as_u64), o.get("error").and_then(Value::as_str)) {
            (Some(id), _) => {
                st.track = Some(id);
                st.rect = None;
            }
            (None, Some(e)) => return Some(e.to_string()),
            _ => {}
        }
    } else if !running && session.jobs.iter().all(|j| j.id != job) {
        st.job = None;
    }
    None
}

/// Pick the tracking method (one of [`METHODS`]; anything else is left alone).
pub fn choose_method(st: &mut TrackToolState, method: &str) {
    if METHODS.contains(&method) {
        st.method = method.into();
    }
}

fn frame_size(frame: (u32, u32)) -> (f64, f64) {
    (f64::from(frame.0.max(1)), f64::from(frame.1.max(1)))
}

/// The box a drag from `a` to `b` (screen points) draws: `[x, y, w, h]` in shares of the `frame`,
/// inside it; None while it is under [`MIN_BOX`] either way. `to_screen` places the frame's pixels
/// on the screen.
pub fn drag_box(to_screen: &Affine, frame: (u32, u32), a: Vec2, b: Vec2) -> Option<[f64; 4]> {
    let inv = to_screen.inverse()?;
    let (fw, fh) = frame_size(frame);
    let (pa, pb) = (inv.apply(a), inv.apply(b));
    let (x0, x1) = ((pa.x.min(pb.x) / fw).clamp(0.0, 1.0), (pa.x.max(pb.x) / fw).clamp(0.0, 1.0));
    let (y0, y1) = ((pa.y.min(pb.y) / fh).clamp(0.0, 1.0), (pa.y.max(pb.y) / fh).clamp(0.0, 1.0));
    (x1 - x0 > MIN_BOX && y1 - y0 > MIN_BOX).then_some([x0, y0, x1 - x0, y1 - y0])
}

/// A box `[x, y, w, h]` (shares of the `frame`) on the screen: two opposite corners.
pub fn box_corners(to_screen: &Affine, frame: (u32, u32), r: [f64; 4]) -> (Vec2, Vec2) {
    let (fw, fh) = frame_size(frame);
    let [x, y, w, h] = r;
    (to_screen.apply(Vec2::new(x * fw, y * fh)), to_screen.apply(Vec2::new((x + w) * fw, (y + h) * fh)))
}

/// The track the tool shows; one deleted since is forgotten.
pub fn shown_track(session: &Session, st: &mut TrackToolState) -> Option<Arc<MotionTrack>> {
    let track = st.track.and_then(|id| session.project.motion_tracks.get(&MotionTrackId(id)).cloned());
    if st.track.is_some() && track.is_none() {
        st.track = None;
    }
    track
}

/// A track's path on the screen: each point, and whether the object was lost there.
pub fn path_on_screen(session: &Session, t: &MotionTrack, to_screen: &Affine) -> Vec<(Vec2, bool)> {
    filmcraft_engine::motion_track::shown_path(&session.project, t).iter().map(|(_, o)| (to_screen.apply(o.pos), o.lost)).collect()
}

/// The tracked object at one time, on the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ObjectOnScreen {
    /// Its box, turned with it: four corners.
    pub corners: [Vec2; 4],
    pub centre: Vec2,
    /// The object was lost there.
    pub lost: bool,
}

/// The object track `t` follows at time `at`, on the screen (None outside its clip).
pub fn object_on_screen(session: &Session, t: &MotionTrack, at: Tick, to_screen: &Affine) -> Option<ObjectOnScreen> {
    let o = filmcraft_engine::motion_track::shown_at(&session.project, t, at)?;
    let half = o.size * 0.5;
    let turn = Affine::translate(o.pos.x, o.pos.y).then_apply(&Affine::rotate_deg(o.rot));
    let corners = [Vec2::new(-half.x, -half.y), Vec2::new(half.x, -half.y), Vec2::new(half.x, half.y), Vec2::new(-half.x, half.y)]
        .map(|v| to_screen.apply(turn.apply(v)));
    Some(ObjectOnScreen { corners, centre: to_screen.apply(o.pos), lost: o.lost })
}

/// The parameters of `track.create` for the box drawn, from the playhead `at`, in `direction` (one
/// of [`DIRECTIONS`]); None without a box.
pub fn create_params(st: &TrackToolState, at: Tick, direction: &str) -> Option<Value> {
    let b = st.rect?;
    Some(json!({"clip": st.clip, "box": b, "space": "frame", "at": at.seconds(), "direction": direction, "method": st.method}))
}

/// The parameters of `jobs.cancel` for the tool's job, while it has one.
pub fn cancel_params(st: &TrackToolState) -> Option<Value> {
    st.job.map(|j| json!({"job": j}))
}

/// Run one of the tool's commands; `track.create` starts the job the tool follows. The status line
/// to show (empty when it ran).
pub fn run(session: &mut Session, st: &mut TrackToolState, cmd: &str, params: Value) -> String {
    match session.execute(cmd, params) {
        Ok(v) => {
            if cmd == CREATE {
                st.job = v.get("job").and_then(Value::as_u64);
            }
            String::new()
        }
        Err(e) => e.to_string(),
    }
}

/// The clip's tracks (id, name), to show and attach to.
pub fn tracks_of(session: &Session, clip: ClipId) -> Vec<(u64, String)> {
    session.project.motion_tracks.values().filter(|t| t.clip == clip).map(|t| (t.id.0, t.name.clone())).collect()
}

/// The name on the shown track's menu button (cut to 28 characters), or "Motion track".
pub fn shown_name(st: &TrackToolState, tracks: &[(u64, String)]) -> String {
    st.track.and_then(|id| tracks.iter().find(|t| t.0 == id)).map_or_else(|| tl!("Motion track").to_string(), |t| short(&t.1, 28))
}

/// At most `n` characters of `s` (an ellipsis when cut).
pub fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n.saturating_sub(1)).collect::<String>()) }
}

/// What the Attach menu attaches to a track.
#[derive(Clone, Debug, PartialEq)]
pub enum Attach {
    /// A text callout (`track.add`).
    Text,
    /// The clip selected on another video track, as a sticker (`track.attach`).
    Sticker(ClipId),
    Blur,
    Mosaic,
    Spotlight,
    /// An effect's animatable point (effect, parameter id; `track.attach`).
    Point(usize, String),
    /// An effect's mask (effect, mask; `track.attach`).
    Mask(usize, usize),
}

/// The Attach menu of a track on its clip.
#[derive(Clone, Debug, PartialEq)]
pub struct AttachMenu {
    pub track: u64,
    pub clip: ClipId,
    /// How a sticker or a mask follows: position and scale, and rotation for a points track.
    pub follow: &'static str,
    /// The clip selected on another video track (the sticker), if any.
    pub sticker: Option<ClipId>,
    /// The clip's effects' animatable points: (effect, parameter id, label).
    pub points: Vec<(usize, String, String)>,
    /// The clip's effects' masks: (effect, mask, name).
    pub masks: Vec<(usize, usize, String)>,
}

/// How a sticker or a mask follows a track made with `method`.
pub fn follow_for(method: TrackingMethod) -> &'static str {
    if method == TrackingMethod::Points { "positionScaleRotation" } else { "positionScale" }
}

/// The Attach menu of track `t` on its clip `it`.
pub fn attach_menu(session: &Session, t: &MotionTrack, it: &TrackItem) -> AttachMenu {
    // a clip selected on another video track: the sticker
    let sticker = session.active_sequence().and_then(|q| {
        session
            .state
            .selection
            .iter()
            .copied()
            .filter(|c| *c != it.id)
            .find(|c| q.find_item(*c).and_then(|(tr, _)| q.track(tr)).is_some_and(|tr| tr.kind == TrackKind::Video))
    });
    let points = it
        .effects
        .iter()
        .enumerate()
        .filter(|(_, e)| !matches!(e.effect.as_str(), "motion" | "transform") && !filmcraft_project::graphic::is_layer(e))
        .flat_map(|(i, e)| {
            let name = e.def().map_or(e.effect.as_str(), |d| d.name).to_string();
            e.def()
                .map(|d| {
                    d.params
                        .iter()
                        .filter(|p| p.kind == ParamKind::Point && p.animatable)
                        .map(|p| (i, p.id.to_string(), format!("{}: {}", crate::i18n::t(&name), crate::i18n::t(p.label))))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .collect();
    let masks = it.effects.iter().enumerate().flat_map(|(i, e)| e.masks.iter().enumerate().map(move |(k, m)| (i, k, m.name.clone()))).collect();
    AttachMenu { track: t.id.0, clip: it.id, follow: follow_for(t.method), sticker, points, masks }
}

impl AttachMenu {
    /// The command that attaches `what`: its id and parameters.
    pub fn command(&self, what: &Attach) -> (&'static str, Value) {
        let (track, clip, follow) = (self.track, self.clip.0, self.follow);
        match what {
            Attach::Text => ("track.add", json!({"track": track, "what": "label", "text": tl!("Label")})),
            Attach::Sticker(c) => ("track.attach", json!({"track": track, "target": {"clip": c.0}, "follow": follow, "offset": "keep"})),
            Attach::Blur => ("track.add", json!({"track": track, "what": "blur"})),
            Attach::Mosaic => ("track.add", json!({"track": track, "what": "mosaic"})),
            Attach::Spotlight => ("track.add", json!({"track": track, "what": "spotlight"})),
            Attach::Point(e, p) => ("track.attach", json!({"track": track, "target": {"clip": clip, "effect": e, "param": p}})),
            Attach::Mask(e, k) => ("track.attach", json!({"track": track, "target": {"clip": clip, "effect": e, "mask": k}, "follow": follow})),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo() -> Session {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        s
    }

    /// The first clip of V1 in the demo sequence: (id, start, duration).
    fn first_clip(s: &mut Session) -> (u64, i64, i64) {
        let inspect = s.execute("sequence.inspect", json!({})).unwrap();
        let c = &inspect["video"][0]["items"][0];
        (c["clip"].as_u64().unwrap(), c["start"].as_i64().unwrap(), c["duration"].as_i64().unwrap())
    }

    #[test]
    fn the_tool_opens_on_the_selected_clip_or_the_one_under_the_playhead() {
        let mut tool = None;
        let e = toggle(&Session::default(), &mut tool).unwrap_err();
        assert!(e.contains("Select a video clip"), "{e}");
        assert!(tool.is_none());
        let mut s = demo();
        let (id, start, dur) = first_clip(&mut s);
        s.set_playhead(Tick(start + dur / 3));
        s.execute("timeline.select", json!({"clips": [id]})).unwrap();
        assert_eq!(pick_clip(&s), Some(ClipId(id)));
        assert_eq!(toggle(&s, &mut tool), Ok(true));
        assert_eq!(tool, Some(TrackToolState { clip: id, rect: None, method: "subject".into(), job: None, track: None }));
        assert_eq!(toggle(&s, &mut tool), Ok(false), "the button closes it");
        assert!(tool.is_none());
        // nothing selected: the picture under the playhead
        s.state.selection.clear();
        assert!(pick_clip(&s).is_some());
        let it = clip(&s, &TrackToolState { clip: id, ..Default::default() }).unwrap();
        assert!(trackable(&s, &it));
        assert!(over_clip(&it, Tick(start)) && !over_clip(&it, it.end()));
        assert!(clip(&s, &TrackToolState { clip: u64::MAX, ..Default::default() }).is_none(), "a clip that is gone");
    }

    #[test]
    fn a_drag_draws_a_box_in_shares_of_the_frame() {
        // a 1000 × 500 frame drawn at twice its size from (10, 20)
        let m = Affine::translate(10.0, 20.0).then_apply(&Affine::scale(2.0, 2.0));
        let frame = (1000, 500);
        let b = drag_box(&m, frame, Vec2::new(810.0, 520.0), Vec2::new(410.0, 220.0)).unwrap();
        let close = |a: [f64; 4], b: [f64; 4]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9);
        assert!(close(b, [0.2, 0.2, 0.2, 0.3]), "{b:?}");
        let (p, q) = box_corners(&m, frame, b);
        assert!((p.x - 410.0).abs() < 1e-6 && (p.y - 220.0).abs() < 1e-6 && (q.x - 810.0).abs() < 1e-6 && (q.y - 520.0).abs() < 1e-6, "{p:?} {q:?}");
        // kept inside the frame
        let b = drag_box(&m, frame, Vec2::new(-500.0, -500.0), Vec2::new(5000.0, 5000.0)).unwrap();
        assert!(close(b, [0.0, 0.0, 1.0, 1.0]), "{b:?}");
        // too small, or no picture to draw on
        assert_eq!(drag_box(&m, frame, Vec2::new(100.0, 100.0), Vec2::new(103.0, 300.0)), None);
        assert_eq!(drag_box(&Affine::scale(0.0, 1.0), frame, Vec2::ZERO, Vec2::new(500.0, 500.0)), None);
        assert_eq!(drag_box(&m, frame, Vec2::new(f64::NAN, 0.0), Vec2::new(500.0, 500.0)), None);
        assert!(drag_box(&m, (0, 0), Vec2::new(10.0, 20.0), Vec2::new(12.0, 22.0)).is_some(), "a frame with no size");
    }

    #[test]
    fn the_track_buttons_send_the_box_and_the_method() {
        let mut st = TrackToolState { clip: 4, method: "subject".into(), ..Default::default() };
        assert_eq!(create_params(&st, Tick::ZERO, "both"), None, "no box yet");
        assert!(!can_track(&st, None));
        st.rect = Some([0.1, 0.2, 0.3, 0.4]);
        choose_method(&mut st, "points");
        choose_method(&mut st, "sideways");
        assert_eq!(st.method, "points");
        assert!(can_track(&st, None) && !can_track(&st, Some(0.5)));
        let p = create_params(&st, Tick(filmcraft_time::TICKS_PER_SECOND * 2), "forward").unwrap();
        assert_eq!(p, json!({"clip": 4, "box": [0.1, 0.2, 0.3, 0.4], "space": "frame", "at": 2.0, "direction": "forward", "method": "points"}));
        assert_eq!(cancel_params(&st), None);
        st.job = Some(9);
        assert_eq!(cancel_params(&st), Some(json!({"job": 9})));
    }

    #[test]
    fn a_job_that_is_gone_is_forgotten_and_a_refused_command_says_why() {
        let mut s = demo();
        let mut st = TrackToolState { clip: 1, job: Some(123_456), track: Some(77), ..Default::default() };
        assert_eq!(running(&s, &st), None);
        assert_eq!(poll(&s, &mut st), None);
        assert_eq!(st.job, None, "no such job");
        assert_eq!(shown_track(&s, &mut st), None);
        assert_eq!(st.track, None, "a deleted track is forgotten");
        assert_eq!(poll(&s, &mut st), None, "nothing to follow");
        let status = run(&mut s, &mut st, "track.add", json!({"track": 999_999, "what": "blur"}));
        assert!(!status.is_empty());
        assert_eq!(st.job, None);
        assert_eq!(clip_progress(&s, ClipId(1)), None);
        assert!(tracks_of(&s, ClipId(1)).is_empty());
    }

    #[test]
    fn the_shown_track_and_the_progress_have_their_labels() {
        let tracks = vec![(3, "Car".to_string()), (5, "A very long name for a motion track here".to_string())];
        let mut st = TrackToolState::default();
        assert_eq!(shown_name(&st, &tracks), "Motion track");
        st.track = Some(3);
        assert_eq!(shown_name(&st, &tracks), "Car");
        st.track = Some(5);
        assert_eq!(shown_name(&st, &tracks), "A very long name for a moti…");
        st.track = Some(4);
        assert_eq!(shown_name(&st, &tracks), "Motion track");
        assert_eq!(tracking_label(0.426), "Tracking… 43%");
        assert_eq!(tracking_label(0.0), "Tracking… 0%");
        assert_eq!(short("abc", 3), "abc");
        assert_eq!(short("abcd", 3), "ab…");
    }

    #[test]
    fn attach_runs_the_command_for_what_follows() {
        let menu = AttachMenu {
            track: 7,
            clip: ClipId(2),
            follow: follow_for(TrackingMethod::Points),
            sticker: Some(ClipId(9)),
            points: vec![(1, "center".into(), "Spotlight: Center".into())],
            masks: vec![(0, 1, "Mask (2)".into())],
        };
        assert_eq!(menu.follow, "positionScaleRotation");
        assert_eq!(follow_for(TrackingMethod::Subject), "positionScale");
        assert_eq!(menu.command(&Attach::Text), ("track.add", json!({"track": 7, "what": "label", "text": "Label"})));
        assert_eq!(
            menu.command(&Attach::Sticker(ClipId(9))),
            ("track.attach", json!({"track": 7, "target": {"clip": 9}, "follow": "positionScaleRotation", "offset": "keep"}))
        );
        for (what, name) in [(Attach::Blur, "blur"), (Attach::Mosaic, "mosaic"), (Attach::Spotlight, "spotlight")] {
            assert_eq!(menu.command(&what), ("track.add", json!({"track": 7, "what": name})));
        }
        assert_eq!(
            menu.command(&Attach::Point(1, "center".into())),
            ("track.attach", json!({"track": 7, "target": {"clip": 2, "effect": 1, "param": "center"}}))
        );
        assert_eq!(
            menu.command(&Attach::Mask(0, 1)),
            ("track.attach", json!({"track": 7, "target": {"clip": 2, "effect": 0, "mask": 1}, "follow": "positionScaleRotation"}))
        );
    }

    #[test]
    fn the_state_keeps_its_serde_names() {
        let st = TrackToolState { clip: 1, rect: Some([0.0, 0.5, 0.25, 0.25]), method: "points".into(), job: Some(2), track: None };
        assert_eq!(serde_json::to_value(&st).unwrap(), json!({"clip": 1, "rect": [0.0, 0.5, 0.25, 0.25], "method": "points", "job": 2, "track": null}));
        let back: TrackToolState = serde_json::from_value(json!({"clip": 3})).unwrap();
        assert_eq!(back, TrackToolState { clip: 3, ..Default::default() });
    }
}
