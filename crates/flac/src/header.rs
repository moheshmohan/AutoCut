//! Reading a frame header and the STREAMINFO block (RFC 9639 §8.2, §9.1): how many samples a frame
//! holds, without decoding it. A container that stamps FLAC frames coarsely (Matroska, to the
//! millisecond) places them one after the other by these lengths.

use crate::crc::crc8;

/// The longest frame header with its CRC-8 (RFC 9639 §9.1): four fixed bytes, a coded number of up
/// to seven, an uncommon block size and an uncommon sample rate of up to two each, and the CRC.
pub const MAX_FRAME_HEADER: usize = 16;

/// What a STREAMINFO block says about every frame of its stream (RFC 9639 §8.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    /// Samples per channel of the shortest frame but the last.
    pub min_block_size: u16,
    /// Samples per channel of the longest frame.
    pub max_block_size: u16,
    pub sample_rate: u32,
    pub channels: u8,
    pub bits_per_sample: u8,
}

impl StreamInfo {
    /// The 34-byte STREAMINFO body (after its metadata block header); `None` when it is shorter or
    /// names a sample rate of zero.
    pub fn parse(body: &[u8]) -> Option<Self> {
        let b = body.get(..34)?;
        let at = |i: usize| b.get(i).copied().map_or(0, u32::from);
        let sample_rate = (at(10) << 12) | (at(11) << 4) | (at(12) >> 4);
        if sample_rate == 0 {
            return None;
        }
        Some(StreamInfo {
            min_block_size: u16::from_be_bytes([b.first().copied()?, b.get(1).copied()?]),
            max_block_size: u16::from_be_bytes([b.get(2).copied()?, b.get(3).copied()?]),
            sample_rate,
            channels: ((at(12) >> 1) & 7) as u8 + 1,
            bits_per_sample: (((at(12) & 1) << 4) | (at(13) >> 4)) as u8 + 1,
        })
    }

    /// The STREAMINFO of a stream's header as Matroska and Ogg FLAC carry it: `fLaC`, then the
    /// metadata blocks with STREAMINFO first (§8.1).
    pub fn from_stream_header(header: &[u8]) -> Option<Self> {
        if header.get(..4)? != b"fLaC" || header.get(4)? & 0x7F != 0 {
            return None;
        }
        Self::parse(header.get(8..)?)
    }
}

/// What one frame header says (RFC 9639 §9.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    /// Samples per channel in the frame.
    pub block_size: u32,
    /// The rate the header names; `None` when it refers to STREAMINFO.
    pub sample_rate: Option<u32>,
    pub channels: u8,
    /// The sample size the header names; `None` when it refers to STREAMINFO.
    pub bits_per_sample: Option<u8>,
}

impl FrameHeader {
    /// The header at the start of `frame` (a whole frame, or at least its first
    /// [`MAX_FRAME_HEADER`] bytes). `None` when it is not one: a wrong sync code, a reserved or
    /// forbidden value, a coded number that does not read, a header cut short, or a CRC-8 that does
    /// not match.
    pub fn parse(frame: &[u8]) -> Option<Self> {
        let &[s0, s1, sizes, layout] = frame.first_chunk::<4>()?;
        // the sync code (14 bits), a reserved zero and the blocking strategy
        if s0 != 0xFF || s1 & 0xFE != 0xF8 {
            return None;
        }
        let (bs_code, sr_code) = (sizes >> 4, sizes & 0x0F);
        let (ch_code, ss_code) = (layout >> 4, (layout >> 1) & 7);
        // reserved block size, forbidden rate, reserved channel layouts and sample size, reserved bit
        if bs_code == 0 || sr_code == 15 || ch_code > 10 || ss_code == 3 || layout & 1 != 0 {
            return None;
        }
        // the coded frame or sample number: one byte, or a lead byte of 2 to 7 leading ones and
        // that many bytes less one of the form 10xxxxxx (§9.1.5)
        let lead = *frame.get(4)?;
        let tail = match lead.leading_ones() {
            0 => 0,
            n @ 2..=7 => n as usize - 1,
            _ => return None,
        };
        if !frame.get(5..5 + tail)?.iter().all(|&b| b & 0xC0 == 0x80) {
            return None;
        }
        let mut at = 5 + tail;
        let mut read = |n: usize| -> Option<u32> {
            let v = frame.get(at..at + n)?;
            at += n;
            Some(v.iter().fold(0u32, |a, &x| (a << 8) | u32::from(x)))
        };
        let block_size = match bs_code {
            1 => 192,
            2..=5 => 144 << bs_code,
            6 => read(1)? + 1,
            7 => read(2)? + 1,
            _ => 256 << (bs_code - 8),
        };
        let sample_rate = match sr_code {
            0 => None,
            1 => Some(88_200),
            2 => Some(176_400),
            3 => Some(192_000),
            4 => Some(8_000),
            5 => Some(16_000),
            6 => Some(22_050),
            7 => Some(24_000),
            8 => Some(32_000),
            9 => Some(44_100),
            10 => Some(48_000),
            11 => Some(96_000),
            12 => Some(read(1)? * 1000),
            13 => Some(read(2)?),
            _ => Some(read(2)? * 10),
        };
        if crc8(frame.get(..at)?) != *frame.get(at)? {
            return None;
        }
        let bits_per_sample = match ss_code {
            0 => None,
            1 => Some(8),
            2 => Some(12),
            4 => Some(16),
            5 => Some(20),
            6 => Some(24),
            _ => Some(32),
        };
        Some(FrameHeader { block_size, sample_rate, channels: if ch_code < 8 { ch_code + 1 } else { 2 }, bits_per_sample })
    }

