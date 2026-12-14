//! The Program monitor's Comment tool's model (PX8): the review comment being written (what it
//! points at and its text), the open comments it marks, and `review.comment`, which saves one to
//! the review inbox beside the saved project (`build/review/inbox.jsonl`; agents read it with
//! `review.inbox`, `review.look` and `review.done`).
//!
//! The Comment on Frame button turns the tool on ([`toggle`]; the project must be saved: the
//! inbox lives beside it). With it on, a click on the picture points at a spot and a drag draws a
//! box ([`to_frame`], [`drag_area`], [`point_at`]); the clip under it ([`picture_clip_at`]) and the
//! playhead's frame go with the comment. [`save`] runs `review.comment` with author "user" and
//! leaves the tool ready for the next one. Moving to another frame drops the box, the text stays
//! ([`keep_to_frame`]); Escape drops the box and the text, or closes the tool when there are none
//! ([`escape`]). Previous and Next move the playhead to the open comments before and after it
//! ([`neighbours`], [`seek`]). The open comments are read every few seconds ([`refresh`]) and
//! marked on the scrub bar ([`scrub_places`]) and on their own frame ([`on_frame`]).
//!
//! The tool's state is UI state (`UiState::review_tool`, `UiState::review_marks`) under the same
//! serde names as before the model/view split, so `ui.set` and `ui.inspect` read and write what
//! they did.

use filmcraft_engine::Session;
use filmcraft_geom::{Affine, Vec2};
use filmcraft_project::{ClipId, ItemKind};
use filmcraft_time::{FrameRate, Tick};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// How often the open comments are read again, seconds of the UI clock.
pub const READ_EVERY: f64 = 3.0;
/// Most comments marked.
pub const MAX_MARKS: usize = 500;
/// The smallest box a drag draws, sequence pixels (either way); less is no box yet.
pub const MIN_BOX: f64 = 2.0;

/// The Comment tool on the Program monitor: what the comment being written points at (a box drawn
/// on the picture, or a point clicked, in sequence pixels `[x, y, w, h]`; the clip under it; the
/// playhead when it was drawn) and its text. `review.comment` saves it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewToolState {
    #[serde(rename = "box")]
    pub area: Option<[f64; 4]>,
    pub clip: Option<u64>,
    /// Ticks.
    pub time: Option<i64>,
    pub text: String,
    /// The text field takes the keyboard on the next frame (after a box is drawn).
    #[serde(skip)]
    pub focus: bool,
}

/// One open review comment marked on the Program monitor.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewMark {
    pub id: String,
    pub sequence: u64,
    /// Ticks.
    pub time: i64,
    #[serde(rename = "box")]
    pub area: Option<[f64; 4]>,
    pub text: String,
}

/// The open review comments of the saved project's inbox, read every few seconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewMarks {
    pub comments: Vec<ReviewMark>,
    /// When they were read (the UI clock, seconds).
    #[serde(skip)]
    pub read_at: Option<f64>,
}

/// The Comment on Frame button: turn the tool off, or on (`Ok(true)`). It needs an open sequence
/// and a saved project. Turned on, the marks are read again at once; the view then stops playback
/// and closes the Track tool (both tools own the picture).
pub fn toggle(session: &Session, tool: &mut Option<ReviewToolState>, marks: &mut ReviewMarks) -> Result<bool, String> {
    if tool.take().is_some() {
        return Ok(false);
    }
    if session.active_sequence().is_none() {
        return Err(tl!("Open a sequence to comment on").to_string());
    }
    if filmcraft_engine::review::inbox_path(session).is_none() {
        return Err(tl!("Save the project first: review comments are kept in its build folder").to_string());
    }
    *tool = Some(ReviewToolState::default());
    marks.read_at = None;
    Ok(true)
}

