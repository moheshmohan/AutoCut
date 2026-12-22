//! The trailer Insta360 cameras append to their files (`.insv` video, `.lrv` low-resolution
//! proxies, `.insp` photos), after the MP4 boxes (in the files we have, inside a top-level `inst`
//! box that runs to the end of the file).
//!
//! There is no public specification. The layout below was read from the files themselves
//! (Insta360 X5 footage, firmware 1.11), never from Insta360's software:
//!
//! - The file ends with 72 bytes: 32 zero bytes, the trailer's length (u32, little-endian,
//!   counted back from the end of the file), its version (u32 LE; 3) and the 32 ASCII characters
//!   `8db42d694ccc418790edff439fe026bf`.
//! - Just before them is the record index: its data, then its 6-byte header — a u16 id (0) and the
//!   data's length (u32), both little-endian. The index is a table of 10-byte entries: the record's
//!   id (u16), length (u32) and offset from the trailer's first byte (u32); all-zero entries pad it.
//! - Record `0x101` is the camera's metadata, a protocol buffer: 1 serial number, 2 camera model,
//!   3 firmware, 5 and 17 the lens calibration ("offset"), 7 the recording's start as the number
//!   yyyymmddhhmmss, 19 the recorded picture size of one lens ({1 width, 2 height}), 20 the frame
//!   rate, 22 the shooting mode, 27 the sensor's size, 54 and 56 fuller per-lens models.
//! - Record 2 is a thumbnail. Record 3 is the motion sensor, about 1000 samples a second of 20
//!   bytes: a u64 timestamp in microseconds, then six u16 values, offset-binary (32768 is zero),
//!   all little-endian — the accelerometer's three axes (1024 a g) and the gyroscope's same three
//!   (16.4 a degree a second). Record 4 has one 16-byte entry a picture: when its exposure
//!   started on the same microsecond clock (u64) and how long it was (f64 seconds). The others are
//!   not described here.
//!
//! Every number is from a file, so every one is checked: lengths against the file, offsets against
//! the trailer, varints to ten bytes, strings capped. A file without a valid trailer simply has
//! none ([`read_trailer`] gives `None`).

use crate::source::ByteSource;

/// The magic at the very end of an Insta360 file.
pub const MAGIC: &[u8; 32] = b"8db42d694ccc418790edff439fe026bf";
/// Bytes of the footer: padding, length, version, magic.
const FOOTER: u64 = 72;
/// Most index entries read.
const MAX_RECORDS: usize = 256;
/// Largest metadata record read, bytes.
const MAX_INFO: u32 = 1 << 20;
/// Longest string kept from the metadata.
const MAX_STR: usize = 4096;

/// Record ids.
pub const RECORD_INFO: u16 = 0x101;
pub const RECORD_THUMBNAIL: u16 = 0x2;
pub const RECORD_MOTION: u16 = 0x3;
pub const RECORD_EXPOSURE: u16 = 0x4;

/// One record of the trailer: where its data is in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub id: u16,
    /// Absolute file offset of the data.
    pub offset: u64,
    pub len: u32,
}

/// The trailer of an Insta360 file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trailer {
    pub version: u32,
    /// Absolute file offset of the trailer's first byte.
    pub start: u64,
    pub records: Vec<Record>,
}

impl Trailer {
    pub fn record(&self, id: u16) -> Option<Record> {
        self.records.iter().copied().find(|r| r.id == id)
    }
}

/// The trailer at the end of `src`, if it has a valid one.
pub fn read_trailer(src: &dyn ByteSource) -> Option<Trailer> {
    let len = src.len();
    if len < FOOTER + 6 {
        return None;
    }
    let mut foot = [0u8; FOOTER as usize];
    src.read_at(len - FOOTER, &mut foot).ok()?;
    if foot.get(40..72)? != MAGIC.as_slice() {
        return None;
    }
    let u32le = |b: &[u8], at: usize| -> Option<u32> { Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?)) };
    let total = u64::from(u32le(&foot, 32)?);
    let version = u32le(&foot, 36)?;
    if total < FOOTER + 6 || total > len {
        return None;
    }
    let start = len - total;
    let mut hdr = [0u8; 6];
    src.read_at(len - FOOTER - 6, &mut hdr).ok()?;
    let index_len = u64::from(u32le(&hdr, 2)?);
    let index_at = (len - FOOTER - 6).checked_sub(index_len).filter(|&a| a >= start)?;
    let n = usize::try_from(index_len / 10).ok()?.min(MAX_RECORDS);
    let mut index = vec![0u8; n * 10];
    src.read_at(index_at, &mut index).ok()?;
    let mut records = Vec::new();
    for e in index.as_chunks::<10>().0 {
        let id = u16::from_le_bytes([e[0], e[1]]);
        let rlen = u32le(e, 2)?;
        let off = u64::from(u32le(e, 6)?);
        if id == 0 && rlen == 0 {
            continue;
        }
        let offset = start.checked_add(off)?;
        // a record must lie inside the trailer, before the index
        if offset.checked_add(u64::from(rlen)).is_none_or(|end| end > index_at) {
            continue;
        }
        records.push(Record { id, offset, len: rlen });
    }
    Some(Trailer { version, start, records })
}

