//! The Object Mask tool's model (Effect Controls ▸ the sparkle button, then a click on the Program
//! monitor): the clip and effect it masks on, the mask its clicks made, the points clicked on the
//! thing and off it, and `clip.objectMask`, which each click runs ([`click`]). A click masks the
//! thing under it on this frame (a new mask); with a mask made, Shift-click adds to it and
//! Option-click takes away (the same mask cut again). The clicks sit where the render places the
//! clip's pixels at the playhead ([`placement`]: Motion, and the cover automatic reframing adds
//! on the sequence's aspect, `filmcraft_render::layer_matrix`); the mask's outline and the clicks
//! are drawn there ([`outline`], [`clicks`]).
//!
//! Only the Object Mask tool is here: the other mask tools (shapes, the pen, editing a mask's
//! path on the monitor) stay with the Effect Controls masks. The tool's state is UI state
//! (`UiState::object_mask`) under the same serde names as before the model/view split.

use filmcraft_engine::Session;
use filmcraft_geom::{Affine, Vec2};
use filmcraft_project::{ClipId, TrackItem};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The command each click runs (`clip.objectMask`).
pub use filmcraft_engine::object_mask::CMD;

/// The Object Mask tool: the clip and effect it masks on, the mask its clicks made (`None` until
/// the first), and the points clicked on the thing and off it (shares of the clip's picture).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjectMaskDraft {
    pub clip: u64,
    pub effect: usize,
    pub mask: Option<usize>,
    pub inside: Vec<[f64; 2]>,
    pub outside: Vec<[f64; 2]>,
}

impl ObjectMaskDraft {
    /// The tool on effect `effect` of `clip`, before the first click.
    pub fn new(clip: ClipId, effect: usize) -> Self {
        ObjectMaskDraft { clip: clip.0, effect, ..Default::default() }
    }

    /// Whether this is the tool on effect `effect` of `clip` (its button shows it on).
    pub fn is_on(&self, clip: ClipId, effect: usize) -> bool {
        self.clip == clip.0 && self.effect == effect
    }
}

/// The status line when the tool is turned on.
pub fn start_hint() -> &'static str {
    tl!("Click the thing in the Program monitor; Shift-click to add to it, Option-click to take away; then track the mask with its track buttons")
}

/// The clip the tool masks, as it is now in the active sequence (None: it is gone, and the tool
/// ends).
pub fn clip(session: &Session, d: &ObjectMaskDraft) -> Option<TrackItem> {
    session.active_sequence().and_then(|q| q.find_item(ClipId(d.clip))).map(|(_, i)| i.clone())
}

/// Whether the clip has no length to mask on (the tool then ends).
pub fn empty(it: &TrackItem) -> bool {
    it.duration <= Tick::ZERO
}

/// The playhead held inside the clip: the frame a click masks.
pub fn frame_time(it: &TrackItem, playhead: Tick) -> Tick {
    let last = it.end() - Tick(1);
    if last < it.start { it.start } else { playhead.clamp(it.start, last) }
}

/// Where the clip's pixels sit on the screen at the playhead.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// Clip pixels → screen.
    pub to_screen: Affine,
    /// Screen → clip pixels.
    pub to_clip: Affine,
    /// The clip's picture, pixels (at least one each way).
    pub size: (f64, f64),
    /// The clip's media time at the playhead.
    pub mt: Tick,
}

/// Where the render places the clip `it`'s pixels at the playhead: Motion, and the cover
/// automatic reframing adds on the sequence's aspect (`filmcraft_render::layer_matrix`). `view`
/// places the sequence frame (`frame` pixels) on the screen. None without a sequence or when the
/// placement cannot be undone (a picture with no size).
pub fn placement(session: &Session, it: &TrackItem, playhead: Tick, view: &Affine, frame: (u32, u32)) -> Option<Placement> {
    let seq = session.active_sequence()?;
    let project = &session.project;
    let mt = it.source_time_at(frame_time(it, playhead));
    let src = filmcraft_render::source_size(project, it.item).unwrap_or(frame);
    let layer = filmcraft_render::layer_matrix(project, seq, it, src, filmcraft_render::source_par(project, it.item), mt);
    let to_screen = view.then_apply(&layer);
    let to_clip = to_screen.inverse()?;
    Some(Placement { to_screen, to_clip, size: (f64::from(src.0.max(1)), f64::from(src.1.max(1))), mt })
}

