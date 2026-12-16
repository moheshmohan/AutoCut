//! Lossless JPEG decoding: ITU-T T.81 | ISO/IEC 10918-1 Annex H (process 14, Huffman coded,
//! "SOF3"), the compression DNG calls lossless JPEG (Compression = 7).
//!
//! - Frame header (B.2.2): 2–16-bit precision, 1–4 components, each sampled 1×1.
//! - Huffman tables (B.2.4.2, Annex C) decoded with a 9-bit lookup and the F.2.2.3 code-length
//!   walk for longer codes.
//! - Scan header (B.2.3): one scan holding every component, predictor `Ss` 1–7 (Table H.1) and
//!   point transform `Al`.
//! - Prediction (H.1.2.1): the first line (and the first line after a restart) predicts from the
//!   left neighbour with 2^(P − Pt − 1) for its first sample; later lines predict their first
//!   sample from the one above and the rest with the selected predictor. Differences are added
//!   modulo 2^16 (H.1.2.2) and the SSSS = 16 category is 32768 with no extra bits.
//! - Restart intervals (DRI, RSTn) that span whole lines.
//! - Category-16 payloads: some 16-bit DNG tiles (YI action cameras) instead follow SSSS = 16 with
//!   a full signed 16-bit difference. A 16-bit scan whose tables can signal that category and
//!   that fails, or runs past its entropy data, is decoded again that way, with strict checks
//!   (every sample from real bits, at most one byte of one-bits before each marker, the restart
//!   markers in order, EOI at the end, no difference that leaves the sample range); the standard
//!   reading stands when the retry fails.

use crate::{Error, Result};

/// A decoded lossless JPEG image.
#[derive(Debug)]
pub struct Decoded {
    pub width: usize,
    pub height: usize,
    pub components: usize,
    pub precision: u8,
    pub predictor: u8,
    /// Samples, interleaved by component, line after line, shifted back up by the point transform.
    pub samples: Vec<u16>,
}

const LOOKUP_BITS: u32 = 9;
/// Bits of the combined code + difference lookup.
const FULL_BITS: u32 = 13;
/// A combined lookup entry: bit 8 set, the bits used in 0–7, the difference in 16–31.
const FULL_VALID: u32 = 0x100;

/// A Huffman table for decoding (T.81 Annex C and F.2.2.3).
#[derive(Clone)]
struct Huffman {
    /// For codes of up to LOOKUP_BITS bits: (length, value) indexed by the next LOOKUP_BITS bits;
    /// length 0 means "longer code".
    fast: Vec<(u8, u8)>,
    maxcode: [i32; 17],
    valptr: [i32; 17],
    mincode: [i32; 17],
    values: Vec<u8>,
    /// For a code and its extra bits that fit in FULL_BITS together (difference categories
    /// 0–15): `FULL_VALID | used bits | difference << 16`, indexed by the next FULL_BITS bits;
    /// 0 means "decode the slow way".
    full: Vec<u32>,
}