    /// Whether the header agrees with its stream's STREAMINFO: the same channel count, the rate and
    /// sample size it names (if any) are the stream's, and it is no longer than the stream's
    /// longest frame (when STREAMINFO gives a valid one, 16 or more).
    pub fn fits(&self, info: &StreamInfo) -> bool {
        self.channels == info.channels
            && self.sample_rate.is_none_or(|r| r == info.sample_rate)
            && self.bits_per_sample.is_none_or(|b| b == info.bits_per_sample)
            && (info.max_block_size < 16 || self.block_size <= u32::from(info.max_block_size))
    }
}

/// How many samples per channel `frame` (a whole frame, or at least its first
/// [`MAX_FRAME_HEADER`] bytes) holds, as its header says; `None` when the header does not read or
/// does not agree with the stream's `info`.
pub fn frame_samples(frame: &[u8], info: &StreamInfo) -> Option<u32> {
    FrameHeader::parse(frame).filter(|h| h.fits(info)).map(|h| h.block_size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Encoder, EncoderConfig};

    /// Frames from our own encoder read back at the block size they were made with, the last
    /// (shorter) one too, at a rate with a code of its own and at one named after the header.
    #[test]
    fn frames_read_back_at_their_block_size() {
        for (rate, block) in [(48_000u32, 1024u16), (44_100, 4096), (11_025, 192), (37_800, 576)] {
            let left: Vec<i32> = (0..3000).map(|k| (k * 37 % 4000) - 2000).collect();
            let right: Vec<i32> = left.iter().map(|v| -v / 2).collect();
            let mut enc = Encoder::new(EncoderConfig { block_size: block, ..EncoderConfig::new(rate, 2, 16) }).unwrap();
            let mut frames = enc.encode_frames(&[&left, &right]).unwrap();
            let rest = enc.pending_samples() as u32;
            frames.push(enc.finish());
            let info = StreamInfo::parse(&enc.streaminfo()).unwrap();
            assert_eq!((info.sample_rate, info.channels, info.bits_per_sample), (rate, 2, 16));
            let header = enc.header();
            assert_eq!(StreamInfo::from_stream_header(&header).map(|i| i.sample_rate), Some(rate));
            let n = frames.len();
            for (k, f) in frames.iter().enumerate() {
                let want = if k + 1 == n { rest } else { u32::from(block) };
                assert_eq!(frame_samples(f, &info), Some(want), "{rate} Hz, frame {k}");
                // the header alone is enough
                assert_eq!(frame_samples(f.get(..MAX_FRAME_HEADER).unwrap_or(f), &info), Some(want), "{rate} Hz, frame {k} header");
            }
        }
    }

    /// The fixed block size codes of §9.1.1 and the rate codes of §9.1.2, on hand-made headers.
    #[test]
    fn header_codes_read_as_the_rfc_says() {
        let header = |sizes: u8, layout: u8, extra: &[u8]| {
            let mut h = vec![0xFF, 0xF8, sizes, layout, 0];
            h.extend_from_slice(extra);
            h.push(crc8(&h));
            h
        };
        let block = |code: u8, extra: &[u8]| FrameHeader::parse(&header((code << 4) | 10, 0x18, extra)).map(|h| h.block_size);
        assert_eq!(block(1, &[]), Some(192));
        assert_eq!(block(2, &[]), Some(576));
        assert_eq!(block(5, &[]), Some(4608));
        assert_eq!(block(6, &[99]), Some(100));
        assert_eq!(block(7, &[0x12, 0x33]), Some(0x1234));
        assert_eq!(block(8, &[]), Some(256));
        assert_eq!(block(15, &[]), Some(32_768));
        let rate = |code: u8, extra: &[u8]| FrameHeader::parse(&header(0xC0 | code, 0x18, extra)).and_then(|h| h.sample_rate);
        assert_eq!(rate(9, &[]), Some(44_100));
        assert_eq!(rate(12, &[64]), Some(64_000));
        assert_eq!(rate(13, &[0x2B, 0x11]), Some(11_025));
        assert_eq!(rate(14, &[0x89, 0xD0]), Some(352_800));
        let h = FrameHeader::parse(&header(0xCA, 0x18, &[])).unwrap();
        assert_eq!((h.channels, h.bits_per_sample), (2, Some(16)));
        // independent channels 0–7 are one to eight; 8–10 are stereo decorrelations
        assert_eq!(FrameHeader::parse(&header(0xCA, 0x58, &[])).map(|h| h.channels), Some(6));
        assert_eq!(FrameHeader::parse(&header(0xCA, 0xA8, &[])).map(|h| h.channels), Some(2));
    }

    /// Damage and reserved values read as no header, never as a wrong length, and nothing panics.
    #[test]
    fn damaged_headers_are_not_read() {
        let mut enc = Encoder::new(EncoderConfig { block_size: 1024, ..EncoderConfig::new(48_000, 2, 16) }).unwrap();
        let left = vec![7i32; 1024];
        let frame = enc.encode_frames(&[&left, &left]).unwrap().remove(0);
        let info = StreamInfo::parse(&enc.streaminfo()).unwrap();
        assert_eq!(frame_samples(&frame, &info), Some(1024));
        // the header: sync, codes, frame number 0, the block size less one in 16 bits, CRC-8
        let len = 8;
        assert_eq!(frame[2] >> 4, 7);
        assert_eq!(frame[5..7], [0x03, 0xFF]);
        for bit in 0..len * 8 {
            let mut f = frame.clone();
            f[bit / 8] ^= 1 << (bit % 8);
            let n = frame_samples(&f, &info);
            // a flip in the sync code, the block size or the CRC leaves the header's layout as it
            // was, and the CRC-8 refuses it (a flip in the codes or the frame number can move where
            // the CRC is read, so it is only read without panicking)
            if [0, 1, 5, 6, 7].contains(&(bit / 8)) {
                assert_eq!(n, None, "bit {bit}");
            }
        }
        // cut short anywhere
        for k in 0..len {
            assert_eq!(frame_samples(&frame[..k], &info), None, "cut to {k} bytes");
        }
        // another stream's rate, channels or sample size
        for other in [StreamInfo { sample_rate: 44_100, ..info }, StreamInfo { channels: 1, ..info }, StreamInfo { bits_per_sample: 24, ..info }] {
            assert_eq!(frame_samples(&frame, &other), None);
        }
        // longer than the stream's longest frame
        assert_eq!(frame_samples(&frame, &StreamInfo { max_block_size: 512, ..info }), None);
        // hostile STREAMINFO bodies
        assert!(StreamInfo::parse(&[0; 33]).is_none());
        assert!(StreamInfo::parse(&[0; 34]).is_none());
        assert!(StreamInfo::from_stream_header(b"fLaC").is_none());
        assert!(StreamInfo::from_stream_header(b"OggS\0\0\0\x22").is_none());
        for b in 0..=255u8 {
            let _ = FrameHeader::parse(&[0xFF, 0xF8, b, b, b, b, b, b, b, b, b, b, b, b, b, b]);
        }
    }
}
