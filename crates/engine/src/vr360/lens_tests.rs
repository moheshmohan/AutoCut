//! An Insta360 recording's lenses by the camera's factory calibration (`media.vrProperties` ▸
//! `lensModel`): an invented camera photographs an invented scene through its factory model, and
//! AutoCut opens the photo.

use super::*;
use filmcraft_isobmff::insta360::{FactoryLens, MAGIC, RECORD_INFO, parse_factory_lens};
use filmcraft_render::Image;
use filmcraft_render::vr::SourceModel;

/// An invented calibration of the shape a camera writes (as `filmcraft_isobmff`'s tests have it).
const FACTORY: &str = "2_1.850000_2950.000_2953.000_2010.250_1985.750_0.300_-0.500_89.900_0.000000_0.000000_0.000000_0.25000000_1.40000000_-2.60000000_-0.00200000_0.00150000_8000_4000_113_1.870000_2962.000_2960.000_6020.500_1990.250_-0.400_-0.200_90.100_0.001000_0.000500_-0.030000_0.24000000_1.45000000_-2.70000000_0.00120000_0.00080000_8000_4000_113_1000";
const OFFSET: &str = "2_1980.500_2010.250_1985.750_0.300_-0.500_89.900_1978.250_6020.500_1990.250_-0.400_-0.200_90.100_8000_4000_1137";
/// The photo's height; it is twice as wide.
const SIDE: usize = 640;

/// A direction in lens `k`'s own terms (right, down, out of the lens) in the world's (right, up,
/// ahead): the first lens looks back.
fn world(k: usize, [x, y, z]: [f64; 3]) -> [f64; 3] {
    if k == 0 { [-x, -y, -z] } else { [x, -y, z] }
}

/// Where the factory's model puts a lens's direction, in pixels of the whole photo.
fn seen(m: &FactoryLens, d: [f64; 3]) -> [f64; 2] {
    m.project(d).map(|v| v * SIDE as f64 / m.canvas.1)
}

/// How bright the scene is in a direction: fine enough that the seam shows a slip of a degree, and
/// without a repeat round the horizon.
fn scene([x, y, z]: [f64; 3]) -> f32 {
    let v = 0.45 + 0.13 * (21.0 * x + 4.0 * z).sin() + 0.13 * (19.0 * y - 7.0 * x).sin() + 0.13 * (23.0 * z + 5.0 * y).sin();
    v as f32
}

/// The photo the camera takes of the scene.
fn photo() -> Image {
    let model = parse_factory_lens(FACTORY).unwrap();
    let mut img = Image::new(SIDE * 2, SIDE);
    for (i, px) in img.px.chunks_mut(4).enumerate() {
        let p = [(i % (SIDE * 2)) as f64 + 0.5, (i / (SIDE * 2)) as f64 + 0.5];
        let k = usize::from(p[0] >= SIDE as f64);
        let m = &model[k];
        let centre = seen(m, [0.0, 0.0, 1.0]);
        // the direction seen at p: from an even lens's, moved until the model puts it there
        let mut q = p;
        let mut d = [0.0, 0.0, 1.0];
        for _ in 0..12 {
            let (x, y) = (q[0] - centre[0], q[1] - centre[1]);
            let r = x.hypot(y).max(1e-9);
            let (s, c) = (r / (SIDE as f64 * 0.5) * 100f64.to_radians()).min(2.0).sin_cos();
            d = [s * x / r, s * y / r, c];
            let e = seen(m, d);
            q = [q[0] + p[0] - e[0], q[1] + p[1] - e[1]];
        }
        let v = if (p[0] - centre[0]).hypot(p[1] - centre[1]) < SIDE as f64 * 0.4951 { scene(world(k, d)) } else { 0.0 };
        px.copy_from_slice(&[v, v, v, 1.0]);
    }
    img
}