impl Huffman {
    fn new(bits: &[u8; 16], values: Vec<u8>) -> Result<Huffman> {
        // C.2: code sizes and codes
        let mut sizes = Vec::new();
        for (l, &n) in bits.iter().enumerate() {
            for _ in 0..n {
                sizes.push(l as u8 + 1);
            }
        }
        if sizes.len() != values.len() || sizes.is_empty() {
            return Err(Error::Malformed("lossless JPEG: Huffman table counts"));
        }
        let mut codes = Vec::with_capacity(sizes.len());
        let mut code: u32 = 0;
        let mut si = sizes[0];
        let mut k = 0;
        while k < sizes.len() {
            while k < sizes.len() && sizes[k] == si {
                codes.push(code);
                code += 1;
                k += 1;
            }
            // the codes of one length must fit in that length
            if code > (1u32 << si) {
                return Err(Error::Malformed("lossless JPEG: Huffman table over-subscribed"));
            }
            code <<= 1;
            si += 1;
        }
        // F.2.2.3 decoder tables
        let mut maxcode = [-1i32; 17];
        let mut valptr = [0i32; 17];
        let mut mincode = [0i32; 17];
        let mut j = 0usize;
        for l in 1..=16usize {
            let n = usize::from(bits[l - 1]);
            if n == 0 {
                maxcode[l] = -1;
            } else {
                valptr[l] = j as i32;
                mincode[l] = codes[j] as i32;
                j += n;
                maxcode[l] = codes[j - 1] as i32;
            }
        }
        let mut fast = vec![(0u8, 0u8); 1 << LOOKUP_BITS];
        for (i, (&c, &s)) in codes.iter().zip(&sizes).enumerate() {
            let s = u32::from(s);
            if s <= LOOKUP_BITS {
                let shift = LOOKUP_BITS - s;
                let base = (c << shift) as usize;
                for f in fast.iter_mut().skip(base).take(1 << shift) {
                    *f = (s as u8, values[i]);
                }
            }
        }
        let mut full = vec![0u32; 1 << FULL_BITS];
        for (&c, (&s, &ssss)) in codes.iter().zip(sizes.iter().zip(&values)) {
            let (s, ssss) = (u32::from(s), u32::from(ssss));
            if ssss >= 16 || s + ssss > FULL_BITS {
                continue;
            }
            let total = s + ssss;
            for v in 0..1u32 << ssss {
                let diff = match ssss {
                    0 => 0,
                    k if v < 1 << (k - 1) => v as i32 - (1 << k) + 1,
                    _ => v as i32,
                };
                let entry = FULL_VALID | total | (u32::from(diff as i16 as u16) << 16);
                let shift = FULL_BITS - total;
                let base = (((c << ssss) | v) << shift) as usize;
                for f in full.iter_mut().skip(base).take(1 << shift) {
                    *f = entry;
                }
            }
        }
        Ok(Huffman { fast, maxcode, valptr, mincode, values, full })
    }
}