/// The bytes of one record (`None` when it is larger than `cap` or cannot be read).
pub fn read_record(src: &dyn ByteSource, r: Record, cap: u32) -> Option<Vec<u8>> {
    if r.len > cap {
        return None;
    }
    let mut buf = vec![0u8; usize::try_from(r.len).ok()?];
    src.read_at(r.offset, &mut buf).ok()?;
    Some(buf)
}

/// Bytes of one motion-sensor sample.
pub const MOTION_SAMPLE: usize = 20;
/// Most motion samples kept (after averaging; nearly three hours at 200 a second).
pub const MAX_MOTION_SAMPLES: usize = 2_000_000;
/// Motion bytes read at a time.
const MOTION_CHUNK: usize = MOTION_SAMPLE * 32_768;

/// One reading of the motion sensor (or the mean of a few), in the sensor's counts with the
/// offset removed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    /// Microseconds, on the clock the exposure times use.
    pub us: u64,
    /// Accelerometer, 1024 a g (at rest it measures gravity).
    pub accel: [f32; 3],
    /// Gyroscope about the same axes, 16.4 a degree a second.
    pub gyro: [f32; 3],
}

/// The motion-sensor stream, every `mean` consecutive samples averaged into one (1: all of them),
/// in the camera's order. `None` without a trailer or a motion record.
pub fn read_motion(src: &dyn ByteSource, mean: usize) -> Option<Vec<Motion>> {
    let r = read_trailer(src)?.record(RECORD_MOTION)?;
    let mean = mean.clamp(1, 1000);
    let total = usize::try_from(r.len).ok()? / MOTION_SAMPLE * MOTION_SAMPLE;
    let mut out = Vec::with_capacity((total / MOTION_SAMPLE / mean).min(MAX_MOTION_SAMPLES));
    let mut group: Vec<Motion> = Vec::with_capacity(mean);
    let mut buf = vec![0u8; MOTION_CHUNK.min(total)];
    let mut at = 0usize;
    while at < total && out.len() < MAX_MOTION_SAMPLES {
        let n = MOTION_CHUNK.min(total - at);
        let chunk = buf.get_mut(..n)?;
        src.read_at(r.offset.checked_add(u64::try_from(at).ok()?)?, chunk).ok()?;
        at += n;
        for s in chunk.as_chunks::<MOTION_SAMPLE>().0 {
            let us = u64::from_le_bytes(s[..8].try_into().ok()?);
            let v = |k: usize| f32::from(u16::from_le_bytes([s[8 + 2 * k], s[9 + 2 * k]])) - 32768.0;
            group.push(Motion { us, accel: [v(0), v(1), v(2)], gyro: [v(3), v(4), v(5)] });
            if group.len() == mean {
                out.push(average(&group));
                group.clear();
            }
        }
    }
    if !group.is_empty() && out.len() < MAX_MOTION_SAMPLES {
        out.push(average(&group));
    }
    Some(out)
}

fn average(g: &[Motion]) -> Motion {
    let n = g.len().max(1) as f32;
    let mut m = Motion { us: g.first().map_or(0, |s| s.us), accel: [0.0; 3], gyro: [0.0; 3] };
    for s in g {
        for c in 0..3 {
            m.accel[c] += s.accel[c] / n;
            m.gyro[c] += s.gyro[c] / n;
        }
    }
    // the middle of the group
    if let (Some(a), Some(b)) = (g.first(), g.last()) {
        m.us = a.us.saturating_add(b.us.saturating_sub(a.us) / 2);
    }
    m
}

