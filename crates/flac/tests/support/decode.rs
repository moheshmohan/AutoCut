//! A small FLAC decoder for tests, from RFC 9639: what the encoder writes (fixed block sizes, no
//! escaped Rice partitions), back to samples. It shares no code with the encoder, checks the
//! frame order and the padding, and panics on anything it does not expect. The ffmpeg oracle
//! checks the same streams where ffmpeg is installed.

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> u64 {
        let b = self.data[self.at / 8] >> (7 - self.at % 8) & 1;
        self.at += 1;
        u64::from(b)
    }
    fn unsigned(&mut self, n: u32) -> u64 {
        (0..n).fold(0, |v, _| v << 1 | self.bit())
    }
    /// Two's complement, `n` bits.
    fn signed(&mut self, n: u32) -> i64 {
        let v = self.unsigned(n) as i64;
        if n > 0 && v >> (n - 1) & 1 == 1 { v - (1i64 << n) } else { v }
    }
    /// Zeros before the next one.
    fn unary(&mut self) -> u32 {
        let mut n = 0;
        while self.bit() == 0 {
            n += 1;
        }
        n
    }
    /// The residual section (§9.2.7) of a block of `n` samples after `order` warm-up samples.
    fn residual(&mut self, n: usize, order: usize) -> Vec<i64> {
        let method = self.unsigned(2);
        assert!(method < 2, "residual coding method {method}");
        let param_bits = if method == 0 { 4 } else { 5 };
        let parts = 1usize << self.unsigned(4);
        assert!(n.is_multiple_of(parts) && n / parts >= order, "{parts} partitions of {n} samples, order {order}");
        let mut out = Vec::with_capacity(n);
        for p in 0..parts {
            let k = self.unsigned(param_bits) as u32;
            assert!(k + 1 < 1 << param_bits, "an escaped partition");
            for _ in 0..n / parts - if p == 0 { order } else { 0 } {
                let folded = u64::from(self.unary()) << k | self.unsigned(k);
                out.push(if folded & 1 == 0 { (folded >> 1) as i64 } else { -((folded >> 1) as i64) - 1 });
            }
        }
        out
    }
    /// One subframe (§9.2) of `n` samples at `bps` bits.
    fn subframe(&mut self, n: usize, bps: u32) -> Vec<i64> {
        assert_eq!(self.bit(), 0, "the subframe's first bit");
        let kind = self.unsigned(6) as usize;
        let wasted = if self.bit() == 1 { self.unary() + 1 } else { 0 };
        let bps = bps - wasted;
        let mut x: Vec<i64>;
        match kind {
            0 => x = vec![self.signed(bps); n],
            1 => x = (0..n).map(|_| self.signed(bps)).collect(),
            8..=12 | 32.. => {
                let order = if kind < 32 { kind - 8 } else { kind - 31 };
                x = (0..order).map(|_| self.signed(bps)).collect();
                let (coefs, shift) = if kind < 32 {
                    let fixed: [&[i64]; 5] = [&[], &[1], &[2, -1], &[3, -3, 1], &[4, -6, 4, -1]];
                    (fixed[order].to_vec(), 0)
                } else {
                    let precision = self.unsigned(4) as u32 + 1;
                    assert!(precision < 16, "an invalid coefficient precision");
                    let shift = self.signed(5);
                    assert!(shift >= 0, "a negative shift");
                    ((0..order).map(|_| self.signed(precision)).collect::<Vec<_>>(), shift)
                };
                for r in self.residual(n, order) {
                    let p: i64 = coefs.iter().zip(x.iter().rev()).map(|(c, s)| c * s).sum();
                    x.push((p >> shift) + r);
                }
            }
            _ => panic!("reserved subframe type {kind}"),
        }
        x.iter().map(|v| v << wasted).collect()
    }
}

/// The channels of a whole stream: `fLaC`, the metadata blocks, then frames.
pub fn decode(file: &[u8]) -> Vec<Vec<i32>> {
    assert_eq!(&file[..4], b"fLaC");
    let info = &file[8..42];
    let bps = u32::from((info[12] & 1) << 4 | info[13] >> 4) + 1;
    let mut at = 4;
    loop {
        let last = file[at] & 0x80 != 0;
        at += 4 + u32::from_be_bytes([0, file[at + 1], file[at + 2], file[at + 3]]) as usize;
        if last {
            break;
        }
    }
    let mut out: Vec<Vec<i32>> = Vec::new();
    let mut number = 0u64;
    while at < file.len() {
        let mut b = Bits { data: &file[at..], at: 0 };
        assert_eq!(b.unsigned(16), 0xFFF8, "sync code of frame {number}");
        let (size_code, rate_code, channel_code) = (b.unsigned(4), b.unsigned(4), b.unsigned(4) as usize);
        b.unsigned(4); // the sample size, as in STREAMINFO, and a reserved bit
        let first = b.unsigned(8) as u8;
        let extra = first.leading_ones().saturating_sub(1);
        let mut coded = u64::from(if extra == 0 { first } else { first & (0x3F >> extra) });
        for _ in 0..extra {
            coded = coded << 6 | b.unsigned(8) & 0x3F;
        }
        assert_eq!(coded, number, "frame number");
        let n = match size_code {
            1 => 192,
            2..=5 => 144 << size_code,
            6 => b.unsigned(8) as usize + 1,
            7 => b.unsigned(16) as usize + 1,
            8..=15 => 1 << size_code,
            _ => panic!("reserved block size"),
        };
        b.unsigned(match rate_code {
            12 => 8,
            13 | 14 => 16,
            _ => 0,
        });
        b.unsigned(8); // CRC-8
        let channels: Vec<Vec<i64>> = match channel_code {
            0..=7 => (0..=channel_code).map(|_| b.subframe(n, bps)).collect(),
            8 => {
                let (l, s) = (b.subframe(n, bps), b.subframe(n, bps + 1));
                let r = l.iter().zip(&s).map(|(l, s)| l - s).collect();
                vec![l, r]
            }
            9 => {
                let (s, r) = (b.subframe(n, bps + 1), b.subframe(n, bps));
                vec![s.iter().zip(&r).map(|(s, r)| s + r).collect(), r]
            }
            10 => {
                let (m, s) = (b.subframe(n, bps), b.subframe(n, bps + 1));
                // the bit lost in the middle channel's halving is the side channel's lowest
                let sum = |m: i64, s: i64| m << 1 | s & 1;
                vec![m.iter().zip(&s).map(|(&m, &s)| (sum(m, s) + s) >> 1).collect(), m.iter().zip(&s).map(|(&m, &s)| (sum(m, s) - s) >> 1).collect()]
            }
            _ => panic!("reserved channel assignment"),
        };
        while !b.at.is_multiple_of(8) {
            assert_eq!(b.bit(), 0, "padding");
        }
        at += b.at / 8 + 2; // CRC-16
        out.resize(channels.len(), Vec::new());
        for (o, c) in out.iter_mut().zip(channels) {
            o.extend(c.into_iter().map(|v| i32::try_from(v).expect("a sample in range")));
        }
        number += 1;
    }
    assert_eq!(at, file.len(), "bytes after the last frame");
    out
}
