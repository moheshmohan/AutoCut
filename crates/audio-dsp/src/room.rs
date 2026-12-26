//! Room impulse responses by the image method (Allen & Berkley, "Image method for efficiently
//! simulating small-room acoustics", JASA 65(4), 1979), for measuring de-reverberation.
//!
//! A shoebox room with the same reflection coefficient on every wall, set from a reverberation
//! time by Sabine's formula (α = 0.161·V / (S·RT60), β = √(1 − α)). Every image source up to the
//! response's length adds `β^reflections / (4π·d)` at its distance's delay through a Hann-windowed
//! sinc (fractional delays, after Peterson, JASA 80(5), 1986); a 30 Hz high-pass takes out the DC
//! the image sum builds up, as Allen & Berkley do. [`schroeder_rt60`], [`drr_db`] and [`c50_db`]
//! measure what came out.

use crate::biquad::{Biquad, Coeffs, FilterType};

/// Speed of sound, m/s.
pub const SPEED_OF_SOUND: f64 = 343.0;
/// Half-width of the fractional-delay kernel, samples.
const KERNEL: isize = 8;
/// Longest response made, seconds; most image sources considered.
const MAX_SECONDS: f64 = 4.0;
const MAX_IMAGES: u64 = 40_000_000;

/// A shoebox room, a source and a microphone (metres; the room's corner at the origin).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Room {
    pub size: [f64; 3],
    pub source: [f64; 3],
    pub mic: [f64; 3],
    /// Reverberation time the walls are set for, seconds.
    pub rt60: f64,
}

/// An impulse response and where its direct sound landed.
#[derive(Clone, Debug, PartialEq)]
pub struct Rir {
    pub samples: Vec<f32>,
    /// Sample of the direct sound's arrival (fractional).
    pub direct_at: f64,
    /// The direct sound alone (same length): the reference de-reverberation aims at.
    pub direct: Vec<f32>,
}

impl Room {
    /// The walls' reflection coefficient for the room's RT60 (Sabine), within 0…0.999.
    pub fn beta(&self) -> f64 {
        let [x, y, z] = self.size;
        let v = x * y * z;
        let s = 2.0 * (x * y + x * z + y * z);
        if !(v > 0.0 && s > 0.0 && self.rt60 > 0.0) {
            return 0.0;
        }
        let alpha = (0.161 * v / (s * self.rt60)).clamp(0.002, 1.0);
        (1.0 - alpha).sqrt().clamp(0.0, 0.999)
    }

    fn valid(&self) -> bool {
        let inside = |p: [f64; 3]| p.iter().zip(&self.size).all(|(c, l)| c.is_finite() && *c > 0.0 && c < l);
        self.size.iter().all(|l| l.is_finite() && (0.5..=200.0).contains(l))
            && inside(self.source)
            && inside(self.mic)
            && self.rt60.is_finite()
            && self.rt60 > 0.0
    }

    /// The impulse response at `rate`, `seconds` long (at most 4 s); `None` for a room that is
    /// not one (a size outside 0.5–200 m, a source or microphone outside it, a bad RT60 or rate).
    pub fn impulse_response(&self, rate: u32, seconds: f64) -> Option<Rir> {
        if !self.valid() || !(8_000..=192_000).contains(&rate) || !seconds.is_finite() || seconds <= 0.0 {
            return None;
        }
        let fs = f64::from(rate);
        let len = (seconds.min(MAX_SECONDS) * fs).ceil() as usize;
        let reach = len as f64 / fs * SPEED_OF_SOUND;
        let n: Vec<i64> = self.size.iter().map(|l| (reach / (2.0 * l)).ceil() as i64 + 1).collect();
        let count: u64 = n.iter().map(|k| (2 * k + 1) as u64).product::<u64>() * 8;
        if count > MAX_IMAGES {
            return None;
        }
        let beta = self.beta();
        let mut h = vec![0f64; len + KERNEL as usize + 1];
        let mut direct = vec![0f64; len + KERNEL as usize + 1];
        let mut direct_at = 0.0;
        let (nx, ny, nz) = (n[0], n[1], n[2]);
        for ix in -nx..=nx {
            for iy in -ny..=ny {
                for iz in -nz..=nz {
                    for parity in 0..8u8 {
                        let q = [i64::from(parity & 1), i64::from((parity >> 1) & 1), i64::from((parity >> 2) & 1)];
                        let idx = [ix, iy, iz];
                        let mut d2 = 0.0;
                        let mut refl = 0i64;
                        for a in 0..3 {
                            let img = (1 - 2 * q[a]) as f64 * self.source[a] + 2.0 * idx[a] as f64 * self.size[a];
                            d2 += (img - self.mic[a]).powi(2);
                            refl += (idx[a] - q[a]).abs() + idx[a].abs();
                        }
                        let d = d2.sqrt().max(1e-3);
                        let at = d / SPEED_OF_SOUND * fs;
                        if at >= len as f64 {
                            continue;
                        }
                        let gain = beta.powi(refl as i32) / (4.0 * std::f64::consts::PI * d);
                        if gain < 1e-9 {
                            continue;
                        }
                        add_kernel(&mut h, at, gain);
                        if refl == 0 {
                            add_kernel(&mut direct, at, gain);
                            direct_at = at;
                        }
                    }
                }
            }
        }
        h.truncate(len);
        direct.truncate(len);
        let c = Coeffs::design(FilterType::HighPass, fs, 30.0, std::f64::consts::FRAC_1_SQRT_2, 0.0);
        let (mut hp, mut hp_direct) = (Biquad::new(), Biquad::new());
        let samples = h.iter().map(|v| hp.tick(&c, *v) as f32).collect();
        let direct = direct.iter().map(|v| hp_direct.tick(&c, *v) as f32).collect();
        Some(Rir { samples, direct_at, direct })
    }
}