/// When the first picture's exposure started (microseconds, the motion sensor's clock) and how
/// long it was (seconds), from the exposure record. `None` without one.
pub fn first_exposure(src: &dyn ByteSource) -> Option<(u64, f64)> {
    let r = read_trailer(src)?.record(RECORD_EXPOSURE)?;
    if r.len < 16 {
        return None;
    }
    let mut b = [0u8; 16];
    src.read_at(r.offset, &mut b).ok()?;
    let us = u64::from_le_bytes(b[..8].try_into().ok()?);
    let secs = f64::from_le_bytes(b[8..].try_into().ok()?);
    Some((us, if secs.is_finite() { secs.clamp(0.0, 1.0) } else { 0.0 }))
}

/// What the metadata record says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    pub serial: String,
    /// `Insta360 X5`, …
    pub camera: String,
    pub firmware: String,
    /// The lens calibration (field 5, else 17): `2_r_cx_cy_a_b_c_r_cx_cy_a_b_c_width_height_n`.
    pub offset: String,
    /// The fuller per-lens models (fields 54, 56, 111, 112, 53, 55), as written.
    pub lens_models: Vec<String>,
    /// The factory's lens model (field 54) by itself, as written ([`parse_factory_lens`] reads it).
    /// Empty without one, and for one too long to be kept whole (half a calibration is a wrong one).
    pub factory_lens: String,
    /// The recording's start, `yyyymmddhhmmss` (local camera time).
    pub start: Option<u64>,
    /// Recorded picture size of one lens.
    pub lens_size: Option<(u32, u32)>,
    /// Frames a second, as the camera says it.
    pub frame_rate: Option<u32>,
    /// Shooting mode (`standard`, …).
    pub mode: String,
}

/// Reads the metadata record (`None`: no trailer, or no readable metadata).
pub fn read_info(src: &dyn ByteSource) -> Option<Info> {
    let t = read_trailer(src)?;
    let bytes = read_record(src, t.record(RECORD_INFO)?, MAX_INFO)?;
    Some(parse_info(&bytes))
}

/// Parses the metadata record's protocol buffer (unknown fields are skipped; a damaged buffer
/// gives what was read before the damage).
pub fn parse_info(b: &[u8]) -> Info {
    let mut info = Info::default();
    let mut offset17 = String::new();
    for (field, value) in fields(b) {
        match (field, value) {
            (1, Value::Bytes(v)) => info.serial = text(v),
            (2, Value::Bytes(v)) => info.camera = text(v),
            (3, Value::Bytes(v)) => info.firmware = text(v),
            (5, Value::Bytes(v)) => info.offset = text(v),
            (17, Value::Bytes(v)) => offset17 = text(v),
            (7, Value::Varint(v)) => info.start = Some(v),
            (19, Value::Bytes(v)) => {
                let mut w = None;
                let mut h = None;
                for (f, x) in fields(v) {
                    match (f, x) {
                        (1, Value::Varint(x)) => w = u32::try_from(x).ok(),
                        (2, Value::Varint(x)) => h = u32::try_from(x).ok(),
                        _ => {}
                    }
                }
                info.lens_size = w.zip(h);
            }
            (20, Value::Varint(v)) => info.frame_rate = u32::try_from(v).ok(),
            (22, Value::Bytes(v)) => info.mode = text(v),
            (53 | 54 | 55 | 56 | 111 | 112, Value::Bytes(v)) => {
                let s = text(v);
                if field == 54 && info.factory_lens.is_empty() && v.len() <= MAX_STR {
                    info.factory_lens.clone_from(&s);
                }
                if !s.is_empty() && info.lens_models.len() < 16 && !info.lens_models.contains(&s) {
                    info.lens_models.push(s);
                }
            }
            _ => {}
        }
    }
    if info.offset.is_empty() {
        info.offset = offset17;
    }
    info
}

fn text(v: &[u8]) -> String {
    let v = v.get(..v.len().min(MAX_STR)).unwrap_or_default();
    String::from_utf8_lossy(v).chars().filter(|c| !c.is_control()).collect()
}

enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

/// The top-level fields of a protocol buffer, until the end or the first damaged one.
fn fields(b: &[u8]) -> impl Iterator<Item = (u64, Value<'_>)> {
    let mut i = 0usize;
    std::iter::from_fn(move || {
        let key = varint(b, &mut i)?;
        let field = key >> 3;
        let value = match key & 7 {
            0 => Value::Varint(varint(b, &mut i)?),
            1 => {
                i = i.checked_add(8).filter(|&e| e <= b.len())?;
                Value::Fixed
            }
            5 => {
                i = i.checked_add(4).filter(|&e| e <= b.len())?;
                Value::Fixed
            }
            2 => {
                let n = usize::try_from(varint(b, &mut i)?).ok()?;
                let end = i.checked_add(n).filter(|&e| e <= b.len())?;
                let v = b.get(i..end)?;
                i = end;
                Value::Bytes(v)
            }
            _ => return None,
        };
        Some((field, value))
    })
}

fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for k in 0..10 {
        let c = *b.get(*i)?;
        *i += 1;
        v |= u64::from(c & 0x7f) << (7 * k);
        if c < 0x80 {
            return Some(v);
        }
    }
    None
}

/// One lens of the `offset` calibration, in the sensor's pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LensOffset {
    /// Image-circle radius.
    pub radius: f64,
    /// Centre, in a canvas of `canvas` holding every lens side by side.
    pub cx: f64,
    pub cy: f64,
    /// The three angles that follow, degrees, as written.
    pub angles: [f64; 3],
}

/// The `offset` calibration parsed: the lenses and the canvas they are measured in.
#[derive(Clone, Debug, PartialEq)]
pub struct Offset {
    pub lenses: Vec<LensOffset>,
    /// Width and height of the canvas (every lens's square side by side).
    pub canvas: (f64, f64),
}

/// Parses `2_r_cx_cy_a_b_c_r_cx_cy_a_b_c_width_height[_n]`. `None` when it does not have that
/// shape (another camera's format) or a value is not a finite number.
pub fn parse_offset(s: &str) -> Option<Offset> {
    let v: Vec<f64> = s.split('_').map(|p| p.trim().parse::<f64>().ok().filter(|x| x.is_finite())).collect::<Option<Vec<_>>>()?;
    let n = *v.first()? as usize;
    if !(1..=4).contains(&n) || v.first().is_some_and(|f| f.fract() != 0.0) {
        return None;
    }
    let lens = |k: usize| -> Option<LensOffset> {
        let b = 1 + k * 6;
        Some(LensOffset { radius: *v.get(b)?, cx: *v.get(b + 1)?, cy: *v.get(b + 2)?, angles: [*v.get(b + 3)?, *v.get(b + 4)?, *v.get(b + 5)?] })
    };
    let lenses = (0..n).map(lens).collect::<Option<Vec<_>>>()?;
    let w = *v.get(1 + n * 6)?;
    let h = *v.get(2 + n * 6)?;
    if w <= 0.0 || h <= 0.0 || lenses.iter().any(|l| l.radius <= 0.0) {
        return None;
    }
    Some(Offset { lenses, canvas: (w, h) })
}

/// One lens of the factory's model (field 54), in the pixels of the calibration's canvas: the
/// unified (MEI) projection. A direction (x right, y down, z along the lens, a unit vector) is at
/// u = x / (ξ + z), v = y / (ξ + z) on the flat picture, which the Brown coefficients then bend:
///
/// r² = u² + v², b = 1 + k1·r² + k2·r⁴ + k3·r⁶,
/// X = cx + fx·(u·b + 2·p1·u·v + p2·(r² + 2·u²)), Y = cy + fy·(v·b + 2·p2·u·v + p1·(r² + 2·v²)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FactoryLens {
    /// ξ, more than 1.
    pub xi: f64,
    pub fx: f64,
    pub fy: f64,
    pub cx: f64,
    pub cy: f64,
    /// Yaw, pitch and roll, degrees, as written. Which way they turn the lens against its picture is
    /// not known (docs/360-video.md): the roll is close to a quarter turn, the picture is not turned.
    pub angles: [f64; 3],
    /// Where the lens is in the camera, metres.
    pub position: [f64; 3],
    /// k1, k2, k3.
    pub radial: [f64; 3],
    /// p1, p2.
    pub tangential: [f64; 2],
    /// The canvas both lenses are measured in, their pictures side by side, each in the middle of
    /// its half and as high as the canvas.
    pub canvas: (f64, f64),
}

/// Values of one lens in the factory's model, and most values its text has.
const FACTORY_VALUES: usize = 19;
const MAX_FACTORY_VALUES: usize = 64;