/// Entropy-coded data reader: removes stuffed zero bytes and stops at markers (feeding zeros).
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u64,
    n: u32,
    /// The marker that ended the data (after 0xFF), if one was met.
    marker: Option<u8>,
    /// Zero bits fed in after the marker or the end of the data.
    overrun: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Bits { data, pos, acc: 0, n: 0, marker: None, overrun: 0 }
    }

    fn fill(&mut self) {
        // fast path: eight bytes without a 0xFF (no stuffing, no marker) go in at once
        if self.marker.is_none()
            && let Some(b) = self.data.get(self.pos..self.pos + 8)
        {
            let chunk = u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            let inv = !chunk;
            let has_ff = inv.wrapping_sub(0x0101_0101_0101_0101) & !inv & 0x8080_8080_8080_8080 != 0;
            if !has_ff {
                let take = (64 - self.n) / 8;
                if take > 0 {
                    self.acc |= (chunk >> (64 - 8 * take)) << (64 - self.n - 8 * take);
                    self.pos += take as usize;
                    self.n += 8 * take;
                    return;
                }
            }
        }
        while self.n <= 56 {
            let mut byte = 0u8;
            if self.marker.is_none() {
                match self.data.get(self.pos) {
                    Some(&0xFF) => match self.data.get(self.pos + 1) {
                        Some(&0x00) => {
                            byte = 0xFF;
                            self.pos += 2;
                        }
                        Some(&m) => self.marker = Some(m),
                        None => self.marker = Some(0xD9),
                    },
                    Some(&b) => {
                        byte = b;
                        self.pos += 1;
                    }
                    None => self.marker = Some(0xD9),
                }
            }
            if self.marker.is_some() {
                self.overrun = self.overrun.saturating_add(8);
            }
            self.acc |= u64::from(byte) << (56 - self.n);
            self.n += 8;
        }
    }

    /// On a category-16 retry, at a marker: every sample came from real bits, and what is left
    /// before the marker is at most one byte of one-bits (byte-aligned YI tiles carry eight).
    fn check_padding(&mut self) -> Result<()> {
        self.peek(16);
        let remaining = self.n.checked_sub(self.overrun).ok_or(Error::Malformed("lossless JPEG: truncated difference"))?;
        if remaining > 8 || self.bits(remaining) != (1u32 << remaining) - 1 {
            return Err(Error::Malformed("lossless JPEG: invalid entropy padding"));
        }
        Ok(())
    }

    fn peek(&mut self, k: u32) -> u32 {
        if self.n < k {
            self.fill();
        }
        (self.acc >> (64 - k)) as u32
    }

    fn skip(&mut self, k: u32) {
        self.acc <<= k;
        self.n -= k;
    }

    fn bits(&mut self, k: u32) -> u32 {
        if k == 0 {
            return 0;
        }
        let v = self.peek(k);
        self.skip(k);
        v
    }

    /// Decode one Huffman symbol (F.2.2.3).
    fn decode(&mut self, h: &Huffman) -> Result<u8> {
        let p = self.peek(LOOKUP_BITS) as usize;
        if let Some(&(len, v)) = h.fast.get(p)
            && len > 0
        {
            self.skip(u32::from(len));
            return Ok(v);
        }
        let mut code = self.bits(1) as i32;
        for l in 1..=16usize {
            if code <= h.maxcode[l] {
                let i = h.valptr[l] + code - h.mincode[l];
                return h.values.get(i as usize).copied().ok_or(Error::Malformed("lossless JPEG: bad Huffman code"));
            }
            code = (code << 1) | self.bits(1) as i32;
        }
        Err(Error::Malformed("lossless JPEG: bad Huffman code"))
    }

    /// Skip to the byte after the next RSTn marker, starting a new bit stream there.
    fn restart(&mut self) -> Result<()> {
        // the decoder may have looked ahead into fill bits; find the marker in the bytes
        let mut p = self.pos;
        loop {
            match (self.data.get(p), self.data.get(p + 1)) {
                (Some(0xFF), Some(&m)) if (0xD0..=0xD7).contains(&m) => {
                    *self = Bits::new(self.data, p + 2);
                    return Ok(());
                }
                (Some(_), Some(_)) => p += 1,
                _ => return Err(Error::Malformed("lossless JPEG: missing restart marker")),
            }
        }
    }
}

struct Component {
    id: u8,
    table: usize,
}