/// Add a Hann-windowed sinc centred on `at` (fractional sample) scaled by `gain`.
fn add_kernel(h: &mut [f64], at: f64, gain: f64) {
    let c = at.floor() as isize;
    for k in c - KERNEL..=c + KERNEL {
        let Ok(i) = usize::try_from(k) else { continue };
        let Some(slot) = h.get_mut(i) else { continue };
        let x = k as f64 - at;
        let sinc = if x.abs() < 1e-12 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
        let w = 0.5 + 0.5 * (std::f64::consts::PI * x / (KERNEL as f64 + 1.0)).cos();
        *slot += gain * sinc * w;
    }
}

/// Reverberation time of an impulse response from its Schroeder decay curve: the −5 to −25 dB
/// slope (T20) extended to 60 dB. `None` when the curve never falls 25 dB.
pub fn schroeder_rt60(h: &[f32], rate: u32) -> Option<f64> {
    let mut acc = 0.0f64;
    let mut edc: Vec<f64> = h
        .iter()
        .rev()
        .map(|v| {
            acc += f64::from(*v) * f64::from(*v);
            acc
        })
        .collect();
    edc.reverse();
    let total = *edc.first()?;
    if total <= 0.0 || rate == 0 {
        return None;
    }
    let db: Vec<f64> = edc.iter().map(|e| 10.0 * (e / total).max(1e-30).log10()).collect();
    let a = db.iter().position(|v| *v <= -5.0)?;
    let b = db.iter().position(|v| *v <= -25.0)?;
    // least-squares slope between them
    let pts: Vec<(f64, f64)> = (a..=b).map(|i| (i as f64 / f64::from(rate), db[i])).collect();
    let n = pts.len() as f64;
    let (sx, sy) = pts.iter().fold((0.0, 0.0), |(x, y), p| (x + p.0, y + p.1));
    let (mx, my) = (sx / n, sy / n);
    let (num, den) = pts.iter().fold((0.0, 0.0), |(u, v), p| (u + (p.0 - mx) * (p.1 - my), v + (p.0 - mx).powi(2)));
    let slope = num / den;
    (slope < 0.0).then_some(-60.0 / slope)
}

/// Direct-to-reverberant ratio (dB): the energy within ±2.5 ms of the direct sound against the
/// rest.
pub fn drr_db(h: &[f32], direct_at: f64, rate: u32) -> f64 {
    let w = (0.0025 * f64::from(rate)).round() as isize;
    let c = direct_at.round() as isize;
    let (mut d, mut r) = (0.0f64, 0.0f64);
    for (i, v) in h.iter().enumerate() {
        let e = f64::from(*v) * f64::from(*v);
        if (i as isize - c).abs() <= w { d += e } else { r += e }
    }
    10.0 * (d.max(1e-30) / r.max(1e-30)).log10()
}

/// Clarity C50 (dB): energy up to 50 ms after the direct sound against the energy after.
pub fn c50_db(h: &[f32], direct_at: f64, rate: u32) -> f64 {
    let split = direct_at + 0.05 * f64::from(rate);
    let (mut early, mut late) = (0.0f64, 0.0f64);
    for (i, v) in h.iter().enumerate() {
        let e = f64::from(*v) * f64::from(*v);
        if (i as f64) < split { early += e } else { late += e }
    }
    10.0 * (early.max(1e-30) / late.max(1e-30)).log10()
}