/// Read the open comments again when they are older than [`READ_EVERY`] (or were never read).
/// `now` is the UI clock, seconds.
pub fn refresh(session: &Session, marks: &mut ReviewMarks, now: f64) {
    if marks.read_at.is_some_and(|t| now >= t && now - t < READ_EVERY) {
        return;
    }
    marks.read_at = Some(now);
    marks.comments = filmcraft_engine::review::open_comments(session)
        .into_iter()
        .take(MAX_MARKS)
        .map(|c| ReviewMark { id: c.id, sequence: c.sequence, time: c.time, area: c.area, text: c.text })
        .collect();
}

/// The open comments of the active sequence, by time.
pub fn marks(session: &Session, marks: &ReviewMarks) -> Vec<ReviewMark> {
    let Some(seq) = session.state.active_sequence else { return Vec::new() };
    let mut v: Vec<ReviewMark> = marks.comments.iter().filter(|m| m.sequence == seq.0).cloned().collect();
    v.sort_by_key(|m| m.time);
    v
}

/// The open comments on the frame at `playhead`.
pub fn on_frame(session: &Session, all: &ReviewMarks, rate: FrameRate, playhead: Tick) -> Vec<ReviewMark> {
    marks(session, all).into_iter().filter(|c| rate.frame_at(Tick(c.time)) == rate.frame_at(playhead)).collect()
}

/// The open comments a scrub bar showing `shown` marks, each with its place across the bar (0..1).
pub fn scrub_places(session: &Session, all: &ReviewMarks, shown: (Tick, Tick)) -> Vec<(ReviewMark, f64)> {
    let dur = shown.1.0.saturating_sub(shown.0.0).max(1) as f64;
    marks(session, all)
        .into_iter()
        .filter(|m| m.time >= shown.0.0 && m.time <= shown.1.0)
        .map(|m| {
            let at = (m.time.saturating_sub(shown.0.0) as f64 / dur).clamp(0.0, 1.0);
            (m, at)
        })
        .collect()
}

/// The times of the open comments before the playhead and after its frame (Previous, Next), from
/// `all` sorted by time ([`marks`]).
pub fn neighbours(all: &[ReviewMark], rate: FrameRate, playhead: Tick) -> (Option<i64>, Option<i64>) {
    let prev = all.iter().rev().find(|c| c.time < playhead.0).map(|c| c.time);
    let next = all.iter().find(|c| rate.frame_at(Tick(c.time)) > rate.frame_at(playhead)).map(|c| c.time);
    (prev, next)
}

/// A comment's automation label: its id and the start of its text.
pub fn mark_label(m: &ReviewMark) -> String {
    format!("{}: {}", m.id, short(&m.text, 60))
}

/// A comment as drawn on its frame: its id and the start of its text.
pub fn frame_label(m: &ReviewMark) -> String {
    format!("{}  {}", m.id, short(&m.text, 48))
}

/// At most `n` characters of `s` on one line (an ellipsis when cut).
pub fn short(s: &str, n: usize) -> String {
    let line = s.lines().next().unwrap_or_default();
    if line.chars().count() <= n && !s.contains('\n') { line.to_string() } else { format!("{}…", line.chars().take(n.saturating_sub(1)).collect::<String>()) }
}

/// The frame rate of the active sequence (None without one: the tool closes).
pub fn rate(session: &Session) -> Option<FrameRate> {
    session.active_sequence().map(|q| q.settings.frame_rate.sane())
}

/// Escape: drops the box and the text; with none, closes the tool (`true`).
pub fn escape(st: &mut ReviewToolState) -> bool {
    if st.area.is_none() && st.text.trim().is_empty() {
        return true;
    }
    *st = ReviewToolState::default();
    false
}

/// A box drawn on another frame is not this frame's: drop it (the text stays).
pub fn keep_to_frame(st: &mut ReviewToolState, rate: FrameRate, playhead: Tick) {
    if st.time.is_some_and(|t| rate.frame_at(Tick(t)) != rate.frame_at(playhead)) {
        forget_area(st);
    }
}

fn forget_area(st: &mut ReviewToolState) {
    st.area = None;
    st.clip = None;
    st.time = None;
}