/// Decode a lossless JPEG stream. `max_samples` caps the picture (width × height × components).
pub fn decode(data: &[u8], max_samples: usize) -> Result<Decoded> {
    if data.get(0..2) != Some(&[0xFF, 0xD8]) {
        return Err(Error::Malformed("lossless JPEG: no SOI marker"));
    }
    let mut pos = 2usize;
    let mut tables: [Option<Huffman>; 4] = [None, None, None, None];
    let mut frame: Option<(u8, usize, usize, Vec<Component>)> = None;
    let mut restart_interval = 0usize;
    loop {
        // markers may be preceded by fill bytes 0xFF
        while data.get(pos) == Some(&0xFF) && data.get(pos + 1) == Some(&0xFF) {
            pos += 1;
        }
        let (Some(&0xFF), Some(&m)) = (data.get(pos), data.get(pos + 1)) else {
            return Err(Error::Malformed("lossless JPEG: expected a marker"));
        };
        pos += 2;
        if m == 0xD9 {
            return Err(Error::Malformed("lossless JPEG: no scan"));
        }
        if (0xD0..=0xD8).contains(&m) || m == 0x01 {
            continue; // markers without a segment
        }
        let len_b = data.get(pos..pos + 2).ok_or(Error::Truncated)?;
        let len = usize::from(u16::from_be_bytes([len_b[0], len_b[1]]));
        if len < 2 {
            return Err(Error::Malformed("lossless JPEG: segment length"));
        }
        let seg = data.get(pos + 2..pos + len).ok_or(Error::Truncated)?;
        match m {
            0xC3 => {
                let [p, y0, y1, x0, x1, nf, rest @ ..] = seg else {
                    return Err(Error::Malformed("lossless JPEG: short frame header"));
                };
                let (precision, nf) = (*p, usize::from(*nf));
                let height = usize::from(u16::from_be_bytes([*y0, *y1]));
                let width = usize::from(u16::from_be_bytes([*x0, *x1]));
                if !(2..=16).contains(&precision) {
                    return Err(Error::Unsupported(format!("lossless JPEG precision {precision}")));
                }
                if height == 0 {
                    return Err(Error::Unsupported("lossless JPEG with the height in a DNL marker".into()));
                }
                if width == 0 || !(1..=4).contains(&nf) || rest.len() < nf * 3 {
                    return Err(Error::Malformed("lossless JPEG: frame header"));
                }
                let mut comps = Vec::with_capacity(nf);
                for c in rest.as_chunks::<3>().0.iter().take(nf) {
                    if c[1] != 0x11 {
                        return Err(Error::Unsupported("subsampled lossless JPEG components".into()));
                    }
                    comps.push(Component { id: c[0], table: 0 });
                }
                frame = Some((precision, width, height, comps));
            }
            0xC4 => {
                let mut s = seg;
                while !s.is_empty() {
                    let [tcth, counts @ ..] = s else { break };
                    let bits: [u8; 16] = counts.get(..16).and_then(|b| b.try_into().ok()).ok_or(Error::Truncated)?;
                    let n: usize = bits.iter().map(|&b| usize::from(b)).sum();
                    let values = counts.get(16..16 + n).ok_or(Error::Truncated)?.to_vec();
                    let th = usize::from(tcth & 0x0F);
                    if tcth >> 4 != 0 || th > 3 {
                        return Err(Error::Malformed("lossless JPEG: Huffman table class or id"));
                    }
                    if values.iter().any(|&v| v > 16) {
                        return Err(Error::Malformed("lossless JPEG: difference category above 16"));
                    }
                    tables[th] = Some(Huffman::new(&bits, values)?);
                    s = counts.get(16 + n..).unwrap_or(&[]);
                }
            }
            0xDD => {
                let r = seg.get(0..2).ok_or(Error::Truncated)?;
                restart_interval = usize::from(u16::from_be_bytes([r[0], r[1]]));
            }
            0xDA => {
                let Some((precision, width, height, mut comps)) = frame.take() else {
                    return Err(Error::Malformed("lossless JPEG: scan before the frame header"));
                };
                let ns = usize::from(*seg.first().ok_or(Error::Truncated)?);
                if ns != comps.len() {
                    return Err(Error::Unsupported("lossless JPEG with more than one scan".into()));
                }
                for k in 0..ns {
                    let c = seg.get(1 + 2 * k..3 + 2 * k).ok_or(Error::Truncated)?;
                    let comp = comps.iter_mut().find(|x| x.id == c[0]).ok_or(Error::Malformed("lossless JPEG: unknown scan component"))?;
                    comp.table = usize::from(c[1] >> 4);
                    if comp.table > 3 {
                        return Err(Error::Malformed("lossless JPEG: Huffman table id"));
                    }
                }
                let tail = seg.get(1 + 2 * ns..4 + 2 * ns).ok_or(Error::Truncated)?;
                let (predictor, pt) = (tail[0], tail[2] & 0x0F);
                if !(1..=7).contains(&predictor) {
                    return Err(Error::Unsupported(format!("lossless JPEG predictor {predictor}")));
                }
                if pt >= precision {
                    return Err(Error::Malformed("lossless JPEG: point transform"));
                }
                let n = width.checked_mul(height).and_then(|v| v.checked_mul(comps.len())).ok_or(Error::TooLarge)?;
                if n > max_samples {
                    return Err(Error::TooLarge);
                }
                let mut hufs = Vec::with_capacity(comps.len());
                for c in &comps {
                    hufs.push(tables.get(c.table).and_then(|t| t.as_ref()).ok_or(Error::Malformed("lossless JPEG: missing Huffman table"))?);
                }
                // every sample costs at least one bit of entropy-coded data (a Huffman code is at
                // least one bit long), so a frame bigger than the data cannot be real (the reader
                // feeds zero bits past the end, which would decode the whole claimed frame)
                if n.div_ceil(8) > data.len().saturating_sub(pos.saturating_add(len)) {
                    return Err(Error::Truncated);
                }
                let params = ScanParams { width, height, precision, predictor, pt, restart: restart_interval };
                let samples = match scan::<false>(data, pos + len, &hufs, &params) {
                    Ok((samples, false)) => samples,
                    standard => {
                        // T.81 Table H.2 gives category 16 no extra bits; some 16-bit DNG tiles
                        // extend a full 16-bit difference instead. Only a scan that failed or ran
                        // past its data, and whose tables can signal that category, is tried
                        // again that way; the standard reading stands when the retry fails.
                        let eligible =
                            precision == 16 && pt == 0 && hufs.iter().any(|t| t.values.contains(&16)) && matches!(standard, Ok(_) | Err(Error::Malformed(_)));
                        match (eligible.then(|| scan::<true>(data, pos + len, &hufs, &params)), standard) {
                            (Some(Ok((samples, _))), _) | (_, Ok((samples, _))) => samples,
                            (_, Err(e)) => return Err(e),
                        }
                    }
                };
                return Ok(Decoded { width, height, components: comps.len(), precision, predictor, samples });
            }
            0xC0..=0xC2 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                return Err(Error::Unsupported("lossy (DCT) JPEG in a DNG".into()));
            }
            _ => {} // APPn, COM, DQT … are skipped
        }
        pos += len;
    }
}

