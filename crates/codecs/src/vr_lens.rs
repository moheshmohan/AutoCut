//! The factory's model of an Insta360 camera's two lenses (`filmcraft_isobmff::insta360`,
//! [`FactoryLens`]) as [`FisheyeLens`]es, the lens description projects keep.
//!
//! A `FisheyeLens` has a centre, the angle at the image circle's edge and a polynomial from angle to
//! distance; the factory's model is that and a little more. What fits: its curve from angle to
//! distance (eight terms follow it to a thousandth of a degree), its centre, and most of its
//! tangential distortion, as a small shift of the centre and tilt of the lens chosen to be right
//! where the two pictures meet. What does not: the rest of the tangential distortion and the
//! difference between `fx` and `fy`, a few tenths of a degree at worst; a model with more of either
//! than [`MAX_LEFT_OUT`] is not used.
//!
//! The factory's yaw, pitch and roll are **not** used: which way they turn a lens against its picture
//! is not known (docs/360-video.md). `media.align360` measures the lenses' turn from the pictures.
//!
//! Every number comes from a file: a model whose curve does not rise steadily up to the image
//! circle's edge, or whose edge is at an angle no lens of such a camera has, is refused.

use filmcraft_isobmff::insta360::{FactoryLens, Offset};
use filmcraft_media::spherical::{FisheyeLens, MAX_POLY};

/// The angles the edge of the image circle can be at, degrees from the axis: past the seam and the
/// cross-fade round it, short of what the lens' own body hides.
const EDGE: (f64, f64) = (94.0, 120.0);
/// The image circle's radius, a share of the lens picture's side.
const CIRCLE: (f64, f64) = (0.35, 0.55);
/// Furthest `offset`'s centre of a lens may be from the factory model's, a share of the side.
const MAX_CENTRE_GAP: f64 = 0.02;
/// Largest error of the polynomial against the factory's curve, degrees.
const MAX_CURVE_ERROR: f64 = 0.02;
/// Largest error of what a [`FisheyeLens`] leaves out, degrees.
pub(crate) const MAX_LEFT_OUT: f64 = 0.5;
/// Flattest the curve may get, a share of its average slope.
const MIN_SLOPE: f64 = 0.2;
/// Angles the curve is looked at and fitted at.
const SAMPLES: usize = 256;
/// Where the two pictures meet, degrees from either axis, and how much more an error counts there.
const SEAM: (f64, f64) = (82.0, 98.0);
const SEAM_WEIGHT: f64 = 8.0;

/// `plain`'s lenses (their places in the frame, where they look and their image circles) by the
/// factory's model instead. `None` when the model cannot be used.
pub(crate) fn factory_lenses(model: &[FactoryLens; 2], offset: Option<&Offset>, plain: &[FisheyeLens]) -> Option<Vec<FisheyeLens>> {
    model.iter().enumerate().map(|(k, m)| Some(fitted(m, k, circle(m, k, offset)?, plain.get(k)?)?.lens)).collect()
}

/// The radius of lens `k`'s image circle, a share of its picture's side: `offset`'s, when it measures
/// the same canvas (its centre must then agree with the factory's), else the whole picture.
fn circle(m: &FactoryLens, k: usize, offset: Option<&Offset>) -> Option<f64> {
    let (w, h) = m.canvas;
    let Some(o) = offset.filter(|o| o.lenses.len() == 2 && (o.canvas.0 - w).abs() < 1.0 && (o.canvas.1 - h).abs() < 1.0) else { return Some(0.5) };
    let l = o.lenses.get(k)?;
    let near = (l.cx - m.cx).abs() <= MAX_CENTRE_GAP * h && (l.cy - m.cy).abs() <= MAX_CENTRE_GAP * h;
    Some(l.radius / h).filter(|r| near && (CIRCLE.0..=CIRCLE.1).contains(r))
}

/// The factory's curve from the angle to the axis (radians) to the distance from the centre (shares
/// of the picture's side), without the tangential distortion and with one focal length.
struct Curve {
    xi: f64,
    f: f64,
    k: [f64; 3],
}