/// A point on the screen in sequence pixels, kept inside the `frame` and to a tenth of a pixel
/// (None for a point that is not a number). `to_screen` places the frame's pixels on the screen.
pub fn to_frame(to_screen: &Affine, frame: (u32, u32), p: Vec2) -> Option<(f64, f64)> {
    let (fw, fh) = (f64::from(frame.0.max(1)), f64::from(frame.1.max(1)));
    let v = to_screen.inverse()?.apply(p);
    if !(v.x.is_finite() && v.y.is_finite()) {
        return None;
    }
    Some(((v.x.clamp(0.0, fw) * 10.0).round() / 10.0, (v.y.clamp(0.0, fh) * 10.0).round() / 10.0))
}

/// The box a drag from `a` to `b` (screen points) draws, `[x, y, w, h]` in sequence pixels; None
/// while it is under [`MIN_BOX`] both ways.
pub fn drag_area(to_screen: &Affine, frame: (u32, u32), a: Vec2, b: Vec2) -> Option<[f64; 4]> {
    let (pa, pb) = (to_frame(to_screen, frame, a)?, to_frame(to_screen, frame, b)?);
    let (x0, y0) = (pa.0.min(pb.0), pa.1.min(pb.1));
    let (w, h) = ((pa.0 - pb.0).abs(), (pa.1 - pb.1).abs());
    (w >= MIN_BOX || h >= MIN_BOX).then_some([x0, y0, w, h])
}

/// Point the comment at `area` (sequence pixels; no size: a point) on `clip`, on the frame at
/// `playhead`.
pub fn point_at(st: &mut ReviewToolState, area: [f64; 4], clip: Option<u64>, playhead: Tick) {
    st.area = Some(area);
    st.clip = clip;
    st.time = Some(playhead.0);
}

/// The clip whose picture is under the screen point `p` at the playhead: the top-most enabled
/// one, where the render places its pixels (Motion, and the cover automatic reframing adds on
/// the sequence's aspect: `filmcraft_render::layer_matrix`). A graphic fills the frame, so only
/// its layers count; the
/// view asks them first. `to_screen` places the sequence frame (`frame` pixels) on the screen.
pub fn picture_clip_at(session: &Session, to_screen: &Affine, frame: (u32, u32), p: Vec2) -> Option<u64> {
    let seq = session.active_sequence()?;
    let t = session.playhead();
    let project = &session.project;
    seq.video_tracks
        .iter()
        .rev()
        .filter(|tr| tr.enabled)
        .filter_map(|tr| tr.item_at(t))
        .filter(|it| it.enabled && !matches!(project.item(it.item).map(|i| &i.kind), Some(ItemKind::Graphic { .. })))
        .find_map(|it| {
            let size = filmcraft_render::source_size(project, it.item).unwrap_or(frame);
            let m = to_screen.then_apply(&filmcraft_render::layer_matrix(
                project,
                seq,
                it,
                size,
                filmcraft_render::source_par(project, it.item),
                it.source_time_at(t),
            ));
            let q = m.inverse()?.apply(p);
            (q.x >= 0.0 && q.y >= 0.0 && q.x <= f64::from(size.0) && q.y <= f64::from(size.1)).then_some(it.id.0)
        })
}

/// Whether Save can save: there is text.
pub fn can_save(st: &ReviewToolState) -> bool {
    !st.text.trim().is_empty()
}

/// Whether Clear has something to clear: a box or text.
pub fn dirty(st: &ReviewToolState) -> bool {
    st.area.is_some() || !st.text.is_empty()
}

/// The line under the bar: what the comment will point at, and how many comments are `open`.
pub fn status_line(session: &Session, st: &ReviewToolState, open: usize) -> String {
    let what = match (st.area, st.clip) {
        (None, _) => tl!("Click a spot or drag a box on the picture; or just type to comment on the whole frame").to_string(),
        (Some(b), clip) => {
            let name =
                clip.and_then(|c| session.active_sequence()?.find_item(ClipId(c)).map(|(_, it)| it.name.clone())).unwrap_or_else(|| tl!("no clip").to_string());
            if b[2] < 1.0 && b[3] < 1.0 {
                tlf!("A point on {name}", name = name)
            } else {
                tlf!("A {w} × {h} box on {name}", w = b[2].round(), h = b[3].round(), name = name)
            }
        }
    };
    if open > 0 { format!("{what} · {}", tlf!("{n} open", n = open)) } else { what }
}

