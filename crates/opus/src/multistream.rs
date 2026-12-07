//! Public decoder: OpusHead-configured (multistream) decoding to planar f32.

use crate::decoder::StreamDecoder;
use crate::header::OpusHead;
use crate::packet::{Packet, Toc};
use crate::{Error, Result};

/// Opus decoder for an `OpusHead` configuration (mono, stereo, or multistream surround).
///
/// Produces planar f32 at the chosen output rate. Pre-skip is *not* removed unless
/// [`Decoder::set_trim_pre_skip`] is enabled (containers usually handle it via edit lists /
/// granule positions). The header's output gain is applied.
pub struct Decoder {
    head: OpusHead,
    rate: u32,
    streams: Vec<StreamDecoder>,
    trim_pre_skip: bool,
    skip_remaining: usize,
    scratch: Vec<Vec<f32>>,
}

impl Decoder {
    /// Creates a 48 kHz decoder from an `OpusHead` packet (Ogg / Matroska `CodecPrivate`).
    pub fn new(opus_head: &[u8]) -> Result<Decoder> {
        Self::from_head(OpusHead::parse(opus_head)?, 48000)
    }

    /// Creates a decoder for plain mono/stereo packets without a header.
    pub fn simple(sample_rate: u32, channels: usize) -> Result<Decoder> {
        Self::from_head(OpusHead::simple(channels)?, sample_rate)
    }

    /// Creates a decoder for a parsed header at `sample_rate` (8/12/16/24/48 kHz).
    pub fn from_head(head: OpusHead, sample_rate: u32) -> Result<Decoder> {
        head.validate()?;
        let mut streams = Vec::with_capacity(head.streams);
        for s in 0..head.streams {
            let ch = if s < head.coupled_streams { 2 } else { 1 };
            let mut d = StreamDecoder::new(sample_rate, ch)?;
            d.set_gain_q8(head.output_gain);
            streams.push(d);
        }
        Ok(Decoder { rate: sample_rate, streams, trim_pre_skip: false, skip_remaining: 0, scratch: vec![Vec::new(); head.streams], head })
    }