impl Curve {
    fn of(m: &FactoryLens) -> Self {
        Curve { xi: m.xi, f: (m.fx + m.fy) / 2.0 / m.canvas.1, k: m.radial }
    }
    /// The distance on the flat picture, before the lens bends it.
    fn flat(&self, a: f64) -> f64 {
        a.sin() / (self.xi + a.cos())
    }
    fn at(&self, a: f64) -> f64 {
        let r = self.flat(a);
        let q = r * r;
        self.f * r * (1.0 + q * (self.k[0] + q * (self.k[1] + q * self.k[2])))
    }
    fn slope(&self, a: f64) -> f64 {
        let q = self.flat(a).powi(2);
        let bend = 1.0 + q * (3.0 * self.k[0] + q * (5.0 * self.k[1] + q * 7.0 * self.k[2]));
        self.f * bend * (self.xi * a.cos() + 1.0) / (self.xi + a.cos()).powi(2)
    }
    /// The angle whose distance is `radius`, the curve rising steadily up to it.
    fn edge(&self, radius: f64) -> Option<f64> {
        let step = EDGE.1.to_radians() / SAMPLES as f64;
        let top = (1..=SAMPLES).map(|i| step * i as f64).take_while(|a| self.slope(*a) > 0.0).find(|a| self.at(*a) >= radius)?;
        let (mut lo, mut hi) = (top - step, top);
        for _ in 0..60 {
            let mid = (lo + hi) / 2.0;
            if self.at(mid) < radius { lo = mid } else { hi = mid }
        }
        let rising = (0..=SAMPLES).all(|i| self.slope(hi * i as f64 / SAMPLES as f64) >= MIN_SLOPE * radius / hi);
        (rising && (EDGE.0.to_radians()..=EDGE.1.to_radians()).contains(&hi)).then_some(hi)
    }
}

struct Fitted {
    lens: FisheyeLens,
    /// The largest error of the curve and of what is left out, degrees.
    #[cfg_attr(not(test), allow(dead_code))]
    error: f64,
}

