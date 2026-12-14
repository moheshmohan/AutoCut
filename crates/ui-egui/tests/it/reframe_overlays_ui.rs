//! Program monitor overlays on a clip whose Auto Reframe follows the sequence's aspect (AV349, the
//! interface half of upstream #5953). The render scales such a clip up until it covers the frame
//! (`filmcraft_render::layer_matrix`); mask outlines and handles, the pen, the Transform effect's
//! box, the double-click that picks a clip and the Comment tool's click follow that placement,
//! while Motion's own box keeps Motion alone. An adjustment layer renders inside its Motion frame
//! with no cover, and a pen mask drawn on Auto Reframe itself (which drops the cover) shows where
//! it was drawn.
//!
//! The demo's 16:9 shots in a 9:16 sequence: Auto Reframe on the sequence's aspect scales them up
//! by more than two and a half.

use std::sync::mpsc::{Sender, channel};

use egui_kittest::Harness;
use filmcraft_geom::{Affine, Vec2};
use filmcraft_project::ClipId;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

use crate::support::{AppHarness, Drive, demo_session};

const W: f64 = 1080.0;
const H: f64 = 1920.0;

struct Driver {
    harness: Harness<'static, FilmcraftApp>,
    tx: Sender<ControlRequest>,
}

impl Drive for Driver {
    fn harness(&mut self) -> &mut AppHarness {
        &mut self.harness
    }

    fn sender(&self) -> &Sender<ControlRequest> {
        &self.tx
    }
}

/// Where the render places a clip's pixels (clip pixels → sequence pixels) and where Motion alone
/// does, with the clip's pixel size.
struct Placed {
    layer: Affine,
    motion: Affine,
    size: (f64, f64),
}

impl Placed {
    /// Whether sequence point `p` is on the picture placed by `m`.
    fn on(&self, m: &Affine, p: Vec2) -> bool {
        let q = m.inverse().unwrap().apply(p);
        q.x >= 0.0 && q.y >= 0.0 && q.x <= self.size.0 && q.y <= self.size.1
    }
}

fn near(a: Vec2, b: Vec2) -> bool {
    (a - b).length() < 1.5
}

fn far(a: Vec2, b: Vec2) -> bool {
    (a - b).length() > 10.0
}