/// The next difference (F.2.2.1 and H.1.2.2): category and extra bits from the combined table
/// when they fit, else symbol by symbol. With `RETRY`, category 16 is followed by a signed 16-bit
/// difference, which must keep the sample predicted as `px` in range.
#[inline(always)]
fn difference<const RETRY: bool>(bits: &mut Bits, h: &Huffman, px: i32) -> Result<i32> {
    let e = h.full.get(bits.peek(FULL_BITS) as usize).copied().unwrap_or(0);
    if e & FULL_VALID != 0 {
        bits.skip(e & 0xFF);
        return Ok(i32::from((e >> 16) as u16 as i16));
    }
    Ok(match u32::from(bits.decode(h)?) {
        0 => 0,
        16 if RETRY => {
            // an actual signed difference: wrapping an impossible one would turn a damaged
            // sample into a plausible one
            let d = extend(bits, 16);
            u16::try_from(px + d).map_err(|_| Error::Malformed("lossless JPEG: category-16 sample out of range"))?;
            d
        }
        16 => 32768,
        s => extend(bits, s),
    })
}

/// The difference of category `s` (1–16) from its `s` extra bits (F.2.2.1).
#[inline(always)]
fn extend(bits: &mut Bits, s: u32) -> i32 {
    let v = bits.bits(s) as i32;
    if v < (1 << (s - 1)) { v - (1 << s) + 1 } else { v }
}

/// What one scan needs besides its data and tables.
struct ScanParams {
    width: usize,
    height: usize,
    precision: u8,
    predictor: u8,
    pt: u8,
    restart: usize,
}

/// Zero bits a scan may read past its data before it counts as exhausted: the lookahead allowance
/// of a decoder that reads ahead. Past it, a standard scan has lost alignment and may need the
/// category-16 retry.
const OVERRUN_ALLOWANCE: u32 = 64 * 8;