/// Lens `k` of the factory's model as a [`FisheyeLens`] with the image circle's radius `radius`.
fn fitted(m: &FactoryLens, k: usize, radius: f64, plain: &FisheyeLens) -> Option<Fitted> {
    let curve = Curve::of(m);
    let edge = curve.edge(radius)?;
    let angles: Vec<f64> = (1..=SAMPLES).map(|i| edge * i as f64 / SAMPLES as f64).collect();

    // the curve: errors counted as angles (a distance over the slope there)
    let rows: Vec<([f64; MAX_POLY], f64)> = angles
        .iter()
        .map(|a| {
            let w = radius / curve.slope(*a);
            let mut p = w;
            let row = std::array::from_fn(|_| {
                p *= a / edge;
                p
            });
            (row, w * curve.at(*a) / radius)
        })
        .collect();
    let poly = least_squares(&rows)?;
    let curve_error = rows.iter().map(|(row, y)| (row.iter().zip(&poly).map(|(r, c)| r * c).sum::<f64>() - y).abs()).fold(0.0, f64::max);
    // (the fitted curve itself rises too, wherever it is read)
    let value = |t: f64| poly.iter().rev().fold(0.0, |acc, c| (acc + c) * t);
    let rising = (0..4 * SAMPLES).all(|i| value((i + 1) as f64 / (4 * SAMPLES) as f64) > value(i as f64 / (4 * SAMPLES) as f64));

    // The tangential distortion moves a point f·r²·(3·(p·e) outwards, p×e round the centre), e the
    // point's bearing. A shift of the centre moves it by the shift; a tilt of the lens by its
    // slope·tilt outwards and distance / tan(angle)·tilt round. Both are along p, so each axis is
    // fitted for one unit of p and scaled.
    let rows: Vec<([f64; 2], f64)> = angles
        .iter()
        .flat_map(|a| {
            let w = if (SEAM.0..=SEAM.1).contains(&a.to_degrees()) { SEAM_WEIGHT } else { 1.0 };
            let (slope, round, r2) = (curve.slope(*a), curve.at(*a) / a.sin().max(1e-9), curve.flat(*a).powi(2) * curve.f);
            [([w / slope, w], w * 3.0 * r2 / slope), ([w / round, w * a.cos()], w * r2 / round)]
        })
        .collect();
    let [shift, tilt] = least_squares(&rows)?;
    let left = angles.iter().zip(rows.as_chunks::<2>().0).map(|(a, r)| {
        let w = if (SEAM.0..=SEAM.1).contains(&a.to_degrees()) { SEAM_WEIGHT } else { 1.0 };
        r.iter().map(|(c, y)| ((c[0] * shift + c[1] * tilt - y) / w).abs()).fold(0.0, f64::max)
    });
    let [p1, p2] = m.tangential;
    let tangential = left.fold(0.0, f64::max) * p1.hypot(p2);
    let focal = (m.fx - m.fy).abs() / (m.fx + m.fy);
    let oval = angles.iter().map(|a| curve.at(*a) / curve.slope(*a) * focal).fold(0.0, f64::max);

    let left_out = (tangential + oval).to_degrees();
    if !(rising && curve_error.to_degrees() <= MAX_CURVE_ERROR && left_out <= MAX_LEFT_OUT) {
        return None;
    }
    let [cx, cy] = m.centre(k);
    let lens = FisheyeLens {
        cx: cx + shift * p2,
        cy: cy + shift * p1,
        radius,
        half_fov: edge.to_degrees(),
        poly: poly.to_vec(),
        // (a point moved right on the picture is a lens turned left)
        yaw: plain.yaw - (tilt * p2).to_degrees(),
        pitch: plain.pitch + (tilt * p1).to_degrees(),
        ..plain.clone()
    };
    Some(Fitted { lens, error: curve_error.to_degrees() + left_out })
}