fn centre(r: [f64; 4]) -> Vec2 {
    Vec2::new(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
}

impl Driver {
    /// The demo with its sequence made 9:16 (1080 × 1920), in `workspace`, saved by path as
    /// `path` when given; frames 1/60 s apart, so that two clicks make a double-click.
    fn new(workspace: Option<&str>, path: Option<String>) -> Self {
        let mut session = demo_session();
        session.path = path;
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session).with_control(rx);
        let harness = Harness::builder().with_size(egui::vec2(1600.0, 980.0)).with_step_dt(1.0 / 60.0).with_max_steps(10_000).build_eframe(move |_cc| app);
        let mut d = Driver { harness, tx };
        d.frames(4);
        if let Some(w) = workspace {
            d.ok("ui.set", json!({"workspace": w}));
        }
        d.exec("sequence.settings", json!({"width": 1080, "height": 1920}));
        d
    }

    /// The first V1 clip with Auto Reframe on the sequence's aspect, selected, the playhead in its
    /// middle.
    fn reframed_clip(&mut self) -> u64 {
        let seq = self.exec("sequence.inspect", json!({}));
        let clip = &seq["video"][0]["items"][0];
        let (id, start, dur) = (clip["clip"].as_u64().unwrap(), clip["start"].as_i64().unwrap(), clip["duration"].as_i64().unwrap());
        self.exec("playhead.set", json!({"time": start + dur / 2}));
        self.exec("timeline.select", json!({"clips": [id]}));
        self.exec("effects.apply", json!({"clips": [id], "effect": "auto_reframe"}));
        self.frames(3);
        id
    }

    /// Clip `id`'s placements at the playhead, as the overlays compute them.
    fn placed(&self, id: u64) -> Placed {
        let s = &self.harness.state().session;
        let seq = s.active_sequence().unwrap();
        let it = seq.find_item(ClipId(id)).unwrap().1;
        let size = filmcraft_render::source_size(&s.project, it.item).unwrap();
        let par = filmcraft_render::source_par(&s.project, it.item);
        let mt = it.source_time_at(s.playhead());
        Placed {
            layer: filmcraft_render::layer_matrix(&s.project, seq, it, size, par, mt),
            motion: filmcraft_render::motion_matrix(seq, it, size, par, mt),
            size: (f64::from(size.0), f64::from(size.1)),
        }
    }

    fn find(&mut self, id: &str) -> Option<[f64; 4]> {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == id)?.clone();
        let r: Vec<f64> = e["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        Some([r[0], r[1], r[2], r[3]])
    }

    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.find(id).unwrap_or_else(|| panic!("no element {id}"))
    }

    fn click(&mut self, id: &str) {
        self.ok("ui.click", json!({"id": id}));
        self.frames(2);
    }

    fn click_at(&mut self, p: Vec2) {
        self.ok("ui.click", json!({"x": p.x, "y": p.y}));
        self.frames(2);
    }

    /// Sequence pixels → screen points on the Program monitor's picture (all of it on screen).
    fn view(&mut self) -> Affine {
        let pic = self.rect("program.picture");
        assert!((pic[2] / pic[3] - W / H).abs() < 0.01, "the whole picture is on the monitor: {pic:?}");
        Affine::translate(pic[0], pic[1]).then_apply(&Affine::scale(pic[2] / W, pic[3] / H))
    }

    /// The vertices (clip pixels) of mask `mask` on effect `effect` of clip `id`.
    fn vertices(&self, id: u64, effect: &str, mask: usize) -> Vec<Vec2> {
        let s = &self.harness.state().session;
        let it = s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1;
        let m = it.effect(effect).unwrap().masks.get(mask).unwrap_or_else(|| panic!("no mask {mask} on {effect}"));
        m.path_at(it.source_time_at(s.playhead())).vertices.iter().map(|v| v.p).collect()
    }

    /// Draw a closed pen mask with clicks at `points` (screen), closing on the first.
    fn pen(&mut self, points: &[Vec2]) {
        for p in points {
            self.click_at(*p);
        }
        self.click_at(points[0]);
        self.frames(2);
    }

    fn selected_effect(&mut self) -> Value {
        self.exec("state.inspect", json!({}))["selected_effect"].clone()
    }
}

/// Points spread over the middle of the picture, in sequence pixels.
fn spread() -> [Vec2; 4] {
    [(0.3, 0.2), (0.7, 0.22), (0.65, 0.45), (0.35, 0.42)].map(|(x, y)| Vec2::new(W * x, H * y))
}

#[test]
fn mask_outlines_sit_where_the_render_places_the_clip() {
    let mut d = Driver::new(Some("Effects"), None);
    let id = d.reframed_clip();
    let placed = d.placed(id);
    let view = d.view();
    // a mask whose corners show at `spread` on the reframed picture
    let to_clip = placed.layer.inverse().unwrap();
    let path: Vec<[f64; 2]> = spread()
        .iter()
        .map(|p| {
            let c = to_clip.apply(*p);
            [c.x, c.y]
        })
        .collect();
    d.exec("masks.add", json!({"clip": id, "effect": "opacity", "shape": "bezier", "path": path}));
    d.frames(3);
    for (i, (shown, v)) in spread().iter().zip(d.vertices(id, "opacity", 0)).enumerate() {
        let want = view.apply(*shown);
        assert!(far(view.apply(placed.motion.apply(v)), want), "vertex {i}: Motion alone puts it elsewhere");
        let got = centre(d.rect(&format!("program.mask.vertex.{i}")));
        assert!(near(got, want), "vertex {i} drawn at {got:?}, the render puts it at {want:?}");
    }
}

#[test]
fn the_pen_puts_points_where_they_are_clicked() {
    let mut d = Driver::new(Some("Effects"), None);
    let id = d.reframed_clip();
    d.click("effectControls.opacity.mask.pen");
    let view = d.view();
    let clicks = spread().map(|p| view.apply(p));
    d.pen(&clicks);
    let placed = d.placed(id);
    let vs = d.vertices(id, "opacity", 0);
    assert_eq!(vs.len(), 4, "{vs:?}");
    for (i, (v, c)) in vs.iter().zip(&clicks).enumerate() {
        let shown = view.apply(placed.layer.apply(*v));
        assert!(near(shown, *c), "vertex {i} clicked at {c:?}, shown at {shown:?}");
        assert!(far(view.apply(placed.motion.apply(*v)), *c), "vertex {i}: Motion alone puts it elsewhere");
    }
}