/// The mask the clicks made, on the screen as a closed line (empty before the first click).
pub fn outline(it: &TrackItem, d: &ObjectMaskDraft, pl: &Placement) -> Vec<Vec2> {
    let Some(m) = d.mask.and_then(|k| it.effects.get(d.effect)?.masks.get(k)) else { return Vec::new() };
    let mut pts: Vec<Vec2> = m.path_at(pl.mt).flatten(0.5).into_iter().map(|v| pl.to_screen.apply(v)).collect();
    if let Some(f) = pts.first().copied() {
        pts.push(f);
    }
    pts
}

/// The points clicked, on the screen: where, and whether on the thing (else off it).
pub fn clicks(d: &ObjectMaskDraft, pl: &Placement) -> Vec<(Vec2, bool)> {
    let on = d.inside.iter().map(|q| (q, true));
    let off = d.outside.iter().map(|q| (q, false));
    on.chain(off).map(|(q, inside)| (pl.to_screen.apply(Vec2::new(q[0] * pl.size.0, q[1] * pl.size.1)), inside)).collect()
}

/// A click at `q` (shares of the clip's picture): a plain click starts a new mask; with a mask
/// made, Shift (`add`) adds to it and Option (`take`) takes away.
pub fn click_at(d: &mut ObjectMaskDraft, q: [f64; 2], add: bool, take: bool) {
    if d.mask.is_some() && (add || take) {
        if take { d.outside.push(q) } else { d.inside.push(q) }
    } else {
        (d.mask, d.inside, d.outside) = (None, vec![q], Vec::new());
    }
}

/// The parameters of `clip.objectMask` for what the tool holds, on the frame `at` seconds into
/// the clip; not tracked (the mask's track buttons follow it later).
pub fn params(d: &ObjectMaskDraft, at: f64) -> Value {
    let mut p = json!({"clip": d.clip, "effect": d.effect, "inside": d.inside, "outside": d.outside, "at": at, "track": "none"});
    if let Some(m) = d.mask {
        p["mask"] = json!(m);
    }
    p
}