/// Decode the entropy-coded data of one scan (H.1.2), and whether it ran past its data (a
/// standard scan; a `RETRY` scan fails instead).
fn scan<const RETRY: bool>(data: &[u8], start: usize, hufs: &[&Huffman], params: &ScanParams) -> Result<(Vec<u16>, bool)> {
    let ScanParams { width, height, precision, predictor, pt, restart } = *params;
    let nc = hufs.len();
    let row_len = width * nc;
    if restart != 0 && !restart.is_multiple_of(width) {
        return Err(Error::Unsupported("lossless JPEG restart interval that splits a line".into()));
    }
    let lines_per_interval = if restart == 0 { usize::MAX } else { restart / width };
    let mut out = vec![0u16; row_len * height];
    let mut bits = Bits::new(data, start);
    let initial = 1i32 << (precision - pt - 1);
    let mut line_in_interval = 0usize;
    let mut next_rst = 0xD0u8;
    let mut exhausted = false;
    for y in 0..height {
        if line_in_interval == lines_per_interval {
            if RETRY {
                bits.check_padding()?;
                if bits.marker != Some(next_rst) {
                    return Err(Error::Malformed("lossless JPEG: missing restart marker"));
                }
                next_rst = if next_rst == 0xD7 { 0xD0 } else { next_rst + 1 };
            }
            bits.restart()?;
            line_in_interval = 0;
        }
        let (above, cur) = out.split_at_mut(y * row_len);
        let cur = cur.get_mut(..row_len).ok_or(Error::TooLarge)?;
        let above = if line_in_interval == 0 { None } else { above.get((y - 1) * row_len..) };
        match predictor {
            1 => line::<1, RETRY>(&mut bits, hufs, cur, above, initial)?,
            2 => line::<2, RETRY>(&mut bits, hufs, cur, above, initial)?,
            3 => line::<3, RETRY>(&mut bits, hufs, cur, above, initial)?,
            4 => line::<4, RETRY>(&mut bits, hufs, cur, above, initial)?,
            5 => line::<5, RETRY>(&mut bits, hufs, cur, above, initial)?,
            6 => line::<6, RETRY>(&mut bits, hufs, cur, above, initial)?,
            _ => line::<7, RETRY>(&mut bits, hufs, cur, above, initial)?,
        }
        if bits.overrun > OVERRUN_ALLOWANCE {
            if RETRY {
                return Err(Error::Malformed("lossless JPEG: entropy data exhausted"));
            }
            exhausted = true;
        }
        line_in_interval += 1;
    }
    if RETRY {
        bits.check_padding()?;
        if bits.marker != Some(0xD9) {
            return Err(Error::Malformed("lossless JPEG: missing EOI"));
        }
    }
    if pt > 0 {
        for s in &mut out {
            *s <<= pt;
        }
    }
    Ok((out, exhausted))
}

/// One line of samples (H.1.2.1): the first line of a restart interval (`above` is `None`)
/// predicts from the left with `initial` for its first sample; other lines predict their first
/// sample from above and the rest with predictor `P`.
#[inline(always)]
fn line<const P: u8, const RETRY: bool>(bits: &mut Bits, hufs: &[&Huffman], cur: &mut [u16], above: Option<&[u16]>, initial: i32) -> Result<()> {
    let nc = hufs.len();
    let row_len = cur.len();
    let above = match above {
        Some(a) => Some(a.get(..row_len).ok_or(Error::TooLarge)?),
        None => None,
    };
    for (c, h) in hufs.iter().enumerate() {
        let px = match above {
            Some(a) => i32::from(a[c]),
            None => initial,
        };
        let d = difference::<RETRY>(bits, h, px)?;
        cur[c] = ((px + d) & 0xFFFF) as u16;
    }
    let mut i = nc;
    match above {
        None => {
            while i < row_len {
                for h in hufs {
                    let px = i32::from(cur[i - nc]);
                    let d = difference::<RETRY>(bits, h, px)?;
                    cur[i] = ((px + d) & 0xFFFF) as u16;
                    i += 1;
                }
            }
        }
        Some(a) => {
            while i < row_len {
                for h in hufs {
                    let px = predict(P, i32::from(cur[i - nc]), i32::from(a[i]), i32::from(a[i - nc]));
                    let d = difference::<RETRY>(bits, h, px)?;
                    cur[i] = ((px + d) & 0xFFFF) as u16;
                    i += 1;
                }
            }
        }
    }
    Ok(())
}