#[test]
fn a_first_pen_mask_on_auto_reframe_shows_where_it_was_drawn() {
    // A mask on Auto Reframe itself turns its cover off: the pen places the points through the
    // clip as the mask leaves it, Motion alone.
    let mut d = Driver::new(Some("Effects"), None);
    let id = d.reframed_clip();
    let before = d.placed(id);
    // fold the fixed effects so Auto Reframe's mask tools are on screen
    for fx in ["motion", "opacity", "time_remap"] {
        d.click(&format!("effectControls.effect.{fx}.twirl"));
    }
    d.click("effectControls.auto_reframe.mask.pen");
    let view = d.view();
    let clicks = spread().map(|p| view.apply(p));
    d.pen(&clicks);
    let after = d.placed(id);
    let vs = d.vertices(id, "auto_reframe", 0);
    assert_eq!(vs.len(), 4, "{vs:?}");
    for (i, (v, c)) in vs.iter().zip(&clicks).enumerate() {
        assert!(near(view.apply(after.layer.apply(*v)), view.apply(after.motion.apply(*v))), "masked, Auto Reframe has no cover");
        assert!(far(view.apply(before.layer.apply(*v)), *c), "vertex {i}: the cover before the mask puts it elsewhere");
        let shown = view.apply(after.layer.apply(*v));
        assert!(near(shown, *c), "vertex {i} clicked at {c:?}, shown at {shown:?}");
    }
}

#[test]
fn the_transform_box_sits_on_the_picture_and_motions_box_on_motion() {
    let mut d = Driver::new(Some("Effects"), None);
    let id = d.reframed_clip();
    d.exec("effects.apply", json!({"clips": [id], "effect": "transform"}));
    d.exec("effects.setParam", json!({"clip": id, "effect": "transform", "param": "scale_height", "value": 30.0}));
    d.frames(2);
    for fx in ["motion", "opacity", "time_remap"] {
        d.click(&format!("effectControls.effect.{fx}.twirl"));
    }
    d.click("effectControls.effect.transform");
    assert_eq!(d.selected_effect(), json!({"clip": id, "effect": "transform", "instance": 0}));
    let placed = d.placed(id);
    let view = d.view();
    let (w, h) = placed.size;
    // Transform at 30 % about the clip's centre: its box is the middle 30 % of the clip
    let middle = [(0.35, 0.35), (0.65, 0.35), (0.65, 0.65), (0.35, 0.65)].map(|(x, y)| Vec2::new(w * x, h * y));
    let bounds = |m: &Affine, quad: &[Vec2]| {
        let s: Vec<Vec2> = quad.iter().map(|q| view.apply(m.apply(*q))).collect();
        let (x0, x1) = (s.iter().map(|p| p.x).fold(f64::INFINITY, f64::min), s.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max));
        let (y0, y1) = (s.iter().map(|p| p.y).fold(f64::INFINITY, f64::min), s.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max));
        [x0, y0, x1 - x0, y1 - y0]
    };
    let same = |a: [f64; 4], b: [f64; 4]| a.iter().zip(&b).all(|(p, q)| (p - q).abs() < 1.5);
    let want = bounds(&placed.layer, &middle);
    assert!(!same(bounds(&placed.motion, &middle), want), "Motion alone puts the box elsewhere");
    let got = d.rect("program.transform.box");
    assert!(same(got, want), "the Transform box is at {got:?}, the render puts the picture at {want:?}");
    // Motion's own box: the clip's frame through Motion alone
    d.click("effectControls.effect.motion");
    assert_eq!(d.selected_effect(), json!({"clip": id, "effect": "motion", "instance": 0}));
    let corners = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)].map(|(x, y)| Vec2::new(x, y));
    let got = d.rect("program.transform.box");
    let want = bounds(&placed.motion, &corners);
    assert!(same(got, want), "Motion's box is at {got:?}, Motion puts the clip's frame at {want:?}");
}