/// The photo as the camera's file, its metadata `info`.
fn file(img: &Image, info: &[u8]) -> Vec<u8> {
    let mut f = filmcraft_export::still::encode(img, filmcraft_export::still::StillFormat::Jpeg, 8).unwrap();
    let start = f.len();
    let head: Vec<u8> = RECORD_INFO.to_le_bytes().into_iter().chain((info.len() as u32).to_le_bytes()).collect();
    f.extend_from_slice(info);
    f.extend_from_slice(&head);
    let index: Vec<u8> = head.iter().copied().chain([0u8; 24]).collect();
    f.extend_from_slice(&index);
    f.extend_from_slice(&0u16.to_le_bytes());
    f.extend_from_slice(&(index.len() as u32).to_le_bytes());
    f.extend_from_slice(&[0u8; 32]);
    f.extend_from_slice(&((f.len() - start + 40) as u32).to_le_bytes());
    f.extend_from_slice(&3u32.to_le_bytes());
    f.extend_from_slice(MAGIC);
    f
}

/// One text field of the metadata (field numbers from 16 take two bytes, lengths from 128 too).
fn field(n: usize, s: &str) -> Vec<u8> {
    let varint = |mut v: usize| {
        let mut out = Vec::new();
        while v > 127 {
            out.push((v & 127 | 128) as u8);
            v >>= 7;
        }
        out.push(v as u8);
        out
    };
    [varint(n << 3 | 2), varint(s.len()), s.as_bytes().to_vec()].concat()
}

struct Imported {
    s: Session,
    item: ItemId,
    dir: std::path::PathBuf,
}