    pub fn head(&self) -> &OpusHead {
        &self.head
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> usize {
        self.head.channels
    }

    /// Pre-skip in samples at the output rate.
    pub fn pre_skip(&self) -> usize {
        self.head.pre_skip as usize * self.rate as usize / 48000
    }

    /// When enabled, the first [`Self::pre_skip`] output samples are dropped.
    pub fn set_trim_pre_skip(&mut self, enable: bool) {
        self.trim_pre_skip = enable;
        self.skip_remaining = if enable { self.pre_skip() } else { 0 };
    }

    /// Disables intensity-stereo phase inversion (useful when downmixing; RFC 8251 section 10).
    pub fn set_phase_inversion_disabled(&mut self, disabled: bool) {
        for s in &mut self.streams {
            s.set_phase_inversion_disabled(disabled);
        }
    }

    /// Final range coder state of the first stream (conformance testing).
    pub fn final_range(&self) -> u32 {
        self.streams.first().map_or(0, |s| s.final_range())
    }

    pub fn reset(&mut self) {
        for s in &mut self.streams {
            s.reset();
        }
        self.skip_remaining = if self.trim_pre_skip { self.pre_skip() } else { 0 };
    }

    /// Decodes one packet (`None` = lost packet, concealed) into planar channels.
    pub fn decode(&mut self, packet: Option<&[u8]>) -> Result<Vec<Vec<f32>>> {
        self.decode_or_conceal(packet, None)
    }

    /// Conceals one lost or undecodable packet. With its bytes at hand and a readable TOC, the
    /// concealment is as long as the packet, even when its framing is malformed; otherwise as
    /// long as the last packet (20 ms before any). A damaged packet was concealed at the previous
    /// packet's length, which moved the audio after it when the two differ.
    pub fn conceal(&mut self, packet: Option<&[u8]>) -> Result<Vec<Vec<f32>>> {
        let dur = packet.and_then(|d| self.packet_duration(d));
        self.decode_or_conceal(None, dur)
    }

    /// Samples per channel, at the output rate, from a packet's TOC (and, for code 3, its frame
    /// count byte); `None` past 120 ms (RFC 6716 §3.2.5) or when there is nothing to read.
    fn packet_duration(&self, data: &[u8]) -> Option<usize> {
        let toc = Toc::parse(*data.first()?);
        let frames = match toc.code {
            0 => 1,
            1 | 2 => 2,
            _ => usize::from(data.get(1)? & 0x3f),
        };
        let samples = toc.frame_samples(self.rate).saturating_mul(frames);
        (samples > 0 && samples <= (self.rate as usize).saturating_mul(120) / 1000).then_some(samples)
    }

    fn decode_or_conceal(&mut self, packet: Option<&[u8]>, conceal_len: Option<usize>) -> Result<Vec<Vec<f32>>> {
        let n = self.streams.len();
        for b in &mut self.scratch {
            b.clear();
        }
        let mut samples = None;
        match packet {
            Some(data) if !data.is_empty() => {
                let mut off = 0;
                for s in 0..n {
                    let rest = &data[off..];
                    if rest.is_empty() {
                        return Err(Error::InvalidPacket("truncated multistream packet"));
                    }
                    let used = if s + 1 < n { Packet::parse_self_delimited(rest)?.1 } else { rest.len() };
                    let pkt = &rest[..used];
                    let r = if s + 1 < n {
                        // Re-frame the self-delimited packet as a regular one for the stream decoder.
                        let (p, _) = Packet::parse_self_delimited(pkt)?;
                        let regular = reframe(&p);
                        self.streams[s].decode_interleaved(Some(&regular), &mut self.scratch[s])?
                    } else {
                        self.streams[s].decode_interleaved(Some(pkt), &mut self.scratch[s])?
                    };
                    if *samples.get_or_insert(r) != r {
                        return Err(Error::InvalidPacket("multistream frame durations differ"));
                    }
                    off += used;
                }
            }
            _ => {
                let dur = conceal_len.unwrap_or(match self.streams[0].last_packet_duration() {
                    0 => self.rate as usize / 50,
                    d => d,
                });
                for s in 0..n {
                    self.streams[s].conceal(dur, &mut self.scratch[s])?;
                }
                samples = Some(dur);
            }
        }
        let samples = samples.unwrap_or(0);
        let mut out = vec![vec![0f32; samples]; self.head.channels];
        for (c, o) in out.iter_mut().enumerate() {
            let m = self.head.mapping[c] as usize;
            if m == 255 {
                continue;
            }
            let (s, ch, nch) = if m < 2 * self.head.coupled_streams { (m / 2, m % 2, 2) } else { (m - self.head.coupled_streams, 0, 1) };
            let src = &self.scratch[s];
            for (i, v) in o.iter_mut().enumerate() {
                *v = src[i * nch + ch];
            }
        }
        if self.skip_remaining > 0 {
            let k = self.skip_remaining.min(samples);
            for o in &mut out {
                o.drain(..k);
            }
            self.skip_remaining -= k;
        }
        Ok(out)
    }
}

/// Rebuilds a regular (code 3 VBR) packet from a parsed self-delimited one.
fn reframe(p: &Packet) -> Vec<u8> {
    let mut v = vec![(p.toc.config << 3) | if p.toc.stereo { 4 } else { 0 } | 3];
    v.push(0x80 | p.frames.len() as u8);
    for f in &p.frames[..p.frames.len() - 1] {
        let s = f.len();
        if s < 252 {
            v.push(s as u8);
        } else {
            let b0 = 252 + (s & 3);
            v.push(b0 as u8);
            v.push(((s - b0) >> 2) as u8);
        }
    }
    for f in &p.frames {
        v.extend_from_slice(f);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A damaged packet is concealed at its own length, from its TOC and framing, not at the last
    /// packet's: the audio after it stays in place.
    #[test]
    fn a_damaged_packet_is_concealed_at_its_own_length() {
        // two uncoupled mono streams
        let head = OpusHead {
            channels: 2,
            pre_skip: 0,
            input_sample_rate: 48_000,
            output_gain: 0,
            mapping_family: 1,
            streams: 2,
            coupled_streams: 0,
            mapping: vec![0, 1],
        };
        let mut d = Decoder::from_head(head, 48_000).unwrap();
        // 20 ms CELT frames (TOC config 19), empty: each stream conceals 20 ms
        let full = [0x98, 0x00, 0x98];
        assert_eq!(d.decode(Some(&full)).unwrap()[0].len(), 960);
        // 10 ms (config 18) in the first stream, and the second stream cut off
        let damaged = [0x90, 0x00];
        assert!(d.decode(Some(&damaged)).is_err());
        assert_eq!(d.conceal(Some(&damaged)).unwrap()[0].len(), 480);
        // framing that does not parse, or no bytes: as long as the last packet
        assert_eq!(d.conceal(Some(&[0x93])).unwrap()[0].len(), 480);
        assert_eq!(d.conceal(None).unwrap()[0].len(), 480);
        // a single stream reads its packet as a regular one
        let mut mono = Decoder::simple(48_000, 1).unwrap();
        assert_eq!(mono.decode(Some(&[0x98])).unwrap()[0].len(), 960);
        assert_eq!(mono.conceal(Some(&[0x88])).unwrap()[0].len(), 240);
    }

    /// A packet whose TOC reads but whose framing does not is concealed at its TOC's length, not
    /// at the last packet's (craft-libs d275d3ac6): it used to take the last packet's 20 ms.
    #[test]
    fn a_malformed_packet_with_a_readable_toc_keeps_its_toc_length() {
        let mut mono = Decoder::simple(48_000, 1).unwrap();
        assert_eq!(mono.decode(Some(&[0x98])).unwrap()[0].len(), 960);
        // two 20 ms CELT frames of equal size (code 1) in an odd number of bytes: framing fails
        let malformed = [0x99, 0x00, 0x00, 0x00];
        assert!(Packet::parse(&malformed).is_err());
        assert!(mono.decode(Some(&malformed)).is_err());
        assert_eq!(mono.conceal(Some(&malformed)).unwrap()[0].len(), 1920);
        // code 3 reads its frame count: three 20 ms frames, with no frame bytes after the count
        assert_eq!(mono.conceal(Some(&[0x9B, 0x03])).unwrap()[0].len(), 2880);
        // a frame count past 120 ms, or a code 3 packet cut before its count: the last length
        assert_eq!(mono.conceal(Some(&[0x9B, 0x3F])).unwrap()[0].len(), 2880);
        assert_eq!(mono.conceal(Some(&[0x9B])).unwrap()[0].len(), 2880);
    }
}