#[test]
fn a_double_click_on_the_covered_picture_selects_the_clip() {
    let mut d = Driver::new(Some("Effects"), None);
    let id = d.reframed_clip();
    let placed = d.placed(id);
    // low in the frame: on the picture the render covers the frame with, off Motion's frame
    let p = Vec2::new(W * 0.5, H * 0.85);
    assert!(placed.on(&placed.layer, p) && !placed.on(&placed.motion, p), "a point on the cover only");
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(2);
    let motion = json!({"clip": id, "effect": "motion", "instance": 0});
    assert_ne!(d.selected_effect(), motion);
    let s = d.view().apply(p);
    d.ok("ui.click", json!({"x": s.x, "y": s.y, "count": 2}));
    d.frames(3);
    assert_eq!(d.selected_effect(), motion, "the double-click selected the clip's Motion");
}

#[test]
fn a_comment_on_the_covered_picture_names_the_clip() {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("filmcraft-reframe-overlays-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut d = Driver::new(None, Some(dir.join("demo.fcproj").display().to_string()));
    let id = d.reframed_clip();
    let placed = d.placed(id);
    let p = Vec2::new(W * 0.5, H * 0.85);
    assert!(placed.on(&placed.layer, p) && !placed.on(&placed.motion, p), "a point on the cover only");
    d.click("program.transport.review.tool");
    assert!(d.app().ui.review_tool.is_some(), "the Comment tool is on");
    let s = d.view().apply(p);
    d.click_at(s);
    let st = d.app().ui.review_tool.clone().unwrap();
    assert_eq!(st.clip, Some(id), "the clip under the click: {st:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_adjustment_layer_keeps_motions_placement() {
    // An adjustment layer renders inside its Motion frame, with no cover: its mask outline stays
    // on Motion's placement, where a picture clip with the same Motion and Auto Reframe would be
    // scaled up.
    let mut d = Driver::new(Some("Effects"), None);
    // made 16:9 (the sequence's size before it was made 9:16), over the first shot
    d.exec("sequence.settings", json!({"width": 1920, "height": 1080}));
    let shot = d.exec("sequence.inspect", json!({}))["video"][0]["items"][0].clone();
    let (start, dur) = (shot["start"].as_i64().unwrap(), shot["duration"].as_i64().unwrap());
    let adj = d.exec("timeline.newAdjustmentClip", json!({"startTime": start, "duration": dur}))["clip"].as_u64().unwrap();
    d.exec("sequence.settings", json!({"width": 1080, "height": 1920}));
    d.exec("playhead.set", json!({"time": start + dur / 2}));
    d.exec("timeline.select", json!({"clips": [adj]}));
    d.exec("effects.apply", json!({"clips": [adj], "effect": "auto_reframe"}));
    d.frames(3);
    let placed = d.placed(adj);
    // the same clip as a picture: the cover would scale it
    let as_picture = {
        let s = &d.harness.state().session;
        let seq = s.active_sequence().unwrap();
        let mut it = seq.find_item(ClipId(adj)).unwrap().1.clone();
        it.item = seq.find_item(ClipId(shot["clip"].as_u64().unwrap())).unwrap().1.item;
        let size = (placed.size.0 as u32, placed.size.1 as u32);
        filmcraft_render::layer_matrix(&s.project, seq, &it, size, None, it.source_time_at(s.playhead()))
    };
    let view = d.view();
    let to_clip = placed.motion.inverse().unwrap();
    let shown = [(0.3, 0.4), (0.7, 0.4), (0.7, 0.6), (0.3, 0.6)].map(|(x, y)| Vec2::new(W * x, H * y));
    let path: Vec<[f64; 2]> = shown
        .iter()
        .map(|p| {
            let c = to_clip.apply(*p);
            [c.x, c.y]
        })
        .collect();
    d.exec("masks.add", json!({"clip": adj, "effect": "opacity", "shape": "bezier", "path": path}));
    d.frames(3);
    for (i, (p, v)) in shown.iter().zip(d.vertices(adj, "opacity", 0)).enumerate() {
        let want = view.apply(*p);
        assert!(far(view.apply(as_picture.apply(v)), want), "vertex {i}: as a picture, the cover would move it");
        let got = centre(d.rect(&format!("program.mask.vertex.{i}")));
        assert!(near(got, want), "vertex {i} drawn at {got:?}, Motion puts it at {want:?}");
    }
}