/// Table H.1 predictors (`ra` left, `rb` above, `rc` above left).
#[inline(always)]
pub fn predict(p: u8, ra: i32, rb: i32, rc: i32) -> i32 {
    match p {
        1 => ra,
        2 => rb,
        3 => rc,
        4 => ra + rb - rc,
        5 => ra + ((rb - rc) >> 1),
        6 => rb + ((ra - rc) >> 1),
        _ => (ra + rb) >> 1,
    }
}

/// The category-16 retry (craft-libs 282a114d4, bbd1153fd and 6504859bd).
#[cfg(test)]
mod category_16_tests {
    use super::*;

    struct BitWriter {
        out: Vec<u8>,
        acc: u64,
        n: u32,
    }

    impl BitWriter {
        fn put(&mut self, v: u32, bits: u32) {
            if bits == 0 {
                return;
            }
            self.acc = (self.acc << bits) | (u64::from(v) & ((1u64 << bits) - 1));
            self.n += bits;
            while self.n >= 8 {
                let b = (self.acc >> (self.n - 8)) as u8;
                self.out.push(b);
                if b == 0xFF {
                    self.out.push(0);
                }
                self.n -= 8;
            }
        }
        fn flush(&mut self) {
            if self.n > 0 {
                let pad = 8 - self.n;
                self.put((1 << pad) - 1, pad);
            }
        }
    }