/// `x` convolved with `h` (direct form; `x.len() + h.len() − 1` samples), in blocks so a long
/// signal and a long response stay quick enough for tests and labs.
pub fn convolve(x: &[f32], h: &[f32]) -> Vec<f32> {
    if x.is_empty() || h.is_empty() {
        return Vec::new();
    }
    let n = x.len() + h.len() - 1;
    // FFT overlap-add
    let block = (h.len().next_power_of_two()).max(1024);
    let size = (2 * block).max((block + h.len()).next_power_of_two());
    let fft = crate::fft::Fft::new(size);
    let (mut hr, mut hi) = (vec![0f32; size], vec![0f32; size]);
    hr[..h.len()].copy_from_slice(h);
    fft.forward(&mut hr, &mut hi);
    let mut out = vec![0f64; n + size];
    let (mut re, mut im) = (vec![0f32; size], vec![0f32; size]);
    for (b, chunk) in x.chunks(block).enumerate() {
        re.fill(0.0);
        im.fill(0.0);
        re[..chunk.len()].copy_from_slice(chunk);
        fft.forward(&mut re, &mut im);
        for k in 0..size {
            let (a, bb) = (re[k], im[k]);
            re[k] = a * hr[k] - bb * hi[k];
            im[k] = a * hi[k] + bb * hr[k];
        }
        fft.inverse(&mut re, &mut im);
        let at = b * block;
        for (i, v) in re.iter().enumerate() {
            out[at + i] += f64::from(*v) / size as f64;
        }
    }
    out.truncate(n);
    out.into_iter().map(|v| v as f32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(rt60: f64) -> Room {
        Room { size: [6.0, 4.5, 3.0], source: [2.0, 2.2, 1.5], mic: [3.4, 2.6, 1.4], rt60 }
    }

    #[test]
    fn reverberation_time_follows_the_walls() {
        for rt in [0.3, 0.6, 0.9] {
            let h = room(rt).impulse_response(16_000, rt * 1.3).unwrap();
            let m = schroeder_rt60(&h.samples, 16_000).unwrap();
            println!(
                "RT60 {rt}: measured {m:.2} s, DRR {:.1} dB, C50 {:.1} dB",
                drr_db(&h.samples, h.direct_at, 16_000),
                c50_db(&h.samples, h.direct_at, 16_000)
            );
            assert!((m / rt - 1.0).abs() < 0.35, "{rt}: {m}");
        }
        // the direct sound arrives after distance / c
        let r = room(0.5);
        let d = ((r.source[0] - r.mic[0]).powi(2) + (r.source[1] - r.mic[1]).powi(2) + (r.source[2] - r.mic[2]).powi(2)).sqrt();
        let h = r.impulse_response(16_000, 0.5).unwrap();
        assert!((h.direct_at - d / SPEED_OF_SOUND * 16_000.0).abs() < 1e-6);
        assert!(c50_db(&h.samples, h.direct_at, 16_000) > c50_db(&room(0.9).impulse_response(16_000, 1.0).unwrap().samples, h.direct_at, 16_000));
    }

    #[test]
    fn hostile_rooms_are_refused() {
        let mut r = room(0.5);
        r.mic = [7.0, 1.0, 1.0];
        assert!(r.impulse_response(16_000, 0.5).is_none());
        assert!(room(f64::NAN).impulse_response(16_000, 0.5).is_none());
        assert!(room(0.5).impulse_response(0, 0.5).is_none());
        assert!(room(0.5).impulse_response(16_000, f64::INFINITY).is_none());
        let mut r = room(0.5);
        r.size = [1e9, 1.0, 1.0];
        assert!(r.impulse_response(16_000, 0.5).is_none());
        assert_eq!(schroeder_rt60(&[], 16_000), None);
        assert_eq!(convolve(&[], &[1.0]), Vec::<f32>::new());
    }

    #[test]
    fn convolution_matches_direct_form() {
        let x: Vec<f32> = (0..3000).map(|i| ((i * 7919) % 101) as f32 / 50.0 - 1.0).collect();
        let h: Vec<f32> = (0..700).map(|i| (-(i as f32) / 100.0).exp() * if i % 3 == 0 { 1.0 } else { -0.5 }).collect();
        let y = convolve(&x, &h);
        assert_eq!(y.len(), x.len() + h.len() - 1);
        for n in [0usize, 1, 699, 1500, 3698] {
            let want: f32 = (0..h.len()).filter(|k| *k <= n && n - k < x.len()).map(|k| h[k] * x[n - k]).sum();
            assert!((y[n] - want).abs() < 1e-3, "{n}: {} vs {want}", y[n]);
        }
    }
}