/// Previous or Next: the playhead to the comment at `time` (the view stops playback first); the
/// box goes, as it is another frame's.
pub fn seek(session: &mut Session, st: &mut ReviewToolState, time: i64) {
    session.set_playhead(Tick(time));
    forget_area(st);
}

/// The parameters of `review.comment` for what the tool holds, on its frame (else the playhead's),
/// by author "user".
pub fn comment_params(st: &ReviewToolState, playhead: Tick) -> Value {
    let time = st.time.unwrap_or(playhead.0);
    let mut p = json!({"time": time, "text": st.text, "author": "user"});
    if let Some(b) = st.area {
        p["box"] = json!(b);
    }
    if let Some(c) = st.clip {
        p["clip"] = json!(c);
    }
    p
}

/// Save: `review.comment` with what the tool holds. Saved, the tool is cleared for the next one
/// and the marks are read again. The status line to show.
pub fn save(session: &mut Session, st: &mut ReviewToolState, marks: &mut ReviewMarks) -> String {
    let params = comment_params(st, session.playhead());
    match session.execute("review.comment", params) {
        Ok(v) => {
            let id = v["comment"]["id"].as_str().unwrap_or_default().to_string();
            *st = ReviewToolState::default();
            marks.read_at = None;
            tlf!("Comment {id} saved to the review inbox", id = id)
        }
        Err(e) => e.to_string(),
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

    /// The demo project, saved (by path) in a folder of its own.
    fn saved(dir: &tempfile::TempDir) -> Session {
        let mut s = demo();
        s.path = Some(dir.path().join("demo.fcproj").display().to_string());
        s
    }

    fn mark(id: &str, sequence: u64, time: i64) -> ReviewMark {
        ReviewMark { id: id.into(), sequence, time, area: None, text: format!("about {id}") }
    }

    const RATE: FrameRate = FrameRate { num: 25, den: 1 };

    /// One frame at 25 fps, ticks.
    fn frame() -> i64 {
        filmcraft_time::TICKS_PER_SECOND / 25
    }

    #[test]
    fn the_tool_needs_a_sequence_and_a_saved_project() {
        let mut tool = None;
        let mut marks = ReviewMarks { comments: Vec::new(), read_at: Some(1.0) };
        let e = toggle(&Session::default(), &mut tool, &mut marks).unwrap_err();
        assert!(e.contains("Open a sequence"), "{e}");
        let e = toggle(&demo(), &mut tool, &mut marks).unwrap_err();
        assert!(e.contains("Save the project"), "{e}");
        assert!(tool.is_none() && marks.read_at == Some(1.0), "nothing changed");
        let dir = tempfile::tempdir().unwrap();
        let s = saved(&dir);
        assert_eq!(toggle(&s, &mut tool, &mut marks), Ok(true));
        assert_eq!(tool, Some(ReviewToolState::default()));
        assert_eq!(marks.read_at, None, "read again at once");
        assert_eq!(toggle(&s, &mut tool, &mut marks), Ok(false));
        assert!(tool.is_none());
    }

    /// The first clip of V1 in the demo sequence.
    fn first_clip(s: &mut Session) -> u64 {
        let inspect = s.execute("sequence.inspect", json!({})).unwrap();
        inspect["video"][0]["items"][0]["clip"].as_u64().unwrap()
    }

    #[test]
    fn a_saved_comment_is_marked_and_the_tool_is_ready_for_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = saved(&dir);
        let seq = s.state.active_sequence.unwrap().0;
        let clip = first_clip(&mut s);
        // the start of a frame, as the engine keeps a comment's time
        s.set_playhead(Tick(2 * filmcraft_time::TICKS_PER_SECOND));
        let ph = s.playhead();
        let rate = rate(&s).unwrap();
        let mut st = ReviewToolState { text: "Logo is cut off here".into(), ..Default::default() };
        point_at(&mut st, [100.0, 50.0, 300.0, 200.0], Some(clip), ph);
        let p = comment_params(&st, Tick::ZERO);
        assert_eq!(p, json!({"time": ph.0, "text": "Logo is cut off here", "author": "user", "box": [100.0, 50.0, 300.0, 200.0], "clip": clip}));
        let mut marks = ReviewMarks::default();
        refresh(&s, &mut marks, 10.0);
        assert!(marks.comments.is_empty());
        let status = save(&mut s, &mut st, &mut marks);
        assert!(status.contains("c1"), "{status}");
        assert_eq!(st, ReviewToolState::default(), "ready for the next one");
        assert_eq!(marks.read_at, None);
        assert!(dir.path().join("build").join("review").join("inbox.jsonl").is_file());
        refresh(&s, &mut marks, 11.0);
        assert_eq!(marks.comments.len(), 1);
        let c = &marks.comments[0];
        assert_eq!((c.id.as_str(), c.sequence, c.time, c.area), ("c1", seq, ph.0, Some([100.0, 50.0, 300.0, 200.0])));
        // read again only after a few seconds of the UI clock
        marks.comments.clear();
        refresh(&s, &mut marks, 11.0 + READ_EVERY / 2.0);
        assert!(marks.comments.is_empty());
        refresh(&s, &mut marks, 11.0 + READ_EVERY);
        assert_eq!(marks.comments.len(), 1);
        // a clock that went back reads again too
        marks.comments.clear();
        refresh(&s, &mut marks, 1.0);
        assert_eq!(marks.comments.len(), 1);
        let shown = on_frame(&s, &marks, rate, ph);
        assert_eq!(shown.len(), 1);
        assert!(on_frame(&s, &marks, rate, ph + Tick(filmcraft_time::TICKS_PER_SECOND)).is_empty(), "only on its own frame");
    }

    #[test]
    fn a_comment_without_text_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = saved(&dir);
        let mut st = ReviewToolState { area: Some([1.0, 2.0, 0.0, 0.0]), ..Default::default() };
        assert!(!can_save(&st) && dirty(&st));
        let mut marks = ReviewMarks::default();
        let status = save(&mut s, &mut st, &mut marks);
        assert!(!status.is_empty());
        assert_eq!(st.area, Some([1.0, 2.0, 0.0, 0.0]), "the tool keeps what it had");
        st.text = "  ".into();
        assert!(!can_save(&st));
        st.text = "ok".into();
        assert!(can_save(&st));
        assert!(!dirty(&ReviewToolState::default()));
    }

    #[test]
    fn marks_are_the_active_sequences_by_time_and_sit_on_the_scrub_bar() {
        let s = demo();
        let seq = s.state.active_sequence.unwrap().0;
        let all = ReviewMarks { comments: vec![mark("c2", seq, 800), mark("c9", seq + 1000, 100), mark("c1", seq, 200)], read_at: None };
        let ids = |v: &[ReviewMark]| v.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&marks(&s, &all)), ["c1", "c2"]);
        assert!(marks(&Session::default(), &all).is_empty(), "no sequence, no marks");
        let places = scrub_places(&s, &all, (Tick(0), Tick(1000)));
        assert_eq!(places.iter().map(|(m, at)| (m.id.as_str(), *at)).collect::<Vec<_>>(), [("c1", 0.2), ("c2", 0.8)]);
        // only what the bar shows; an empty or reversed span does not divide by zero
        assert_eq!(scrub_places(&s, &all, (Tick(300), Tick(1000))).len(), 1);
        assert_eq!(scrub_places(&s, &all, (Tick(200), Tick(200))).first().map(|(_, at)| *at), Some(0.0));
        assert!(scrub_places(&s, &all, (Tick(900), Tick(100))).is_empty());
        let far = scrub_places(&s, &all, (Tick(i64::MIN), Tick(i64::MAX)));
        assert!(far.iter().all(|(_, at)| at.is_finite() && (0.0..=1.0).contains(at)), "{far:?}");
    }

    #[test]
    fn previous_and_next_skip_the_frame_shown() {
        let f = frame();
        let all = [mark("c1", 1, 0), mark("c2", 1, 10 * f), mark("c3", 1, 20 * f)];
        assert_eq!(neighbours(&all, RATE, Tick(10 * f)), (Some(0), Some(20 * f)));
        // within c2's frame: Previous goes to its start, Next past it
        assert_eq!(neighbours(&all, RATE, Tick(10 * f + 1)), (Some(10 * f), Some(20 * f)));
        assert_eq!(neighbours(&all, RATE, Tick(0)), (None, Some(10 * f)));
        assert_eq!(neighbours(&all, RATE, Tick(30 * f)), (Some(20 * f), None));
        assert_eq!(neighbours(&[], RATE, Tick(0)), (None, None));
    }

    #[test]
    fn escape_clears_then_closes_and_another_frame_drops_the_box() {
        let mut st = ReviewToolState { text: "note".into(), ..Default::default() };
        point_at(&mut st, [1.0, 2.0, 3.0, 4.0], Some(3), Tick(0));
        let mut moved = st.clone();
        keep_to_frame(&mut moved, RATE, Tick(frame() - 1));
        assert_eq!(moved, st, "the same frame keeps the box");
        keep_to_frame(&mut moved, RATE, Tick(frame()));
        assert_eq!((moved.area, moved.clip, moved.time, moved.text.as_str()), (None, None, None, "note"), "the text stays");
        assert!(!escape(&mut st), "the first Escape clears");
        assert_eq!(st, ReviewToolState::default());
        assert!(escape(&mut st), "the second closes");
        let mut s = demo();
        let mut st = ReviewToolState::default();
        point_at(&mut st, [1.0, 2.0, 3.0, 4.0], None, Tick(0));
        seek(&mut s, &mut st, filmcraft_time::TICKS_PER_SECOND);
        assert!((s.playhead().seconds() - 1.0).abs() < 0.05, "{:?}", s.playhead());
        assert_eq!(st.area, None);
    }

    #[test]
    fn points_and_boxes_in_sequence_pixels() {
        // a 1920 × 1080 frame shown at half size from (100, 50)
        let m = Affine::translate(100.0, 50.0).then_apply(&Affine::scale(0.5, 0.5));
        let frame = (1920, 1080);
        assert_eq!(to_frame(&m, frame, Vec2::new(100.0, 50.0)), Some((0.0, 0.0)));
        assert_eq!(to_frame(&m, frame, Vec2::new(150.03, 75.0)), Some((100.1, 50.0)), "to a tenth of a pixel");
        assert_eq!(to_frame(&m, frame, Vec2::new(0.0, 9999.0)), Some((0.0, 1080.0)), "kept inside the frame");
        assert_eq!(to_frame(&Affine::scale(0.0, 0.0), frame, Vec2::ZERO), None, "a picture with no size");
        assert_eq!(to_frame(&m, (0, 0), Vec2::new(500.0, 500.0)), Some((1.0, 1.0)), "a frame with no size");
        assert_eq!(drag_area(&m, frame, Vec2::new(300.0, 200.0), Vec2::new(200.0, 150.0)), Some([200.0, 200.0, 200.0, 100.0]));
        assert_eq!(drag_area(&m, frame, Vec2::new(200.0, 150.0), Vec2::new(200.5, 150.5)), None, "under two pixels");
        assert_eq!(drag_area(&m, frame, Vec2::new(200.0, 150.0), Vec2::new(201.0, 150.0)), Some([200.0, 200.0, 2.0, 0.0]), "a line is a box");
        assert_eq!(to_frame(&m, frame, Vec2::new(f64::NAN, 0.0)), None, "not a number");
        assert_eq!(drag_area(&m, frame, Vec2::new(f64::INFINITY, 0.0), Vec2::new(200.0, 150.0)), None);
    }

    #[test]
    fn the_clip_under_a_point_is_the_top_picture_there() {
        let mut s = demo();
        let inspect = s.execute("sequence.inspect", json!({})).unwrap();
        let clip = &inspect["video"][0]["items"][0];
        let (id, start, dur) = (clip["clip"].as_u64().unwrap(), clip["start"].as_i64().unwrap(), clip["duration"].as_i64().unwrap());
        s.set_playhead(Tick(start + dur / 3));
        let q = s.active_sequence().unwrap();
        let frame = (q.settings.width, q.settings.height);
        let (w, h) = (f64::from(frame.0), f64::from(frame.1));
        // the frame's own pixels on the screen
        let at = |fx: f64, fy: f64| Vec2::new(w * fx, h * fy);
        assert_eq!(picture_clip_at(&s, &Affine::IDENTITY, frame, at(0.375, 0.45)), Some(id));
        assert_eq!(picture_clip_at(&s, &Affine::IDENTITY, frame, at(-0.5, -0.5)), None, "off the picture");
        // the same spot when the frame is drawn elsewhere on the screen
        let m = Affine::translate(40.0, 30.0).then_apply(&Affine::scale(0.25, 0.25));
        assert_eq!(picture_clip_at(&s, &m, frame, m.apply(at(0.375, 0.45))), Some(id));
        assert_eq!(picture_clip_at(&Session::default(), &m, frame, Vec2::ZERO), None, "no sequence");
    }

    #[test]
    fn the_line_under_the_bar_says_what_the_comment_points_at() {
        let mut s = demo();
        let inspect = s.execute("sequence.inspect", json!({})).unwrap();
        let id = inspect["video"][0]["items"][0]["clip"].as_u64().unwrap();
        let name = s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.name.clone();
        let mut st = ReviewToolState::default();
        assert!(status_line(&s, &st, 0).starts_with("Click a spot"));
        point_at(&mut st, [10.0, 20.0, 0.0, 0.0], Some(id), Tick(0));
        assert_eq!(status_line(&s, &st, 0), format!("A point on {name}"));
        point_at(&mut st, [10.0, 20.0, 99.6, 40.2], None, Tick(0));
        assert_eq!(status_line(&s, &st, 2), "A 100 × 40 box on no clip · 2 open");
    }

    #[test]
    fn labels_cut_long_text_to_one_line() {
        assert_eq!(short("short", 10), "short");
        assert_eq!(short("abcdef", 4), "abc…");
        assert_eq!(short("first\nsecond", 40), "first…", "only the first line");
        assert_eq!(short("", 3), "");
        assert_eq!(short("äöü", 0), "…");
        let m = ReviewMark { id: "c4".into(), sequence: 1, time: 0, area: None, text: "x".repeat(100) };
        assert_eq!(mark_label(&m), format!("c4: {}…", "x".repeat(59)));
        assert_eq!(frame_label(&m), format!("c4  {}…", "x".repeat(47)));
    }

    #[test]
    fn the_state_keeps_its_serde_names() {
        let st = ReviewToolState { area: Some([1.0, 2.0, 3.0, 4.0]), clip: Some(5), time: Some(6), text: "t".into(), focus: true };
        let v = serde_json::to_value(&st).unwrap();
        assert_eq!(v, json!({"box": [1.0, 2.0, 3.0, 4.0], "clip": 5, "time": 6, "text": "t"}));
        let back: ReviewToolState = serde_json::from_value(json!({"text": "only text"})).unwrap();
        assert_eq!((back.area, back.text.as_str(), back.focus), (None, "only text", false));
        let m: ReviewMarks = serde_json::from_value(json!({"comments": [{"id": "c1", "box": [0, 0, 1, 1]}]})).unwrap();
        assert_eq!((m.comments[0].id.as_str(), m.comments[0].area, m.read_at), ("c1", Some([0.0, 0.0, 1.0, 1.0]), None));
    }
}