    /// A hand-built 16-bit SOF3 scan of one line, `width` samples. The two-bit codes 00, 01 and
    /// 10 are categories 0, 16 and 1.
    fn category_16_scan(width: u8, fields: &[(u32, u32)]) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8, 0xff, 0xc3, 0, 11, 16, 0, 1, 0, width, 1, 1, 0x11, 0];
        out.extend_from_slice(&[0xff, 0xc4, 0, 22, 0, 0, 3]);
        out.extend([0; 14]);
        out.extend_from_slice(&[0, 16, 1, 0xff, 0xda, 0, 8, 1, 1, 0, 1, 0, 0]);
        let mut bits = BitWriter { out, acc: 0, n: 0 };
        for &(value, len) in fields {
            bits.put(value, len);
        }
        bits.flush();
        bits.out.extend_from_slice(&[0xff, 0xd9]);
        bits.out
    }

    /// Where the entropy-coded data starts (after the scan header).
    fn entropy_start(j: &[u8]) -> usize {
        let sos = j.windows(2).position(|b| b == [0xFF, 0xDA]).unwrap();
        sos + 2 + usize::from(u16::from_be_bytes([j[sos + 2], j[sos + 3]]))
    }

    #[test]
    fn category_16_prefers_standard_even_when_payload_would_decode() {
        let standard = category_16_scan(2, &[(1, 2), (0, 2)]);
        assert_eq!(decode(&standard, 2).unwrap().samples, [0, 0]);
        // The 01 prefix of 0x7fff gives another category 16 under T.81. A payload would give [0, 0].
        let ambiguous = category_16_scan(2, &[(1, 2), (0x7fff, 16), (0, 2)]);
        assert_eq!(decode(&ambiguous, 2).unwrap().samples, [0, 32768]);
    }

    /// The samples of a YI-style tile used to fail ("bad Huffman code").
    #[test]
    fn category_16_payloads_restore_alignment_and_sign() {
        // 0, -32768, +65535, 0. Without the payloads, 0x7fff starts with 01 then the invalid code 11.
        let scan = category_16_scan(4, &[(0, 2), (1, 2), (0x7fff, 16), (1, 2), (0xffff, 16), (0, 2)]);
        assert_eq!(decode(&scan, 4).unwrap().samples, [32768, 0, 65535, 65535]);
    }

    #[test]
    fn category_16_retry_rejects_truncated_payload() {
        // The invalid prefix 11 triggers a retry, but only six real payload bits precede EOI.
        let scan = category_16_scan(2, &[(1, 2), (3, 2)]);
        assert!(decode(&scan, 2).is_err());
    }

    #[test]
    fn category_16_retry_checks_padding_at_restarts_and_eoi() {
        // Two identical three-pixel rows, each starting from the initial predictor.
        let mut scan = category_16_scan(3, &[(1, 2), (0x7fff, 16), (0, 4)]);
        scan[8] = 2; // SOF3 height
        let start = entropy_start(&scan);
        let second = scan[start..].to_vec();
        scan.truncate(scan.len() - 2);
        scan.extend([0xff, 0xd0]);
        scan.extend(second);
        scan.splice(2..2, [0xff, 0xdd, 0, 4, 0, 3]);
        assert_eq!(decode(&scan, 6).unwrap().samples, [0; 6]);
        // restart markers in order: RST0 becoming RST1 is refused by the retry, and the standard
        // reading's error stands
        let mut flipped = scan.clone();
        let rst = flipped.windows(2).position(|w| w == [0xff, 0xd0]).unwrap();
        flipped[rst + 1] ^= 1;
        assert_eq!(decode(&flipped, 6).err(), Some(Error::Malformed("lossless JPEG: bad Huffman code")));
        let end = scan.len() - 3;
        scan[end] &= !1;
        assert!(decode(&scan, 6).is_err());
    }

    #[test]
    fn category_16_retry_rejects_extra_bytes_after_partial_padding() {
        let mut scan = category_16_scan(3, &[(1, 2), (0x7fff, 16), (0, 4)]);
        // Two fill bits already complete the byte. Another stuffed byte is excess data.
        let end = scan.len() - 2;
        scan.splice(end..end, [0xff, 0]);
        assert!(decode(&scan, 3).is_err());
    }

    #[test]
    fn category_16_retry_rejects_impossible_signed_payload() {
        // Flipping the low bit of 0x7fff changes -32768 to -32769. From the initial predictor
        // this would produce -1, silently wrapping to 65535.
        let scan = category_16_scan(3, &[(1, 2), (0x7ffe, 16), (0, 4)]);
        assert!(decode(&scan, 3).is_err());
    }

    /// A standard reading that loses alignment runs on into the zero bits past the data instead
    /// of failing; that also starts the retry.
    #[test]
    fn category_16_line_retry_after_entropy_exhaustion() {
        // Canonical codes 0, 10, 110, 1110 for categories 14, 16, 0, 1.
        let mut out = vec![0xff, 0xd8, 0xff, 0xc3, 0, 11, 16, 0, 1, 0, 48, 1, 1, 0x11, 0];
        out.extend([0xff, 0xc4, 0, 23, 0, 1, 1, 1, 1]);
        out.extend([0; 12]);
        out.extend([14, 16, 0, 1, 0xff, 0xda, 0, 8, 1, 1, 0, 1, 0, 0]);
        let mut bits = BitWriter { out, acc: 0, n: 0 };
        bits.put(1216, 15);
        bits.put(2, 2);
        bits.put(47934, 16);
        for _ in 0..46 {
            bits.put(6, 3);
        }
        bits.flush();
        bits.out.extend([0xff, 0xd9]);
        let samples = decode(&bits.out, 48).unwrap().samples;
        assert_eq!(&samples[..2], &[17601, 65535]);
        assert!(samples[2..].iter().all(|&s| s == 65535));
    }

    /// Only a 16-bit scan takes the retry: a 12-bit one fails as before.
    #[test]
    fn other_precisions_keep_the_standard_reading() {
        let mut scan = category_16_scan(3, &[(1, 2), (0x7fff, 16), (0, 4)]);
        assert_eq!(decode(&scan, 3).unwrap().samples, [0; 3]);
        scan[6] = 12; // SOF3 precision
        assert_eq!(decode(&scan, 3).err(), Some(Error::Malformed("lossless JPEG: bad Huffman code")));
    }
}