impl Drop for Imported {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Imported {
    fn new(name: &str, factory: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("fc-lens-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let info = [field(2, "Insta360 X5"), field(5, OFFSET), field(54, factory)].concat();
        let path = dir.join("IMG_20260101_120000_00_001.insp");
        std::fs::write(&path, file(&photo(), &info)).unwrap();
        let mut s = Session::default();
        let r = s.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap();
        let item = ItemId(r["items"][0].as_u64().unwrap());
        Imported { s, item, dir }
    }
    fn props(&mut self, mut p: Value) -> Result<Value> {
        p["items"] = json!([self.item.0]);
        self.s.execute(PROPS_CMD, p).map(|r| r["items"][0]["vr"].clone())
    }
    fn align(&mut self) -> Value {
        self.s.execute(ALIGN_CMD, json!({"items": [self.item.0], "frames": 1})).unwrap()["items"][0].clone()
    }
    fn vr(&self) -> Spherical {
        self.s.project.vr_of(self.item).cloned().unwrap()
    }
}

#[test]
fn a_recordings_lenses_are_read_by_the_model_asked_for() {
    let mut p = Imported::new("switch", FACTORY);
    // a new import: today's lenses, until the factory's are shown to match the pictures better
    let plain = p.vr();
    let Projection::DualFisheye { lenses } = &plain.projection else { panic!("{plain:?}") };
    assert!(lenses.iter().all(|l| l.poly.is_empty() && l.half_fov == 97.5 && l.pitch == 0.0), "{lenses:?}");
    assert_eq!((lenses[0].yaw, lenses[1].yaw), (180.0, 0.0));
    assert_eq!(p.props(json!({})).unwrap()["lensModel"], "equidistant");

    let vr = p.props(json!({"lensModel": "factory", "seamFlow": false})).unwrap();
    assert_eq!((&vr["lensModel"], &vr["seamFlow"]), (&json!("factory"), &json!(false)));
    let factory = p.vr();
    // what the project keeps puts every direction where the factory's own model does
    let size = (SIDE * 2, SIDE);
    let model = parse_factory_lens(FACTORY).unwrap();
    let SourceModel::DualFisheye { lenses, .. } = SourceModel::new(&factory, size) else { panic!() };
    let SourceModel::DualFisheye { lenses: before, .. } = SourceModel::new(&plain, size) else { panic!() };
    let per_degree = SIDE as f64 / 200.0;
    for k in 0..2 {
        let (mut worst, mut was) = (0.0f64, 0.0f64);
        for a in (1..=98).map(|a| f64::from(a).to_radians()) {
            for b in (0..360).step_by(15).map(|b| f64::from(b).to_radians()) {
                let d = [a.sin() * b.cos(), a.sin() * b.sin(), a.cos()];
                let e = seen(&model[k], d);
                let off = |l: &filmcraft_render::vr::LensPx| l.locate(world(k, d)).1.map(|p| (p.0 - e[0]).hypot(p.1 - e[1]) / per_degree);
                worst = worst.max(off(&lenses[k]).expect("inside the circle"));
                was = was.max(off(&before[k]).unwrap_or(0.0));
            }
        }
        assert!(worst < 0.4, "lens {k}: {worst:.2}°");
        assert!(was > 1.5, "lens {k}: an equidistant lens is {was:.2}° off");
    }

    // and back: exactly as it was, the seam's own switch kept
    p.props(json!({"lensModel": "equidistant"})).unwrap();
    assert_eq!(p.vr(), Spherical { seam_flow: false, ..plain });
    p.s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(p.vr(), factory, "one undo step");
    // a project keeps its lenses, whatever a later version reads from the file
    let saved = serde_json::to_string(&p.s.project).unwrap();
    let opened: filmcraft_project::Project = serde_json::from_str(&saved).unwrap();
    let kept = opened.vr_of(p.item).unwrap();
    let (Projection::DualFisheye { lenses: kept }, Projection::DualFisheye { lenses: had }) = (&kept.projection, &factory.projection) else { panic!() };
    let values = |l: &filmcraft_media::spherical::FisheyeLens| [vec![l.cx, l.cy, l.radius, l.half_fov, l.yaw, l.pitch, l.roll], l.poly.clone()].concat();
    for (k, h) in kept.iter().zip(had) {
        let (k, h) = (values(k), values(h));
        // (JSON's last digit may round)
        assert!(k.len() == h.len() && k.iter().zip(&h).all(|(a, b)| (a - b).abs() < 1e-12), "{k:?} {h:?}");
    }

    assert!(p.props(json!({"lensModel": "best"})).unwrap_err().to_string().contains("lensModel"));
}

#[test]
fn the_factorys_lenses_meet_better_at_the_seam() {
    let mut p = Imported::new("seam", FACTORY);
    let mut run = |lens: &str| {
        p.props(json!({"lensModel": lens})).unwrap();
        let from = p.vr();
        let r = p.align();
        assert_eq!((&r["lensModel"], &r["aligned"], &r["seen"]), (&json!(lens), &json!(true), &json!(1.0)), "{r}");
        let f = |k: &str| r[k].as_f64().unwrap();
        (from, p.vr(), [f("seamBefore"), f("seamAfter"), f("mismatchBefore"), f("mismatchAfter")])
    };
    let (_, _, plain) = run("equidistant");
    let (from, to, factory) = run("factory");
    assert!((0..4).all(|i| factory[i] < plain[i]), "{factory:?} against {plain:?}");
    // the pictures were taken through the factory's lenses, looking straight back and ahead: there
    // is next to nothing for the alignment to find, and it leaves the calibration alone
    let (Projection::DualFisheye { lenses: from }, Projection::DualFisheye { lenses: to }) = (&from.projection, &to.projection) else { panic!() };
    assert_eq!(from[1], to[1]);
    assert_eq!((from[0].half_fov, &from[0].poly), (to[0].half_fov, &to[0].poly));
    assert!((from[0].yaw - to[0].yaw).abs() < 0.3 && (from[0].pitch - to[0].pitch).abs() < 0.3, "{from:?} {to:?}");
    // choosing a model starts the alignment afresh: no turn is counted twice
    let (again, _, _) = run("factory");
    let Projection::DualFisheye { lenses: again } = &again.projection else { panic!() };
    assert_eq!(from, again);
}

#[test]
fn a_damaged_factory_model_leaves_the_lenses_as_they_were() {
    for bad in ["", "2_nan", &FACTORY.replace("_2950.000_2953.000_", "_950.000_953.000_"), &FACTORY.replace("_-2.60000000_", "_-26.0_")] {
        let mut p = Imported::new("damaged", bad);
        let before = p.vr();
        let e = p.props(json!({"lensModel": "factory"})).unwrap_err().to_string();
        assert!(e.contains("factory lens model"), "{e}");
        assert_eq!(p.vr(), before);
        assert_eq!(p.props(json!({"lensModel": "equidistant"})).unwrap()["lensModel"], "equidistant");
    }
    // media that is not from such a camera has neither
    let mut s = tests_support::demo_360();
    let (_, item) = tests_support::first_clip(&s);
    for m in ["factory", "equidistant"] {
        assert!(s.execute(PROPS_CMD, json!({"items": [item.0], "lensModel": m})).is_err());
    }
}