/// Parses the factory's lens model `2_{ξ_fx_fy_cx_cy_yaw_pitch_roll_x_y_z_k1_k2_k3_p1_p2_w_h_n}×2_n`
/// (the lenses in the order of `offset`). `None` when it does not have that shape or a value is not
/// one a lens of a two-lens camera can have.
///
/// The order of the values is as craft-libs' INSV reader describes it.
pub fn parse_factory_lens(s: &str) -> Option<[FactoryLens; 2]> {
    if s.len() > MAX_STR || s.split('_').count() > MAX_FACTORY_VALUES {
        return None;
    }
    let mut values = s.split('_').map(|p| p.trim().parse::<f64>().ok().filter(|x| x.is_finite()));
    if values.next()?? != 2.0 {
        return None;
    }
    let mut lens = || -> Option<FactoryLens> {
        let mut v = [0.0; FACTORY_VALUES];
        for x in &mut v {
            *x = values.next()??;
        }
        let [xi, fx, fy, cx, cy, yaw, pitch, roll, x, y, z, k1, k2, k3, p1, p2, w, h, _] = v;
        let l = FactoryLens { xi, fx, fy, cx, cy, angles: [yaw, pitch, roll], position: [x, y, z], radial: [k1, k2, k3], tangential: [p1, p2], canvas: (w, h) };
        l.plausible().then_some(l)
    };
    let both = [lens()?, lens()?];
    (both[0].canvas == both[1].canvas && both.iter().enumerate().all(|(k, l)| l.centre(k).iter().all(|c| (0.25..=0.75).contains(c)))).then_some(both)
}

impl FactoryLens {
    /// Values a real lens can have (its centre is looked at with its place in the canvas).
    fn plausible(&self) -> bool {
        let (w, h) = self.canvas;
        self.xi > 1.0
            && self.xi <= 10.0
            && (64.0..=65_536.0).contains(&h)
            && (h..=65_536.0).contains(&w)
            && [self.fx / h, self.fy / h].iter().all(|f| (0.05..=20.0).contains(f))
            && (self.fx / self.fy - 1.0).abs() <= 0.05
            && self.angles.iter().take(2).all(|a| a.abs() <= 10.0)
            && self.angles.iter().all(|a| a.abs() <= 360.0)
            && self.position.iter().all(|p| p.abs() <= 1.0)
            && self.radial.iter().all(|k| k.abs() <= 100.0)
            && self.tangential.iter().all(|p| p.abs() <= 0.1)
    }

    /// The centre of lens `k` (0 left, 1 right) in its own picture, shares of the picture's side.
    pub fn centre(&self, k: usize) -> [f64; 2] {
        let (w, h) = self.canvas;
        [(self.cx - w * (2 * k.min(1) + 1) as f64 / 4.0) / h + 0.5, self.cy / h]
    }