/// A click on the screen at `p` (Shift: `add`, Option: `take`) on the clip `it` placed by `pl`,
/// with the playhead at `playhead`: `clip.objectMask` runs. Ok: the tool as it is now (the mask
/// the click made or cut again) and the status line; Err: why it was refused, the tool left as it
/// was (the clip's masks being tracked, say).
pub fn click(
    session: &mut Session,
    d: &ObjectMaskDraft,
    it: &TrackItem,
    playhead: Tick,
    pl: &Placement,
    p: Vec2,
    add: bool,
    take: bool,
) -> Result<(ObjectMaskDraft, &'static str), String> {
    let c = pl.to_clip.apply(p);
    if !(c.x.is_finite() && c.y.is_finite()) {
        return Err(start_hint().to_string());
    }
    let q = [(c.x / pl.size.0).clamp(0.0, 1.0), (c.y / pl.size.1).clamp(0.0, 1.0)];
    let mut next = d.clone();
    click_at(&mut next, q, add, take);
    let at = (frame_time(it, playhead) - it.start).seconds();
    let r = session.execute(CMD, params(&next, at)).map_err(|e| e.to_string())?;
    next.mask = r["mask"].as_u64().and_then(|m| usize::try_from(m).ok());
    Ok((next, tl!("Masking the object (see Progress); Shift-click to add to it, Option-click to take away")))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use filmcraft_engine::object_mask::{Cuts, Matte, ObjectCutter, Prompt};

    use super::*;

    /// The stand-in segmenter: the box round the points clicked on the thing, grown by a tenth of
    /// the picture's width.
    struct Boxes;

    struct BoxesPicture(usize, usize);

    impl ObjectCutter for Boxes {
        fn picture(&self, _: &[u8], w: usize, h: usize) -> Result<Box<dyn Cuts + '_>, String> {
            Ok(Box::new(BoxesPicture(w, h)))
        }
    }

    impl Cuts for BoxesPicture {
        fn cut(&self, p: &Prompt) -> Result<Vec<Matte>, String> {
            let (w, h) = (self.0, self.1);
            let pad = w as f32 * 0.1;
            let (x0, y0, x1, y1) =
                p.inside.iter().fold((f32::MAX, f32::MAX, f32::MIN, f32::MIN), |b, q| (b.0.min(q.0), b.1.min(q.1), b.2.max(q.0), b.3.max(q.1)));
            let alpha = (0..w * h)
                .map(|i| {
                    let (x, y) = ((i % w) as f32, (i / w) as f32);
                    if x >= x0 - pad && x <= x1 + pad && y >= y0 - pad && y <= y1 + pad { 255 } else { 0 }
                })
                .collect();
            Ok(vec![Matte { w, h, alpha, score: 0.9 }])
        }
    }

    /// The demo project with the stand-in segmenter, the playhead in its first clip; the clip and
    /// its Opacity effect's index.
    fn demo() -> (Session, TrackItem, usize) {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        s.cutouts.object = Some(Arc::new(Boxes));
        let it = s.active_sequence().and_then(|q| q.video_tracks.first()?.items.first().cloned()).unwrap();
        s.set_playhead(it.start + Tick(it.duration.0 / 2));
        let opacity = it.effects.iter().position(|e| e.effect == "opacity").unwrap();
        (s, it, opacity)
    }

    #[test]
    fn clicks_start_a_mask_then_add_to_it_or_take_away() {
        let mut d = ObjectMaskDraft::new(ClipId(4), 1);
        assert!(d.is_on(ClipId(4), 1) && !d.is_on(ClipId(4), 2) && !d.is_on(ClipId(5), 1));
        // without a mask, Shift starts one too
        click_at(&mut d, [0.5, 0.5], true, false);
        assert_eq!((d.mask, d.inside.clone(), d.outside.len()), (None, vec![[0.5, 0.5]], 0));
        d.mask = Some(2);
        click_at(&mut d, [0.7, 0.5], true, false);
        click_at(&mut d, [0.1, 0.1], false, true);
        assert_eq!((d.mask, d.inside.clone(), d.outside.clone()), (Some(2), vec![[0.5, 0.5], [0.7, 0.5]], vec![[0.1, 0.1]]));
        assert_eq!(
            params(&d, 1.5),
            json!({"clip": 4, "effect": 1, "inside": [[0.5, 0.5], [0.7, 0.5]], "outside": [[0.1, 0.1]], "at": 1.5, "track": "none", "mask": 2})
        );
        // a plain click starts again
        click_at(&mut d, [0.2, 0.3], false, false);
        assert_eq!(d, ObjectMaskDraft { clip: 4, effect: 1, mask: None, inside: vec![[0.2, 0.3]], outside: Vec::new() });
        assert_eq!(params(&d, 0.0), json!({"clip": 4, "effect": 1, "inside": [[0.2, 0.3]], "outside": [], "at": 0.0, "track": "none"}));
    }

    #[test]
    fn a_click_masks_on_the_frame_at_the_playhead_held_in_the_clip() {
        let (s, it, _) = demo();
        assert_eq!(frame_time(&it, it.start - Tick(5)), it.start);
        assert_eq!(frame_time(&it, it.end()), it.end() - Tick(1));
        assert_eq!(frame_time(&it, s.playhead()), s.playhead());
        let mut empty_clip = it.clone();
        empty_clip.duration = Tick::ZERO;
        assert!(empty(&empty_clip) && !empty(&it));
        assert_eq!(frame_time(&empty_clip, it.end()), it.start, "no length: its start, never a panic");
        let d = ObjectMaskDraft::new(it.id, 1);
        assert_eq!(clip(&s, &d).map(|c| c.id), Some(it.id));
        assert!(clip(&s, &ObjectMaskDraft::new(ClipId(u64::MAX), 1)).is_none(), "a clip that is gone");
    }

    #[test]
    fn the_clicks_sit_where_the_clip_is_drawn() {
        let (s, it, _) = demo();
        let q = s.active_sequence().unwrap();
        let frame = (q.settings.width, q.settings.height);
        // the frame drawn at half size from (100, 50)
        let view = Affine::translate(100.0, 50.0).then_apply(&Affine::scale(0.5, 0.5));
        let pl = placement(&s, &it, s.playhead(), &view, frame).unwrap();
        let src = filmcraft_render::source_size(&s.project, it.item).unwrap_or(frame);
        assert_eq!(pl.size, (f64::from(src.0), f64::from(src.1)));
        assert_eq!(pl.mt, it.source_time_at(s.playhead()));
        let back = pl.to_clip.apply(pl.to_screen.apply(Vec2::new(12.0, 34.0)));
        assert!((back.x - 12.0).abs() < 1e-6 && (back.y - 34.0).abs() < 1e-6, "{back:?}");
        let d = ObjectMaskDraft { inside: vec![[0.5, 0.5]], outside: vec![[0.0, 0.0]], ..ObjectMaskDraft::new(it.id, 1) };
        let c = clicks(&d, &pl);
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].0, c[0].1, c[1].1), (pl.to_screen.apply(Vec2::new(pl.size.0 / 2.0, pl.size.1 / 2.0)), true, false));
        assert!(outline(&it, &d, &pl).is_empty(), "no mask yet");
        assert!(placement(&s, &it, s.playhead(), &Affine::scale(0.0, 0.0), frame).is_none(), "no picture");
        assert!(placement(&Session::default(), &it, Tick::ZERO, &view, frame).is_none(), "no sequence");
    }

    #[test]
    fn a_click_runs_the_object_mask_and_a_refused_one_changes_nothing() {
        let (mut s, it, opacity) = demo();
        let q = s.active_sequence().unwrap();
        let frame = (q.settings.width, q.settings.height);
        let pl = placement(&s, &it, s.playhead(), &Affine::IDENTITY, frame).unwrap();
        let centre = pl.to_screen.apply(Vec2::new(pl.size.0 / 2.0, pl.size.1 / 2.0));
        // an effect the clip does not have
        let d = ObjectMaskDraft::new(it.id, 999);
        let e = click(&mut s, &d, &it, s.playhead(), &pl, centre, false, false).unwrap_err();
        assert!(!e.is_empty());
        // a point that is not a number
        assert!(click(&mut s, &d, &it, s.playhead(), &pl, Vec2::new(f64::NAN, 0.0), false, false).is_err());
        let d = ObjectMaskDraft::new(it.id, opacity);
        let (next, status) = click(&mut s, &d, &it, s.playhead(), &pl, centre, false, false).unwrap();
        assert!(next.mask.is_some(), "{next:?}");
        assert_eq!((next.clip, next.effect, next.outside.len()), (it.id.0, opacity, 0));
        assert!(next.inside.len() == 1 && (next.inside[0][0] - 0.5).abs() < 1e-6 && (next.inside[0][1] - 0.5).abs() < 1e-6, "{next:?}");
        assert!(status.starts_with("Masking the object"), "{status}");
        assert_eq!(d.mask, None, "the tool given is not changed");
        assert!(start_hint().starts_with("Click the thing"));
    }

    #[test]
    fn the_state_keeps_its_serde_names() {
        let d = ObjectMaskDraft { clip: 1, effect: 2, mask: Some(3), inside: vec![[0.25, 0.5]], outside: Vec::new() };
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v, json!({"clip": 1, "effect": 2, "mask": 3, "inside": [[0.25, 0.5]], "outside": []}));
        assert_eq!(serde_json::from_value::<ObjectMaskDraft>(v).unwrap(), d);
    }
}