/// The `x` with the smallest Σ (row·x − y)², by orthogonal columns (modified Gram–Schmidt).
/// `None` when the columns do not tell the unknowns apart or a number is not finite.
fn least_squares<const N: usize>(rows: &[([f64; N], f64)]) -> Option<[f64; N]> {
    let mut a: Vec<[f64; N]> = rows.iter().map(|r| r.0).collect();
    let mut y: Vec<f64> = rows.iter().map(|r| r.1).collect();
    let mut upper = [[0.0; N]; N];
    let mut rhs = [0.0; N];
    for j in 0..N {
        let before = rows.iter().map(|r| r.0[j] * r.0[j]).sum::<f64>().sqrt();
        let norm = a.iter().map(|r| r[j] * r[j]).sum::<f64>().sqrt();
        if !(norm.is_finite() && norm > before * 1e-12) {
            return None;
        }
        for r in &mut a {
            r[j] /= norm;
        }
        upper[j][j] = norm;
        for c in j + 1..N {
            let d = a.iter().map(|r| r[j] * r[c]).sum::<f64>();
            upper[j][c] = d;
            for r in &mut a {
                r[c] -= d * r[j];
            }
        }
        rhs[j] = a.iter().zip(&y).map(|(r, y)| r[j] * y).sum();
        for (r, y) in a.iter().zip(&mut y) {
            *y -= rhs[j] * r[j];
        }
    }
    let mut x = [0.0; N];
    for j in (0..N).rev() {
        x[j] = (rhs[j] - (j + 1..N).map(|c| upper[j][c] * x[c]).sum::<f64>()) / upper[j][j];
    }
    x.iter().all(|v| v.is_finite()).then_some(x)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use filmcraft_isobmff::insta360::{parse_factory_lens, parse_offset};

    /// An invented calibration, as `filmcraft_isobmff`'s tests have it.
    pub(crate) const FACTORY: &str = "2_1.850000_2950.000_2953.000_2010.250_1985.750_0.300_-0.500_89.900_0.000000_0.000000_0.000000_0.25000000_1.40000000_-2.60000000_-0.00200000_0.00150000_8000_4000_113_1.870000_2962.000_2960.000_6020.500_1990.250_-0.400_-0.200_90.100_0.001000_0.000500_-0.030000_0.24000000_1.45000000_-2.70000000_0.00120000_0.00080000_8000_4000_113_1000";
    const OFFSET: &str = "2_1980.500_2010.250_1985.750_0.300_-0.500_89.900_1978.250_6020.500_1990.250_-0.400_-0.200_90.100_8000_4000_1137";

    fn plain(k: usize) -> FisheyeLens {
        let yaw = if k == 0 { 180.0 } else { 0.0 };
        FisheyeLens { rect: [k as f64 * 0.5, 0.0, 0.5, 1.0], cx: 0.5, cy: 0.5, radius: 0.49, half_fov: 97.5, poly: vec![], yaw, pitch: 0.0, roll: 0.0 }
    }

    /// Where the factory's model puts a direction (right, down, along the lens) in lens `k`'s
    /// picture, shares of its side.
    fn seen(m: &FactoryLens, k: usize, d: [f64; 3]) -> [f64; 2] {
        let (c, p) = (m.centre(k), m.project(d));
        [c[0] + (p[0] - m.cx) / m.canvas.1, c[1] + (p[1] - m.cy) / m.canvas.1]
    }

    /// Where a fitted lens puts it: the renderer's maths (`filmcraft_render::vr::LensPx::locate`; an
    /// engine test holds the renderer itself against the factory's model).
    fn placed(l: &FisheyeLens, k: usize, d: [f64; 3]) -> [f64; 2] {
        // the lens's own turn against the plain one: yaw right, then pitch up
        let (sy, cy) = (l.yaw - plain(k).yaw).to_radians().sin_cos();
        let (sp, cp) = l.pitch.to_radians().sin_cos();
        let (x, z) = (cy * d[0] - sy * d[2], sy * d[0] + cy * d[2]);
        let (y, z) = (cp * d[1] + sp * z, cp * z - sp * d[1]);
        let t = z.clamp(-1.0, 1.0).acos().to_degrees() / l.half_fov;
        let r = l.radius * l.poly.iter().rev().fold(0.0, |acc, c| (acc + c) * t);
        let s = x.hypot(y).max(1e-12);
        [l.cx + r * x / s, l.cy + r * y / s]
    }

    #[test]
    fn the_factorys_lenses_are_held_to_a_fraction_of_a_degree() {
        let model = parse_factory_lens(FACTORY).unwrap();
        let offset = parse_offset(OFFSET);
        let lenses = factory_lenses(&model, offset.as_ref(), &[plain(0), plain(1)]).unwrap();
        for (k, (l, m)) in lenses.iter().zip(&model).enumerate() {
            assert_eq!(*l, l.sanitized(), "kept as it is by a project");
            let f = fitted(m, k, circle(m, k, offset.as_ref()).unwrap(), &plain(k)).unwrap();
            let curve = Curve::of(m);
            let (mut worst, mut seam, mut plain_seam) = (0.0f64, 0.0f64, 0.0f64);
            for step in 1..=199 {
                let deg = f64::from(step) * 0.5;
                if deg > l.half_fov {
                    break;
                }
                let a = deg.to_radians();
                for b in 0..72 {
                    let (sb, cb) = (f64::from(b) * 5.0).to_radians().sin_cos();
                    let d = [a.sin() * cb, a.sin() * sb, a.cos()];
                    let p = seen(m, k, d);
                    // the distance between two places in the picture as an angle seen from the lens
                    let off = |q: [f64; 2]| {
                        let (ex, ey) = (q[0] - p[0], q[1] - p[1]);
                        ((ex * cb + ey * sb) / curve.slope(a)).hypot((ey * cb - ex * sb) * a.sin() / curve.at(a)).to_degrees()
                    };
                    let e = off(placed(l, k, d));
                    worst = worst.max(e);
                    if (84.0..=96.0).contains(&deg) {
                        seam = seam.max(e);
                        let today = FisheyeLens { cx: m.centre(k)[0], cy: m.centre(k)[1], radius: l.radius, poly: vec![1.0], ..plain(k) };
                        plain_seam = plain_seam.max(off(placed(&today, k, d)));
                    }
                }
            }
            assert!(worst < 0.36 && seam < 0.16, "lens {k}: {worst:.3}° anywhere, {seam:.3}° at the seam");
            assert!(worst <= f.error * 1.05, "the error is said: {worst:.3}° of {:.3}°", f.error);
            assert!(plain_seam > 1.0, "an equidistant lens is {plain_seam:.3}° off there");
        }
    }

    /// Whatever the numbers are, the lens is one whose picture gets steadily further from the
    /// centre up to an edge past the seam, or there is none.
    #[test]
    fn implausible_factory_lenses_are_refused() {
        let good = parse_factory_lens(FACTORY).unwrap();
        let plains = [plain(0), plain(1)];
        let fit = |m: [FactoryLens; 2], offset: Option<&str>| factory_lenses(&m, offset.and_then(parse_offset).as_ref(), &plains);
        assert!(fit(good, Some(OFFSET)).is_some());
        // without `offset`, or with one of another canvas, the circles fill their pictures
        assert_eq!(fit(good, None).unwrap()[0].radius, 0.5);
        assert_eq!(fit(good, Some(&OFFSET.replace("_8000_4000_", "_4000_2000_"))).unwrap()[1].radius, 0.5);
        // `offset` saying something else about the same canvas: one of them is damaged
        assert_eq!(fit(good, Some(&OFFSET.replace("_2010.250_", "_2210.250_"))), None);
        assert_eq!(fit(good, Some(&OFFSET.replace("_1980.500_", "_980.500_"))), None);
        // a curve that falls, one that never reaches the edge, one that reaches it before the seam
        assert_eq!(fit([FactoryLens { radial: [-3.0, 0.0, 0.0], ..good[0] }, good[1]], None), None);
        assert_eq!(fit([good[0], FactoryLens { fx: 900.0, fy: 900.0, ..good[1] }], None), None);
        assert_eq!(fit([FactoryLens { fx: 6000.0, fy: 6000.0, ..good[0] }, good[1]], None), None);
        // more of what a FisheyeLens cannot hold than is let through
        assert_eq!(fit([FactoryLens { tangential: [0.05, 0.0], ..good[0] }, good[1]], None), None);
        assert_eq!(fit([FactoryLens { fy: good[0].fx * 1.04, ..good[0] }, good[1]], None), None);
        // the corners of what the parser lets through
        let mut lenses = 0;
        for xi in [1.000_001, 1.5, 3.0, 10.0] {
            for f in [200.0, 1700.0, 2700.0, 5700.0, 19_000.0, 80_000.0] {
                for k1 in [-100.0, -0.2, 0.0, 0.2, 100.0] {
                    for k3 in [-100.0, 0.0, 100.0] {
                        let m = FactoryLens { xi, fx: f, fy: f, radial: [k1, 0.0, k3], ..good[0] };
                        let Some(l) = fit([m, good[1]], None) else { continue };
                        lenses += 1;
                        let l = &l[0];
                        assert_eq!(*l, l.sanitized(), "{m:?}");
                        let at = |t: f64| l.poly.iter().rev().fold(0.0, |acc, c| (acc + c) * t);
                        assert!((1..=1000).all(|i| at(f64::from(i) / 1000.0) > at(f64::from(i - 1) / 1000.0)), "{m:?}");
                        assert!((at(1.0) - 1.0).abs() < 1e-3 && (94.0..=120.0).contains(&l.half_fov), "{m:?}");
                    }
                }
            }
        }
        assert!(lenses > 3, "{lenses} of them are lenses");
    }
}