    /// Where the model puts a direction (a unit vector: right, down and out of the lens) on the
    /// canvas, its angles left out.
    pub fn project(&self, [x, y, z]: [f64; 3]) -> [f64; 2] {
        let (u, v) = (x / (self.xi + z), y / (self.xi + z));
        let q = u * u + v * v;
        let ([k1, k2, k3], [p1, p2]) = (self.radial, self.tangential);
        let b = 1.0 + q * (k1 + q * (k2 + q * k3));
        [self.cx + self.fx * (u * b + 2.0 * p1 * u * v + p2 * (q + 2.0 * u * u)), self.cy + self.fy * (v * b + 2.0 * p2 * u * v + p1 * (q + 2.0 * v * v))]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pb_str(field: u64, s: &str) -> Vec<u8> {
        let mut v = vec![(field << 3 | 2) as u8];
        v.push(s.len() as u8);
        v.extend_from_slice(s.as_bytes());
        v
    }

    /// A file of `body` with a trailer holding `records` (id, data).
    fn file_with(body: &[u8], records: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let mut f = body.to_vec();
        let start = f.len();
        let mut index = Vec::new();
        for (id, data) in records {
            let off = (f.len() - start) as u32;
            f.extend_from_slice(data);
            // each record is followed by its own header, as the camera writes them
            f.extend_from_slice(&id.to_le_bytes());
            f.extend_from_slice(&(data.len() as u32).to_le_bytes());
            index.extend_from_slice(&id.to_le_bytes());
            index.extend_from_slice(&(data.len() as u32).to_le_bytes());
            index.extend_from_slice(&off.to_le_bytes());
        }
        index.extend_from_slice(&[0u8; 20]);
        f.extend_from_slice(&index);
        f.extend_from_slice(&0u16.to_le_bytes());
        f.extend_from_slice(&(index.len() as u32).to_le_bytes());
        f.extend_from_slice(&[0u8; 32]);
        let total = (f.len() - start + 40) as u32;
        f.extend_from_slice(&total.to_le_bytes());
        f.extend_from_slice(&3u32.to_le_bytes());
        f.extend_from_slice(MAGIC);
        f
    }

    const OFFSET: &str = "2_1980.500_2010.250_1985.750_0.300_-0.500_89.900_1978.250_6020.500_1990.250_-0.400_-0.200_90.100_8000_4000_1137";

    #[test]
    fn reads_the_trailer_and_metadata() {
        let mut info = pb_str(1, "SERIAL1");
        info.extend(pb_str(2, "Insta360 X5"));
        info.extend(pb_str(3, "v1.11.10_build1"));
        info.extend(pb_str(5, OFFSET));
        info.extend([7 << 3, 0x93, 0xc4, 0x94, 0xd8, 0x9f, 0xd1, 0x04]);
        // fields 19 and 20: two-byte keys
        info.extend([0x9a, 0x01, 6, 0x08, 0xc0, 0x16, 0x10, 0xc0, 0x16]);
        info.extend([0xa0, 0x01, 30]);
        let f = file_with(b"ftyp....mdat....", &[(RECORD_THUMBNAIL, vec![7; 33]), (RECORD_INFO, info)]);
        let t = read_trailer(&f.as_slice()).unwrap();
        assert_eq!(t.version, 3);
        assert_eq!(t.start, 16);
        assert_eq!(t.records.len(), 2);
        let i = read_info(&f.as_slice()).unwrap();
        assert_eq!(i.serial, "SERIAL1");
        assert_eq!(i.camera, "Insta360 X5");
        assert_eq!(i.firmware, "v1.11.10_build1");
        assert_eq!(i.offset, OFFSET);
        assert_eq!(i.lens_size, Some((2880, 2880)));
        assert_eq!(i.frame_rate, Some(30));
        assert!(i.start.is_some());
        let thumb = read_record(&f.as_slice(), t.record(RECORD_THUMBNAIL).unwrap(), 1024).unwrap();
        assert_eq!(thumb, vec![7; 33]);
    }

    /// The factory's lens model is told apart from the texts of the fields around it.
    #[test]
    fn keeps_the_factory_lens_model_by_its_field() {
        // two-byte keys and lengths
        let field = |n: u64, s: &str| {
            let varint = |v: u64| if v < 0x80 { vec![v as u8] } else { vec![v as u8 | 0x80, (v >> 7) as u8] };
            [varint(n << 3 | 2), varint(s.len() as u64), s.as_bytes().to_vec()].concat()
        };
        let parse = |fields: &[(u64, &str)]| parse_info(&fields.iter().flat_map(|(n, s)| field(*n, s)).collect::<Vec<u8>>());
        let i = parse(&[(53, "other_1"), (54, "factory_1"), (56, "other_2"), (54, "factory_2")]);
        assert_eq!(i.factory_lens, "factory_1");
        assert_eq!(i.lens_models, ["other_1", "factory_1", "other_2", "factory_2"]);
        // the same text in an earlier field does not hide it
        assert_eq!(parse(&[(53, "same"), (54, "same")]).factory_lens, "same");
        assert_eq!(parse(&[(53, "other"), (55, "other")]).factory_lens, "");
        // one too long is left out, not cut
        let long = "1_".repeat(MAX_STR / 2 + 1);
        let i = parse(&[(54, &long)]);
        assert_eq!((i.factory_lens.as_str(), i.lens_models[0].len()), ("", MAX_STR));
        assert_eq!(parse(&[(54, &long[..MAX_STR])]).factory_lens.len(), MAX_STR);
    }

    #[test]
    fn parses_the_offset_string() {
        let o = parse_offset(OFFSET).unwrap();
        assert_eq!(o.lenses.len(), 2);
        assert_eq!(o.canvas, (8000.0, 4000.0));
        assert_eq!(o.lenses[1].cx, 6020.5);
        assert_eq!(o.lenses[0].angles, [0.3, -0.5, 89.9]);
        assert!(parse_offset("").is_none());
        assert!(parse_offset("2_1_2_3").is_none());
        assert!(parse_offset("2.5_1_2_3_4_5_6_1_2_3_4_5_6_7_8").is_none());
        assert!(parse_offset("2_nan_2_3_4_5_6_1_2_3_4_5_6_7_8").is_none());
        assert!(parse_offset("2_0_2_3_4_5_6_1_2_3_4_5_6_7_8").is_none());
    }

    /// An invented lens model of the shape a camera writes.
    const FACTORY: &str = "2_1.850000_2950.000_2953.000_2010.250_1985.750_0.300_-0.500_89.900_0.000000_0.000000_0.000000_0.25000000_1.40000000_-2.60000000_-0.00200000_0.00150000_8000_4000_113_1.870000_2962.000_2960.000_6020.500_1990.250_-0.400_-0.200_90.100_0.001000_0.000500_-0.030000_0.24000000_1.45000000_-2.70000000_0.00120000_0.00080000_8000_4000_113_1000";

    #[test]
    fn parses_the_factory_lens_model() {
        let [a, b] = parse_factory_lens(FACTORY).unwrap();
        assert_eq!((a.xi, a.fx, a.fy, a.cx, a.cy), (1.85, 2950.0, 2953.0, 2010.25, 1985.75));
        assert_eq!((a.angles, a.radial, a.tangential), ([0.3, -0.5, 89.9], [0.25, 1.4, -2.6], [-0.002, 0.0015]));
        assert_eq!((b.position, b.canvas), ([0.001, 0.0005, -0.03], (8000.0, 4000.0)));
        let near = |c: [f64; 2], x: f64, y: f64| (c[0] - x).abs() < 1e-9 && (c[1] - y).abs() < 1e-9;
        assert!(near(a.centre(0), 2010.25 / 4000.0, 1985.75 / 4000.0) && near(b.centre(1), 2020.5 / 4000.0, 1990.25 / 4000.0));
        // a canvas wider than two squares: each picture is in the middle of its half
        let wide = FACTORY.replace("_8000_", "_9000_").replace("_2010.250_", "_2260.250_").replace("_6020.500_", "_6770.500_");
        let [a, b] = parse_factory_lens(&wide).unwrap();
        assert!(near(a.centre(0), 2010.25 / 4000.0, 1985.75 / 4000.0) && near(b.centre(1), 2020.5 / 4000.0, 1990.25 / 4000.0));
        // the number after the lenses may be missing
        assert!(parse_factory_lens(FACTORY.rsplit_once('_').unwrap().0).is_some());
    }

    #[test]
    fn the_factory_model_projects_directions() {
        let m = FactoryLens {
            xi: 2.0,
            fx: 1000.0,
            fy: 1010.0,
            cx: 500.0,
            cy: 400.0,
            angles: [0.0; 3],
            position: [0.0; 3],
            radial: [0.4, 0.8, 1.6],
            tangential: [0.01, 0.02],
            canvas: (2000.0, 1000.0),
        };
        assert_eq!(m.project([0.0, 0.0, 1.0]), [500.0, 400.0]);
        // 90° to the right: u = 1/2, r² = 1/4, 1 + 0.1 + 0.05 + 0.025 = 1.175; the tangential part
        // is 0.02 · 3/4 along and 0.01 · 1/4 across
        let p = m.project([1.0, 0.0, 0.0]);
        assert!((p[0] - (500.0 + 1000.0 * (0.5875 + 0.015))).abs() < 1e-9 && (p[1] - (400.0 + 1010.0 * 0.0025)).abs() < 1e-9, "{p:?}");
        // 90° down
        let p = m.project([0.0, 1.0, 0.0]);
        assert!((p[0] - (500.0 + 1000.0 * 0.005)).abs() < 1e-9 && (p[1] - (400.0 + 1010.0 * (0.5875 + 0.0075))).abs() < 1e-9, "{p:?}");
    }

    /// Whatever a damaged or hostile file says: no lens, or one with values a lens can have.
    #[test]
    fn damaged_factory_lens_models_are_refused() {
        let v: Vec<&str> = FACTORY.split('_').collect();
        let with = |i: usize, x: &str| {
            let mut v = v.clone();
            v[i] = x;
            parse_factory_lens(&v.join("_"))
        };
        // (index, values that are refused there: lens 0's, then the same of lens 1)
        for (i, bad) in [
            (1, &["1", "0.5", "-2", "11"][..]),
            (2, &["0", "-2950", "1e9", "2000"]),
            (4, &["900", "3100", "-1"]),
            (5, &["900", "3100"]),
            (6, &["10.5", "-90"]),
            (8, &["361"]),
            (11, &["1.5"]),
            (12, &["101"]),
            (14, &["-1e300"]),
            (15, &["0.2"]),
            (17, &["0", "-8000", "3000", "1e9"]),
            (18, &["0", "63", "9000"]),
        ] {
            for x in bad.iter().chain(&["nan", "inf", "-inf", "", "x", "1e999"]) {
                assert_eq!(with(i, x), None, "value {i} = {x}");
                assert_eq!(with(i + 19, x), None, "value {} = {x}", i + 19);
            }
        }
        // the two lenses' canvases differ
        assert_eq!(with(17, "8001"), None);
        for s in ["", "_", "2", "2_", "1_2_3", "3_1_2", "2.0001_1"] {
            assert_eq!(parse_factory_lens(s), None, "{s}");
        }
        for n in 0..39 {
            assert_eq!(parse_factory_lens(&v[..n].join("_")), None, "{n} values");
        }
        // too many values, too long a text
        assert_eq!(parse_factory_lens(&format!("{FACTORY}{}", "_1".repeat(30))), None);
        assert_eq!(parse_factory_lens(&format!("{FACTORY}{}", "0".repeat(MAX_STR))), None);
    }

    fn motion_bytes(samples: &[(u64, [i32; 6])]) -> Vec<u8> {
        let mut b = Vec::new();
        for (us, v) in samples {
            b.extend_from_slice(&us.to_le_bytes());
            for x in v {
                b.extend_from_slice(&((x + 32768) as u16).to_le_bytes());
            }
        }
        b
    }

    #[test]
    fn reads_the_motion_sensor_and_exposure_times() {
        let samples: Vec<(u64, [i32; 6])> = (0..7).map(|k| (1_000_000 + 1000 * k, [k as i32, -1024, 3, 16, -16, 0])).collect();
        let mut exposure = 999_000u64.to_le_bytes().to_vec();
        exposure.extend_from_slice(&0.01f64.to_le_bytes());
        exposure.extend_from_slice(&[0u8; 16]);
        let f = file_with(b"body", &[(RECORD_MOTION, motion_bytes(&samples)), (RECORD_EXPOSURE, exposure)]);
        let all = read_motion(&f.as_slice(), 1).unwrap();
        assert_eq!(all.len(), 7);
        assert_eq!(all[2], Motion { us: 1_002_000, accel: [2.0, -1024.0, 3.0], gyro: [16.0, -16.0, 0.0] });
        // averaged in threes: the last group has one sample
        let mean = read_motion(&f.as_slice(), 3).unwrap();
        assert_eq!(mean.len(), 3);
        assert_eq!((mean[0].us, mean[0].accel[0]), (1_001_000, 1.0));
        assert_eq!((mean[2].us, mean[2].accel[0]), (1_006_000, 6.0));
        assert_eq!(first_exposure(&f.as_slice()), Some((999_000, 0.01)));
        // no motion record: none
        let g = file_with(b"body", &[(RECORD_THUMBNAIL, vec![1; 4])]);
        assert!(read_motion(&g.as_slice(), 1).is_none() && first_exposure(&g.as_slice()).is_none());
    }

    #[test]
    fn damaged_motion_records_never_panic() {
        let samples: Vec<(u64, [i32; 6])> = (0..5).map(|k| (u64::MAX - 10 + k, [32767, -32768, 0, 1, 2, 3])).collect();
        let mut m = motion_bytes(&samples);
        m.extend_from_slice(&[9; 7]);
        let f = file_with(b"body", &[(RECORD_MOTION, m), (RECORD_EXPOSURE, f64::NAN.to_le_bytes().repeat(2))]);
        for n in 0..f.len() {
            let _ = read_motion(&&f[n..], 2);
            let _ = first_exposure(&&f[n..]);
            let mut g = f.clone();
            g[n] ^= 0xa5;
            let _ = read_motion(&g.as_slice(), 0);
            let _ = first_exposure(&g.as_slice());
        }
        assert_eq!(read_motion(&f.as_slice(), 1).unwrap().len(), 5);
        assert_eq!(first_exposure(&f.as_slice()).map(|e| e.1), Some(0.0));
    }

    #[test]
    fn files_without_a_trailer_have_none() {
        assert!(read_trailer(&b"".as_slice()).is_none());
        assert!(read_trailer(&[0u8; 500].as_slice()).is_none());
        let mut f = vec![0u8; 100];
        f.extend_from_slice(MAGIC);
        assert!(read_trailer(&f.as_slice()).is_none());
    }

    #[test]
    fn damaged_trailers_never_panic() {
        let info = pb_str(2, "Insta360 X5");
        let f = file_with(b"body", &[(RECORD_INFO, info)]);
        for n in 0..f.len() {
            let _ = read_trailer(&&f[n..]);
            let _ = read_info(&&f[n..]);
            let mut g = f.clone();
            g[n] ^= 0x5a;
            let _ = read_info(&g.as_slice());
            for bit in [0x80u8, 0xff] {
                let mut g = f.clone();
                g[n] = bit;
                let _ = read_info(&g.as_slice());
            }
        }
        // a varint that never ends, a length past the end, an unknown wire type
        let _ = parse_info(&[0x0a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]);
        let _ = parse_info(&[0x0a, 0x7f, 1, 2]);
        let _ = parse_info(&[0x0b]);
    }
}
