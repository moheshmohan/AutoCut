//! Audio decoding: PCM directly; compressed codecs through symphonia (bootstrap, MPL-2.0 unmodified).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaError, MediaInfo, MediaKind, MediaSource, SharedSource};
use filmcraft_time::Tick;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_AAC, CODEC_TYPE_ALAC, CODEC_TYPE_FLAC, CODEC_TYPE_MP3, CodecParameters, CodecType, Decoder, DecoderOptions};
use symphonia::core::formats::{FormatOptions, Packet};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::{CodecError, Result};

enum Inner {
    /// Our own AAC-LC decoder. `up` interpolates HE-AAC's core to the output rate (see [`Upsample2x`]).
    /// Surround output is reordered to WAV/SMPTE order (see [`aac_to_wav_order`]).
    Aac { dec: Box<filmcraft_aac::Decoder>, asc: Vec<u8>, up: Option<Box<Upsample2x>> },
    /// AAC whose configuration arrives with the first frame (ADTS / LATM).
    AacPending,
    /// MPEG audio at this rate whose layer arrives with the first frame (MP4 / QuickTime name the
    /// codec, not the layer; layers I / II go to our decoder, layer III to symphonia's).
    MpegPending(u32),
    /// Our own Opus decoder (always 48 kHz output; pre-skip is left to container timestamps).
    /// `order` maps output channel → decoded channel (Vorbis → WAV/SMPTE order for surround).
    Opus { dec: Box<filmcraft_opus::Decoder>, order: Option<&'static [usize]> },
    /// Bootstrap decoders (MP3, ALAC, FLAC, HE-AAC…) via symphonia.
    Symphonia(Box<dyn Decoder>),
    /// Our AC-3 and E-AC-3 decoder (ATSC A/52, Annex E).
    Ac3(Box<filmcraft_ac3::Decoder>),
    /// An E-AC-3 7.1 track (see [`eac3_programme_7_1`]): each complete access unit (the 5.1 core
    /// and its dependent surround substream) decodes with the programme decoder; a unit it cannot
    /// assemble (one without its dependent substream, say) decodes its core, placed in the same
    /// eight channels with the missing speakers silent. `core_last`: the core decoder took the
    /// previous unit, so its overlap (and not the programme decoder's) continues into the next.
    Eac3Programme { programme: Box<filmcraft_ac3::ProgrammeDecoder>, core: Box<filmcraft_ac3::Decoder>, core_last: bool },
    /// Our MPEG-1/2 audio Layer I and II decoder (ISO/IEC 11172-3, 13818-3).
    Mpa(Box<filmcraft_mpa::Decoder>),
}

/// Opus always decodes at 48 kHz (RFC 7845 §5.1: the input rate in the header is informational).
pub const OPUS_RATE: u32 = 48_000;

/// Opus pre-roll decoded before a random-access target, in 48 kHz frames: 320 ms.
///
/// The containers' 80 ms (RFC 7845 §4.6, Matroska `SeekPreRoll`) is enough to sound right, but the
/// CELT energy predictor converges only ~24 dB per 80 ms: measured against a continuous decode, a
/// cold start 80 ms early is ~26 dB off, 320 ms early ~89 dB (float-exact). Seeking must give the
/// same samples as playback (render caches, scrubbing), so we pay the extra few packets.
pub const OPUS_PRE_ROLL: u32 = 4 * 3840;

/// Channel order for Vorbis-ordered surround (Opus mapping family 1, RFC 7845 §5.1.1.2): output
/// channel → decoded channel, giving the WAV/SMPTE order (L R C LFE back… side…) used elsewhere.
fn vorbis_to_wav_order(channels: usize) -> Option<&'static [usize]> {
    Some(match channels {
        3 => &[0, 2, 1],
        5 => &[0, 2, 1, 3, 4],
        6 => &[0, 2, 1, 5, 3, 4],
        7 => &[0, 2, 1, 6, 5, 3, 4],
        8 => &[0, 2, 1, 7, 5, 6, 3, 4],
        _ => return None,
    })
}

/// Channel order for AAC surround (ISO/IEC 14496-3 Table 1.19, our decoder's element order: C, L R,
/// surrounds, LFE): output channel → decoded channel, giving the WAV/SMPTE order (L R C LFE Ls Rs)
/// used elsewhere, as the AC-3 decoder does and the AAC encoder's caller undoes on export. Only the
/// unambiguous channel configurations 3–6, 11 (6.1: … LFE, back centre, sides) and 12 (7.1: … LFE,
/// backs, sides), and program config elements shaped like 3–6 (see
/// [`filmcraft_aac::speaker_config`]); 1, 2, 7 and other PCE layouts keep the decoded order.
fn aac_to_wav_order(channel_config: u8) -> Option<&'static [usize]> {
    Some(match channel_config {
        3 => &[1, 2, 0],
        4 => &[1, 2, 0, 3],
        5 => &[1, 2, 0, 3, 4],
        6 => &[1, 2, 0, 5, 3, 4],
        11 => &[1, 2, 0, 6, 5, 3, 4],
        12 => &[1, 2, 0, 7, 5, 6, 3, 4],
        _ => return None,
    })
}

/// The number of channels AudioSpecificConfig `asc` decodes to, counting the elements of a program
/// config element when the channel configuration is 0. `None` if it can't be read or names none.
pub(crate) fn aac_channels(asc: &[u8]) -> Option<u32> {
    let n = filmcraft_aac::AudioSpecificConfig::parse(asc).ok()?.channels();
    u32::try_from(n).ok().filter(|&n| n > 0)
}

/// `channels` reordered by `order` (output channel → decoded channel). A decode whose channel count
/// does not match the order is returned unchanged.
fn reorder(mut channels: Vec<Vec<f32>>, order: Option<&[usize]>) -> Vec<Vec<f32>> {
    match order {
        Some(order) if order.len() == channels.len() => order.iter().map(|&c| channels.get_mut(c).map(std::mem::take).unwrap_or_default()).collect(),
        _ => channels,
    }
}

/// Duration of an Opus packet in 48 kHz samples from its TOC and frame count (RFC 6716 §3.1),
/// without parsing frame lengths. For a multistream packet this is the first stream's TOC, which
/// every stream shares. `None` for an empty or invalid (> 120 ms) packet.
pub fn opus_packet_samples(data: &[u8]) -> Option<usize> {
    let toc = filmcraft_opus::Toc::parse(*data.first()?);
    let frames = match data[0] & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => (*data.get(1)? & 0x3F) as usize,
    };
    let n = toc.frame_samples_48k() * frames;
    (n > 0 && n <= 5760).then_some(n)
}

/// A packet decoder producing planar f32.
pub struct PacketDecoder {
    inner: Inner,
    pub channels: usize,
    /// Test hook (see `fail_next_decode`): when set, the next decode fails without touching the
    /// inner decoder, as a corrupt packet would.
    fail_next: bool,
}

impl PacketDecoder {
    pub fn new(codec: CodecType, sample_rate: u32, extra: Option<Vec<u8>>) -> Result<Self> {
        let mut p = CodecParameters::new();
        p.for_codec(codec).with_sample_rate(sample_rate);
        if let Some(x) = extra {
            p.with_extra_data(x.into_boxed_slice());
        }
        let dec = symphonia::default::get_codecs().make(&p, &DecoderOptions::default()).map_err(|e| CodecError::Unsupported(e.to_string()))?;
        Ok(Self { inner: Inner::Symphonia(dec), channels: 0, fail_next: false })
    }
    /// AAC: our decoder for AAC-LC and the AAC-LC core of HE-AAC (v1/v2); symphonia for other
    /// object types. `sample_rate` is the stream's output rate: when it is twice the core rate
    /// (HE-AAC, see [`aac_output_rate`]) the decoded core is upsampled to it.
    pub fn aac(asc: &[u8], sample_rate: u32) -> Result<Self> {
        if let Ok(dec) = filmcraft_aac::Decoder::new(asc) {
            let up = upsamples_core(dec.sample_rate(), sample_rate).then(|| Box::new(Upsample2x::new(dec.channels())));
            return Ok(Self { inner: Inner::Aac { dec: Box::new(dec), asc: asc.to_vec(), up }, channels: 0, fail_next: false });
        }
        Self::new(CODEC_TYPE_AAC, sample_rate, Some(asc.to_vec()))
    }
    /// Opus from an `OpusHead` (Matroska `CodecPrivate`, Ogg) or a `dOps` box payload. Output is
    /// 48 kHz; pre-skip is *not* trimmed here (Matroska `CodecDelay` / MP4 edit lists do that).
    pub fn opus(head: filmcraft_opus::OpusHead) -> Result<Self> {
        let dec = filmcraft_opus::Decoder::from_head(head, OPUS_RATE).map_err(|e| CodecError::Unsupported(format!("Opus: {e}")))?;
        let channels = dec.channels();
        let order = if dec.head().mapping_family == 1 { vorbis_to_wav_order(channels) } else { None };
        Ok(Self { inner: Inner::Opus { dec: Box::new(dec), order }, channels, fail_next: false })
    }
    /// MPEG-1/2 audio layer I, II (our decoder: symphonia rejects the bit rate / mode
    /// combinations ISO/IEC 11172-3 does not allow, such as ffmpeg's default 384 kbit/s mono MP2)
    /// or III (symphonia).
    pub fn mpeg_audio(layer: u8, sample_rate: u32) -> Result<Self> {
        let codec = match layer {
            1 | 2 => return Ok(Self { inner: Inner::Mpa(Box::default()), channels: 0, fail_next: false }),
            _ => CODEC_TYPE_MP3,
        };
        Self::new(codec, sample_rate, None)
    }
    /// MPEG-1/2 audio of a layer the frame headers name (see [`mpeg_audio_layer`]): MP4's
    /// `esds` object types 0x69 / 0x6B and QuickTime's `.mp3` / `.mp2` cover layers I–III alike
    /// (ffmpeg stores MP2 as `mp4a` + 0x6B).
    pub fn lazy_mpeg_audio(sample_rate: u32) -> Self {
        Self { inner: Inner::MpegPending(sample_rate), channels: 0, fail_next: false }
    }
    /// AAC configured by [`Self::ensure_aac`] from in-band headers (ADTS, LATM).
    pub fn lazy_aac() -> Self {
        Self { inner: Inner::AacPending, channels: 0, fail_next: false }
    }
    /// (Re)configure for the AudioSpecificConfig `asc` unless it is the current one.
    pub fn ensure_aac(&mut self, asc: &[u8]) -> Result<()> {
        if let Inner::Aac { asc: cur, .. } = &self.inner
            && cur == asc
        {
            return Ok(());
        }
        let dec = filmcraft_aac::Decoder::new(asc).map_err(|e| CodecError::Unsupported(format!("AAC: {e}")))?;
        self.inner = Inner::Aac { dec: Box::new(dec), asc: asc.to_vec(), up: None };
        Ok(())
    }
    /// AC-3 and E-AC-3 (ATSC A/52, Annex E).
    pub fn ac3() -> Result<Self> {
        Ok(Self { inner: Inner::Ac3(Box::new(filmcraft_ac3::Decoder::new())), channels: 0, fail_next: false })
    }
    /// An E-AC-3 7.1 track (see [`eac3_programme_7_1`]): eight channels in WAV order, L R C LFE,
    /// Lrs Rrs (back), Ls Rs (side).
    pub fn eac3_7_1() -> Self {
        Self { inner: Inner::Eac3Programme { programme: Box::default(), core: Box::default(), core_last: false }, channels: 8, fail_next: false }
    }
    /// Whether this decodes Opus (which needs [`OPUS_PRE_ROLL`] of pre-roll after a seek).
    pub fn is_opus(&self) -> bool {
        matches!(self.inner, Inner::Opus { .. })
    }
    pub fn for_isobmff(c: &filmcraft_isobmff::CodecConfig, rate: u32) -> Result<Self> {
        use filmcraft_isobmff::CodecConfig as C;
        match c {
            C::Aac(a) => Self::aac(&a.asc, if rate > 0 { rate } else { a.sample_rate }),
            C::Mp3 => Ok(Self::lazy_mpeg_audio(rate)),
            C::Ac3 { .. } | C::Eac3 { .. } => Self::ac3(),
            C::Alac { cookie } => Self::new(CODEC_TYPE_ALAC, rate, Some(cookie.clone())),
            // the decoder needs the STREAMINFO body: `dfLa` holds it after the 4-byte block header
            C::Flac(f) => Self::new(CODEC_TYPE_FLAC, rate, f.metadata_blocks.get(4..38).map(<[u8]>::to_vec)),
            C::Opus(o) => Self::opus(filmcraft_opus::OpusHead::from_dops(&o.to_bytes()).map_err(|e| CodecError::Unsupported(format!("Opus: {e}")))?),
            other => Err(CodecError::Unsupported(format!("{} audio", other.name()))),
        }
    }
    /// Test hook: make the next [`decode`](Self::decode) call return an ordinary decode error, as
    /// a corrupt packet would. The inner decoder is not advanced.
    #[cfg(test)]
    pub(crate) fn fail_next_decode(&mut self) {
        self.fail_next = true;
    }

    /// Decode one packet into planar channels.
    pub fn decode(&mut self, data: &[u8], ts: u64) -> Result<Vec<Vec<f32>>> {
        if self.fail_next {
            self.fail_next = false;
            return Err(CodecError::Decode("injected test failure".into()));
        }
        if let Inner::MpegPending(rate) = self.inner {
            let layer = mpeg_audio_layer(data).ok_or_else(|| CodecError::Decode("MPEG audio: no frame header".into()))?;
            self.inner = Self::mpeg_audio(layer, rate)?.inner;
        }
        let dec = match &mut self.inner {
            Inner::Aac { dec, up, .. } => {
                let mut out = dec.decode(data).map_err(|e| CodecError::Decode(e.to_string()))?;
                if let Some(up) = up {
                    out = up.process(out);
                }
                // a program config element that spells out a configuration has its speakers
                let out = reorder(out, aac_to_wav_order(filmcraft_aac::speaker_config(dec.config())));
                self.channels = out.len();
                return Ok(out);
            }
            Inner::Opus { dec, order } => {
                // A corrupt packet is concealed like a lost one (keeps timing and decoder state), at
                // its own length when its framing parses.
                let out = match dec.decode(Some(data)) {
                    Ok(o) => o,
                    Err(_) => dec.conceal(Some(data)).map_err(|e| CodecError::Decode(e.to_string()))?,
                };
                let out = reorder(out, *order);
                self.channels = out.len();
                return Ok(out);
            }
            Inner::Symphonia(d) => d,
            Inner::AacPending => return Err(CodecError::Decode("AAC: no configuration yet".into())),
            Inner::MpegPending(_) => return Err(CodecError::Decode("MPEG audio: no frame header".into())),
            Inner::Ac3(d) => {
                // a packet may hold several syncframes (MP4 / Matroska); E-AC-3 dependent
                // substreams and further programs decode to no channels and are skipped
                let mut out: Vec<Vec<f32>> = Vec::new();
                let mut p = 0;
                while p < data.len() {
                    let f = d.decode(&data[p..]).map_err(|e| CodecError::Decode(e.to_string()))?;
                    p += f.header.frame_bytes;
                    if f.channels.is_empty() {
                        continue;
                    }
                    if out.is_empty() {
                        out = f.channels;
                    } else {
                        for (o, c) in out.iter_mut().zip(f.channels) {
                            o.extend(c);
                        }
                    }
                }
                self.channels = out.len();
                return Ok(out);
            }
            Inner::Eac3Programme { programme, core, core_last } => {
                let mut out: Vec<Vec<f32>> = Vec::new();
                for unit in ac3_access_units(data) {
                    // A decoder's overlap is valid only for the unit right before: on a switch
                    // between the two it starts clean.
                    if ac3_has_dependent(unit) {
                        if *core_last {
                            programme.reset();
                        }
                        if let Ok(f) = programme.decode(unit) {
                            append_channels(&mut out, f.channels);
                            *core_last = false;
                            continue;
                        }
                    }
                    if !*core_last {
                        core.reset();
                    }
                    *core_last = true;
                    let mut p = 0;
                    while let Some(rest) = unit.get(p..).filter(|r| !r.is_empty()) {
                        let f = core.decode(rest).map_err(|e| CodecError::Decode(e.to_string()))?;
                        p += f.header.frame_bytes.max(1);
                        if !f.channels.is_empty() {
                            append_channels(&mut out, core_into_7_1(f.channels, f.header.acmod, f.header.lfeon));
                        }
                    }
                }
                self.channels = out.len();
                return Ok(out);
            }
            Inner::Mpa(d) => {
                // a packet holds one frame or several; a damaged first frame is an error, damage
                // after a good frame ends the packet
                let mut out: Vec<Vec<f32>> = Vec::new();
                let mut p = 0;
                while let Some(rest) = data.get(p..).filter(|r| !r.is_empty()) {
                    let f = match d.decode(rest) {
                        Ok(f) => f,
                        Err(e) if out.is_empty() => return Err(CodecError::Decode(e.to_string())),
                        Err(_) => break,
                    };
                    p += f.header.frame_bytes;
                    if out.is_empty() {
                        out = f.channels;
                    } else if out.len() == f.channels.len() {
                        for (o, c) in out.iter_mut().zip(f.channels) {
                            o.extend(c);
                        }
                    } else {
                        break;
                    }
                }
                self.channels = out.len();
                return Ok(out);
            }
        };
        let pkt = Packet::new_from_slice(0, ts, 0, data);
        let buf = dec.decode(&pkt).map_err(|e| CodecError::Decode(e.to_string()))?;
        let spec = *buf.spec();
        let ch = spec.channels.count().max(1);
        self.channels = ch;
        let mut sb = SampleBuffer::<f32>::new(buf.capacity() as u64, spec);
        sb.copy_interleaved_ref(buf);
        let s = sb.samples();
        let n = s.len() / ch;
        let mut out = vec![Vec::with_capacity(n); ch];
        for i in 0..n {
            for (c, o) in out.iter_mut().enumerate() {
                o.push(s[i * ch + c]);
            }
        }
        Ok(out)
    }
    pub fn reset(&mut self) {
        match &mut self.inner {
            Inner::Aac { dec, asc, up } => {
                if let Ok(d) = filmcraft_aac::Decoder::new(asc) {
                    **dec = d;
                }
                if let Some(up) = up {
                    up.reset();
                }
            }
            Inner::Mpa(d) => d.reset(),
            Inner::Opus { dec, .. } => dec.reset(),
            Inner::Symphonia(d) => d.reset(),
            Inner::Ac3(d) => d.reset(),
            Inner::Eac3Programme { programme, core, core_last } => {
                programme.reset();
                core.reset();
                *core_last = false;
            }
            Inner::AacPending | Inner::MpegPending(_) => {}
        }
    }
}

/// Append planar `more` to `out` (channel by channel; `out` takes `more`'s channels when empty).
fn append_channels(out: &mut Vec<Vec<f32>>, more: Vec<Vec<f32>>) {
    if out.is_empty() {
        *out = more;
    } else {
        for (o, c) in out.iter_mut().zip(more) {
            o.extend(c);
        }
    }
}

/// The access units of an AC-3 / E-AC-3 packet: each primary syncframe (see
/// [`filmcraft_ac3::Header::is_primary`]) with the syncframes after it up to the next primary
/// one. A packet whose first syncframe does not parse is one unit.
pub fn ac3_access_units(packet: &[u8]) -> Vec<&[u8]> {
    let mut units = Vec::new();
    let (mut start, mut p) = (0, 0);
    while let Some(h) = packet.get(p..).and_then(|rest| filmcraft_ac3::parse_header(rest).ok()) {
        if h.is_primary() && p > start {
            units.extend(packet.get(start..p));
            start = p;
        }
        p = p.saturating_add(h.frame_bytes.max(1));
    }
    if start < packet.len() {
        units.extend(packet.get(start..));
    }
    units
}

/// Whether an access unit holds an E-AC-3 dependent substream.
fn ac3_has_dependent(unit: &[u8]) -> bool {
    let mut p = 0;
    while let Some(h) = unit.get(p..).and_then(|rest| filmcraft_ac3::parse_header(rest).ok()) {
        if h.strmtyp == 1 {
            return true;
        }
        p = p.saturating_add(h.frame_bytes.max(1));
    }
    false
}

/// Whether an E-AC-3 track whose first packet is `first` is a 7.1 programme
/// [`PacketDecoder::eac3_7_1`] decodes: its first access unit is the 3/2 + LFE core followed by
/// the dependent substream carrying the four surround channels.
pub fn eac3_programme_7_1(first: &[u8]) -> bool {
    ac3_access_units(first).first().is_some_and(|unit| filmcraft_ac3::ProgrammeDecoder::accepts(unit))
}

/// A decoded AC-3 programme (WAV order: fronts, LFE, surrounds) placed in 7.1 WAV order (L R C
/// LFE, Lrs Rrs, Ls Rs): its surrounds on the sides, a single surround on both sides at -3 dB,
/// 1+1 on the fronts; speakers it lacks are silent.
fn core_into_7_1(channels: Vec<Vec<f32>>, acmod: u8, lfeon: bool) -> Vec<Vec<f32>> {
    const K: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let len = channels.first().map_or(0, Vec::len);
    let mut out = vec![vec![0.0; len]; 8];
    let fronts: &[usize] = match acmod & 7 {
        1 => &[2],
        3 | 5 | 7 => &[0, 1, 2],
        _ => &[0, 1],
    };
    let lfe: &[usize] = if lfeon { &[3] } else { &[] };
    let mut it = channels.into_iter();
    for &slot in fronts.iter().chain(lfe) {
        if let (Some(c), Some(dst)) = (it.next(), out.get_mut(slot)) {
            *dst = c;
        }
    }
    let surrounds: Vec<Vec<f32>> = it.collect();
    match surrounds.as_slice() {
        [s] => {
            let s: Vec<f32> = s.iter().map(|v| v * K).collect();
            out[6] = s.clone();
            out[7] = s;
        }
        [ls, rs, ..] => {
            out[6] = ls.clone();
            out[7] = rs.clone();
        }
        [] => {}
    }
    out
}

/// The layer (1, 2 or 3) named by the MPEG-1/2 audio frame header that starts `frame`: the 12-bit
/// sync word (11 bits for MPEG-2.5), then `ID` and the 2-bit `layer` field, 3 for layer I down to 1
/// for layer III (ISO/IEC 11172-3 §2.4.2.3). `None` without a sync word or for the reserved layer 0.
pub fn mpeg_audio_layer(frame: &[u8]) -> Option<u8> {
    match *frame {
        [0xFF, b1, ..] if b1 & 0xE0 == 0xE0 && (b1 >> 1) & 3 != 0 => Some(4 - ((b1 >> 1) & 3)),
        _ => None,
    }
}

/// The output rate of an AAC stream: twice the core rate for HE-AAC (ISO/IEC 14496-3 §1.6.5).
/// Explicit signalling names the rate in the `AudioSpecificConfig`; with implicit signalling (an
/// AAC-LC config at 24 kHz or less) SBR is only visible as fill-element data in the access units,
/// so the first ones are decoded to look for it. `None` if `asc` is not one our decoder reads.
pub fn aac_output_rate<'a>(asc: &[u8], first_units: impl IntoIterator<Item = &'a [u8]>) -> Option<u32> {
    let mut dec = filmcraft_aac::Decoder::new(asc).ok()?;
    let core = dec.sample_rate();
    if let Some(ext) = dec.config().extension_sample_rate {
        // Only twice the core rate is upsampled to; any other signalled rate plays the core.
        return Some(if upsamples_core(core, ext) { ext } else { core });
    }
    if core <= 24_000 {
        for au in first_units {
            let _ = dec.decode(au);
            if dec.sbr() {
                return Some(core * 2);
            }
        }
    }
    Some(core)
}

/// Whether [`PacketDecoder::aac`] upsamples a decoded AAC core at `core` Hz to `rate` (HE-AAC).
fn upsamples_core(core: u32, rate: u32) -> bool {
    core.checked_mul(2) == Some(rate)
}

/// A codec whose packets all decode to the same number of samples (see [`fixed_packet_samples`]).
#[derive(Clone, Copy, Debug)]
pub enum FixedFrames<'a> {
    /// AAC with this AudioSpecificConfig.
    Aac(&'a [u8]),
    /// MPEG-1/2 audio, layer I, II or III.
    MpegAudio,
    /// AC-3 (and E-AC-3 in a stream of single syncframes, MPEG-TS).
    Ac3,
    /// E-AC-3 packets of whole syncframes (MP4, Matroska): an access unit may hold several
    /// syncframes and dependent substreams.
    Eac3,
}

/// Samples each packet decodes to at the stream's output `rate`, for codecs where that is the same
/// for every packet: AAC 1024 (2048 when [`PacketDecoder::aac`] upsamples an HE-AAC core); MPEG
/// audio and AC-3 from the frame header of `first`, the stream's first packet; E-AC-3 from the
/// syncframes of the program we decode in `first`. `None` when it is not known: an AAC
/// configuration our decoder does not read, a header that does not parse, or a header whose rate
/// is not `rate`.
pub fn fixed_packet_samples(codec: FixedFrames, first: &[u8], rate: u32) -> Option<i64> {
    let mpegts = match codec {
        FixedFrames::Aac(asc) => {
            let core = filmcraft_aac::Decoder::new(asc).ok()?.sample_rate();
            return Some(if upsamples_core(core, rate) { 2048 } else { 1024 });
        }
        FixedFrames::Eac3 => {
            let mut samples = 0usize;
            let mut p = 0;
            while let Some(h) = first.get(p..).and_then(|b| filmcraft_ac3::parse_header(b).ok()) {
                if h.is_primary() {
                    if h.sample_rate != rate {
                        return None;
                    }
                    samples += h.samples();
                }
                p += h.frame_bytes;
            }
            return i64::try_from(samples).ok().filter(|&n| n > 0);
        }
        FixedFrames::MpegAudio => filmcraft_mpegts::Codec::MpegAudio,
        FixedFrames::Ac3 => filmcraft_mpegts::Codec::Ac3,
    };
    let f = filmcraft_mpegts::frame_info(&mpegts, first)?;
    (f.sample_rate == rate && f.samples > 0).then_some(f.samples as i64)
}

/// Where the container puts one audio packet, for [`contiguous_starts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketTime {
    /// Its timestamp, in output samples.
    pub stamp: i64,
    /// Whether `stamp` is the packet's own. A Matroska frame after the first in a laced block
    /// without a duration repeats the block's timestamp.
    pub stamped: bool,
    /// Samples it decodes to, when known.
    pub samples: Option<i64>,
}

/// Packet start positions in output samples: each packet starts where the previous one ends,
/// unless its own timestamp is more than `tolerance` samples from there (a real gap or overlap in
/// the recording) or the previous packet's length is unknown; then it starts at its timestamp.
///
/// Container timestamps are coarser than a sample. Matroska stores milliseconds, and a remux to MP4
/// (OBS's) turns that rounding into uneven sample durations: a 1024-sample AAC frame at 48 kHz lasts
/// 21.33 ms, so frames are stamped at 0, 1008, 2064, 3072… Placing each decoded packet at its
/// stamp overwrote the end of one packet and left a hole of silence after another, a click every
/// few packets: crackling throughout playback and export (#236).
pub fn contiguous_starts(packets: impl IntoIterator<Item = PacketTime>, tolerance: i64) -> Vec<i64> {
    let tolerance = tolerance.max(0).unsigned_abs();
    let mut next: Option<i64> = None;
    packets
        .into_iter()
        .map(|p| {
            let start = match next {
                Some(n) if !p.stamped || n.abs_diff(p.stamp) <= tolerance => n,
                _ => p.stamp,
            };
            next = p.samples.and_then(|k| start.checked_add(k));
            start
        })
        .collect()
}

/// Taps on each side of the interpolation point in [`Upsample2x`].
const UPSAMPLE_HALF: usize = 12;

/// Input samples [`Upsample2x`] delays its output by: 481, the delay of the SBR filterbanks (962
/// output samples), which HE-AAC encoders and the container's priming count on.
const UPSAMPLE_DELAY: usize = 481;

/// Input samples [`Upsample2x`] keeps per channel.
const UPSAMPLE_HISTORY: usize = UPSAMPLE_DELAY + UPSAMPLE_HALF;

/// 2× upsampler for HE-AAC. Our decoder reconstructs the AAC-LC core at half the output rate and
/// not yet the SBR high band, so the core is interpolated to the output rate: timing and pitch are
/// right and the band above the core's Nyquist stays empty. Even outputs are the input samples,
/// odd ones a Blackman-windowed sinc half-band interpolation over 2 × [`UPSAMPLE_HALF`] inputs.
/// The output is delayed by [`UPSAMPLE_DELAY`] input samples, as an SBR decoder's is (it played
/// about 20 ms early before); the state carries across packets, so a seek primed with the
/// preceding packet gives the same samples as continuous decoding.
#[derive(Clone)]
pub struct Upsample2x {
    taps: [f32; 2 * UPSAMPLE_HALF],
    /// The last [`UPSAMPLE_HISTORY`] input samples per channel.
    hist: Vec<Vec<f32>>,
}

impl Upsample2x {
    pub fn new(channels: usize) -> Self {
        let m = UPSAMPLE_HALF as f64;
        let mut taps = [0f32; 2 * UPSAMPLE_HALF];
        let mut sum = 0.0;
        for (k, t) in taps.iter_mut().enumerate() {
            // distance from the interpolation point (halfway between two inputs)
            let x = k as f64 - m + 0.5;
            let sinc = (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x);
            let w = 0.42 + 0.5 * (std::f64::consts::PI * x / m).cos() + 0.08 * (2.0 * std::f64::consts::PI * x / m).cos();
            *t = (sinc * w) as f32;
            sum += sinc * w;
        }
        for t in &mut taps {
            *t = (*t as f64 / sum) as f32;
        }
        Self { taps, hist: vec![vec![0.0; UPSAMPLE_HISTORY]; channels] }
    }

    pub fn reset(&mut self) {
        for h in &mut self.hist {
            h.fill(0.0);
        }
    }

    pub fn process(&mut self, input: Vec<Vec<f32>>) -> Vec<Vec<f32>> {
        // A changed channel count is a new layout: history of channels that were absent meanwhile
        // (or that held other speakers) would put a step into the output.
        if self.hist.len() != input.len() {
            self.hist = vec![vec![0.0; UPSAMPLE_HISTORY]; input.len()];
        }
        let m = UPSAMPLE_HALF;
        input
            .into_iter()
            .zip(&mut self.hist)
            .map(|(x, hist)| {
                let mut buf = std::mem::take(hist);
                buf.extend_from_slice(&x);
                let mut out = Vec::with_capacity(x.len() * 2);
                // output pair i is centred on buf[i + m]: the sample itself, then the point halfway
                // to the next one from buf[i + 1 ..= i + 2m]
                for w in buf.windows(2 * m + 1).take(x.len()) {
                    out.push(w.get(m).copied().unwrap_or(0.0));
                    out.push(w.get(1..).unwrap_or_default().iter().zip(&self.taps).map(|(a, b)| a * b).sum());
                }
                *hist = buf.split_off(buf.len().saturating_sub(UPSAMPLE_HISTORY));
                out
            })
            .collect()
    }
}

/// Whether AC-3 and E-AC-3 audio decode (our ATSC A/52 decoder).
pub const AC3_DECODER: bool = true;

/// An AudioSpecificConfig for AAC with these parameters (ISO/IEC 14496-3 §1.6.2.1, GA specific
/// config with no extension flags).
fn asc_bytes(object_type: u8, sf_index: u8, channel_config: u8) -> Vec<u8> {
    let v = ((object_type as u16) << 11) | ((sf_index as u16 & 15) << 7) | ((channel_config as u16 & 15) << 3);
    v.to_be_bytes().to_vec()
}

/// An ADTS frame (ISO/IEC 13818-7 §6.2): the equivalent AudioSpecificConfig and the raw data
/// block. Frames with several raw data blocks are not split (`None`).
pub fn adts_split(frame: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    if frame.len() < 7 || frame[0] != 0xFF || frame[1] & 0xF6 != 0xF0 {
        return None;
    }
    let protection_absent = frame[1] & 1 != 0;
    let profile = frame[2] >> 6;
    let sf = (frame[2] >> 2) & 15;
    let ch = ((frame[2] & 1) << 2) | (frame[3] >> 6);
    let len = (((frame[3] & 3) as usize) << 11) | (frame[4] as usize) << 3 | (frame[5] as usize) >> 5;
    if frame[6] & 3 != 0 {
        return None;
    }
    let hdr = if protection_absent { 7 } else { 9 };
    let end = len.min(frame.len());
    (end > hdr).then(|| (asc_bytes(profile + 1, sf, ch), &frame[hdr..end]))
}

/// The parts of a LATM StreamMuxConfig (ISO/IEC 14496-3 §1.7.3) we decode: one program, one
/// layer, AAC-LC, variable frame length (type 0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LatmConfig {
    pub asc: Vec<u8>,
    pub sample_rate: u32,
    pub channels: u32,
}

const AAC_RATES: [u32; 13] = [96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350];

fn latm_value(r: &mut filmcraft_bitstream::BitReader) -> Option<u32> {
    let n = r.read_bits(2).ok()? + 1;
    r.read_bits(8 * n).ok()
}

/// The program config element `r` has reached inside a `StreamMuxConfig`'s
/// `AudioSpecificConfig`, leaving the reader after it. The element aligns its comment to a byte of
/// the `AudioSpecificConfig`, which may start at any bit of a LATM frame, and it starts on such a
/// byte itself: so the bits are lined up from here to read it.
fn latm_program_config(r: &mut filmcraft_bitstream::BitReader) -> Option<filmcraft_aac::ProgramConfig> {
    let mut rest = r.clone();
    let mut lined_up = Vec::with_capacity(rest.bits_left() / 8);
    while let Ok(b) = rest.read_bits(8) {
        lined_up.push(b as u8);
    }
    let mut pce = filmcraft_bitstream::BitReader::new(&lined_up);
    let config = filmcraft_aac::ProgramConfig::parse(&mut pce).ok()?;
    r.skip(pce.position()).ok()?;
    Some(config)
}

/// StreamMuxConfig after `useSameStreamMux`, leaving the reader after it.
fn stream_mux_config(r: &mut filmcraft_bitstream::BitReader) -> Option<LatmConfig> {
    let version = r.read_bits(1).ok()?;
    let version_a = if version == 1 { r.read_bits(1).ok()? } else { 0 };
    if version_a != 0 {
        return None;
    }
    if version == 1 {
        latm_value(r)?; // taraBufferFullness
    }
    let _all_same_framing = r.read_bits(1).ok()?;
    let sub_frames = r.read_bits(6).ok()?;
    let programs = r.read_bits(4).ok()?;
    let layers = r.read_bits(3).ok()?;
    if sub_frames != 0 || programs != 0 || layers != 0 {
        return None;
    }
    let asc_len = if version == 1 { Some(latm_value(r)? as usize) } else { None };
    let asc_start = r.position();
    // AudioSpecificConfig
    let aot = r.read_bits(5).ok()?;
    let sf = r.read_bits(4).ok()?;
    if aot != 2 || sf == 15 {
        return None;
    }
    let ch = r.read_bits(4).ok()?;
    let frame_length_flag = r.read_bits(1).ok()?;
    let depends_on_core = r.read_bits(1).ok()?;
    let _extension = r.read_bits(1).ok()?;
    if frame_length_flag != 0 || depends_on_core != 0 {
        return None;
    }
    let sample_rate = *AAC_RATES.get(sf as usize)?;
    let (asc, channels) = if ch == 0 {
        // the layout is in a program config element: without it, 5.1 played as silent stereo
        let pce = latm_program_config(r)?;
        let cfg = filmcraft_aac::AudioSpecificConfig { pce: Some(pce), ..filmcraft_aac::AudioSpecificConfig::lc(sf as u8, 0) };
        let channels = u32::try_from(cfg.channels()).ok().filter(|&n| n > 0)?;
        (cfg.to_bytes().ok()?, channels)
    } else {
        // `ch` is an index into ISO/IEC 14496-3 Table 1.19, not a count: 7 and 12 are eight
        // channels, 11 is seven, and a reserved configuration has no layout
        let layout = filmcraft_aac::config_layout(ch as u8)?;
        (asc_bytes(2, sf as u8, ch as u8), layout.iter().map(|e| e.0.channels() as u32).sum())
    };
    // what ascLen counts past the fields read here is fill
    if let Some(len) = asc_len {
        r.skip(len.saturating_sub(r.position().saturating_sub(asc_start))).ok()?;
    }
    let frame_length_type = r.read_bits(3).ok()?;
    if frame_length_type != 0 {
        return None;
    }
    r.read_bits(8).ok()?; // latmBufferFullness
    if r.read_bits(1).ok()? == 1 {
        // otherData
        if version == 1 {
            latm_value(r)?;
        } else {
            loop {
                let esc = r.read_bits(1).ok()?;
                r.read_bits(8).ok()?;
                if esc == 0 {
                    break;
                }
            }
        }
    }
    if r.read_bits(1).ok()? == 1 {
        r.read_bits(8).ok()?; // crcCheckSum
    }
    Some(LatmConfig { asc, sample_rate, channels })
}

/// The configuration carried in a LOAS frame (`None` if it reuses an earlier one or is not
/// supported).
pub fn latm_config(frame: &[u8]) -> Option<LatmConfig> {
    if frame.len() < 4 || frame[0] != 0x56 || frame[1] & 0xE0 != 0xE0 {
        return None;
    }
    let mut r = filmcraft_bitstream::BitReader::new(&frame[3..]);
    if r.read_bits(1).ok()? == 1 {
        return None; // useSameStreamMux
    }
    stream_mux_config(&mut r)
}

/// A LOAS/LATM frame: its AudioSpecificConfig and the AAC payload of the single sub-frame.
/// `last` is the configuration of earlier frames (used by frames that set useSameStreamMux,
/// updated by frames that carry one).
pub fn latm_split(frame: &[u8], last: &mut Option<LatmConfig>) -> Option<(Vec<u8>, Vec<u8>)> {
    if frame.len() < 4 || frame[0] != 0x56 || frame[1] & 0xE0 != 0xE0 {
        return None;
    }
    let mut r = filmcraft_bitstream::BitReader::new(&frame[3..]);
    let same = r.read_bits(1).ok()? == 1;
    let cfg = if same {
        last.clone()?
    } else {
        let c = stream_mux_config(&mut r)?;
        *last = Some(c.clone());
        c
    };
    // PayloadLengthInfo (frameLengthType 0) then PayloadMux, bit-aligned
    let mut len = 0usize;
    loop {
        let b = r.read_bits(8).ok()? as usize;
        len += b;
        if b != 255 {
            break;
        }
    }
    // Each payload byte is a byte of this frame: a longer claim is truncated, and must not size the buffer.
    if len > frame.len() {
        return None;
    }
    let mut payload = Vec::with_capacity(len);
    for _ in 0..len {
        payload.push(r.read_bits(8).ok()? as u8);
    }
    Some((cfg.asc, payload))
}

/// Blu-ray / AVCHD LPCM packet header (4 bytes before the samples).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlurayLpcm {
    pub sample_rate: u32,
    pub channels: usize,
    pub bits: u32,
}

/// Channels of each channel_assignment code (mono, stereo, 3/0, 2/1, 3/1, 2/2, 3/2, 3/2+LFE,
/// 3/4, 3/4+LFE).
const BD_LPCM_CHANNELS: [usize; 12] = [0, 1, 0, 2, 3, 3, 4, 4, 5, 6, 7, 8];

pub fn bluray_lpcm_header(p: &[u8]) -> Option<BlurayLpcm> {
    if p.len() < 4 {
        return None;
    }
    let channels = *BD_LPCM_CHANNELS.get((p[2] >> 4) as usize).filter(|&&c| c > 0)?;
    let sample_rate = match p[2] & 15 {
        1 => 48_000,
        4 => 96_000,
        5 => 192_000,
        _ => return None,
    };
    let bits = match p[3] >> 6 {
        1 => 16,
        2 => 20,
        3 => 24,
        _ => return None,
    };
    Some(BlurayLpcm { sample_rate, channels, bits })
}

/// Decode one Blu-ray LPCM packet (big-endian; channels padded to an even count; 20-bit
/// samples are stored in 24 bits).
pub fn decode_bluray_lpcm(p: &[u8]) -> Option<Vec<Vec<f32>>> {
    let h = bluray_lpcm_header(p)?;
    let coded = (h.channels + 1) & !1;
    let bps = if h.bits == 16 { 2 } else { 3 };
    let data = &p[4..];
    let n = data.len() / (coded * bps);
    let mut out = vec![Vec::with_capacity(n); h.channels];
    for k in 0..n {
        for (c, o) in out.iter_mut().enumerate() {
            let at = (k * coded + c) * bps;
            let v = if bps == 2 {
                i16::from_be_bytes([data[at], data[at + 1]]) as f32 / 32768.0
            } else {
                (i32::from_be_bytes([data[at], data[at + 1], data[at + 2], 0]) >> 8) as f32 / 8_388_608.0
            };
            o.push(v);
        }
    }
    Some(out)
}

/// Bytes per two sample frames of DVD LPCM.
pub fn dvd_lpcm_group_bytes(channels: usize, bits: u32) -> usize {
    match bits {
        16 => 4 * channels,
        20 => 5 * channels,
        _ => 6 * channels,
    }
}

/// Decode DVD-Video LPCM (big-endian). 16-bit samples are interleaved; 20- and 24-bit samples
/// come in groups of two frames: the upper 16 bits of all the group's samples, then their low
/// 4 / 8 bits.
pub fn decode_dvd_lpcm(data: &[u8], channels: usize, bits: u32) -> Vec<Vec<f32>> {
    let ch = channels.max(1);
    let group = dvd_lpcm_group_bytes(ch, bits);
    let groups = data.len() / group;
    let mut out = vec![Vec::with_capacity(groups * 2); ch];
    for g in 0..groups {
        let b = &data[g * group..(g + 1) * group];
        for f in 0..2 {
            for (c, o) in out.iter_mut().enumerate() {
                let k = f * ch + c;
                let hi = i16::from_be_bytes([b[2 * k], b[2 * k + 1]]) as i32;
                let v = match bits {
                    16 => hi as f32 / 32768.0,
                    20 => {
                        let nib = b[4 * ch + k / 2];
                        let lo = if k.is_multiple_of(2) { nib >> 4 } else { nib & 15 } as i32;
                        ((hi << 4) | lo) as f32 / 524_288.0
                    }
                    _ => ((hi << 8) | b[4 * ch + k] as i32) as f32 / 8_388_608.0,
                };
                o.push(v);
            }
        }
    }
    out
}

/// The most channels PCM decodes to: more than any real layout (7th-order ambisonics is 64). A
/// damaged QuickTime v2 sound entry declares up to `u32::MAX`, which made [`decode_pcm`] allocate a
/// buffer per declared channel; the channels past this are skipped (their bytes still stride).
pub const MAX_PCM_CHANNELS: usize = 64;

/// Decode interleaved PCM bytes into planar f32 (at most [`MAX_PCM_CHANNELS`] channels).
pub fn decode_pcm(data: &[u8], cfg: &filmcraft_isobmff::PcmConfig) -> Vec<Vec<f32>> {
    let declared = usize::try_from(cfg.channels.max(1)).unwrap_or(usize::MAX);
    let ch = declared.min(MAX_PCM_CHANNELS);
    // #2064: an `ipcm`/`fpcm` entry may declare `bits == 0`, which would make `bps` 0 and
    // `data.len() / 0` panic. The other arms (`sowt`/`twos`/`raw`) already default a 0 sample size
    // to 16/8, and MXF's `decode_pcm` rejects `bps == 0`; this is the path that fell through.
    // Return silence of the right channel count so the worker doesn't crash.
    // (The frame size is checked too: a hostile channel count overflows it on a 32-bit target.)
    let bps = (cfg.bits as usize).div_ceil(8);
    let Some(frame) = bps.checked_mul(declared).filter(|&f| f > 0) else {
        return vec![Vec::new(); ch];
    };
    let n = data.len() / frame;
    let mut out = vec![Vec::with_capacity(n); ch];
    for i in 0..n {
        for (c, o) in out.iter_mut().enumerate() {
            let off = (i * declared + c) * bps;
            let b = &data[off..off + bps];
            let v = match (cfg.bits, cfg.float, cfg.big_endian) {
                (32, true, false) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                (32, true, true) => f32::from_be_bytes([b[0], b[1], b[2], b[3]]),
                (64, true, false) => f64::from_le_bytes(b.try_into().unwrap_or([0; 8])) as f32,
                (64, true, true) => f64::from_be_bytes(b.try_into().unwrap_or([0; 8])) as f32,
                (8, _, _) => {
                    if cfg.signed {
                        b[0] as i8 as f32 / 128.0
                    } else {
                        (b[0] as f32 - 128.0) / 128.0
                    }
                }
                (16, _, false) => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
                (16, _, true) => i16::from_be_bytes([b[0], b[1]]) as f32 / 32768.0,
                (24, _, false) => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
                (24, _, true) => (i32::from_be_bytes([b[0], b[1], b[2], 0]) >> 8) as f32 / 8_388_608.0,
                (32, false, false) => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
                (32, false, true) => i32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
                _ => 0.0,
            };
            o.push(v);
        }
    }
    out
}

#[cfg(test)]
mod decode_pcm_tests {
    use super::*;
    use filmcraft_isobmff::PcmConfig;

    /// #2064: an `ipcm`/`fpcm` entry declaring `bits == 0` used to divide by zero
    /// (`0.div_ceil(8) == 0` → `data.len() / 0`). The other arms (`sowt`/`twos`/`raw`) already
    /// default a 0 sample size to 16/8, and MXF's `decode_pcm` rejects `bps == 0`; this is the
    /// path that fell through. The function now returns silence of the right channel count.
    #[test]
    fn bits_zero_does_not_divide_by_zero() {
        let cfg = PcmConfig { bits: 0, channels: 2, ..Default::default() };
        let out = decode_pcm(&[0u8; 32], &cfg);
        assert_eq!(out.len(), 2, "two channels of silence");
        for ch in &out {
            assert!(ch.is_empty(), "no samples decoded: {ch:?}");
        }
    }

    /// A QuickTime v2 sound entry can declare `u32::MAX` channels; decoding allocated a buffer per
    /// declared channel (about 100 GB of empty `Vec`s). Now at most [`MAX_PCM_CHANNELS`].
    #[test]
    fn a_hostile_channel_count_is_capped() {
        let cfg = PcmConfig { bits: 16, channels: u32::MAX, signed: true, ..Default::default() };
        let out = decode_pcm(&[0u8; 64], &cfg);
        assert_eq!(out.len(), MAX_PCM_CHANNELS);
        assert!(out.iter().all(Vec::is_empty), "a frame is larger than the data");
    }

    /// More channels than the cap: the first ones decode, the rest are skipped but still stride.
    #[test]
    fn channels_past_the_cap_are_skipped() {
        let declared = MAX_PCM_CHANNELS + 2;
        let cfg = PcmConfig { bits: 8, channels: declared as u32, signed: true, ..Default::default() };
        // two frames: channel c of frame f holds f * 100 + c (as i8, small enough to fit)
        let bytes: Vec<u8> = (0..2).flat_map(|f| (0..declared).map(move |c| ((f * 100 + c) % 128) as u8)).collect();
        let out = decode_pcm(&bytes, &cfg);
        assert_eq!(out.len(), MAX_PCM_CHANNELS);
        assert_eq!(out[1], vec![1.0 / 128.0, 101.0 / 128.0]);
        assert_eq!(out[MAX_PCM_CHANNELS - 1].len(), 2);
    }

    /// Sanity check: a normal 16-bit little-endian mono frame round-trips through the matcher.
    #[test]
    fn sixteen_bit_little_endian_mono_decodes() {
        let cfg = PcmConfig { bits: 16, channels: 1, signed: true, ..Default::default() };
        // 4 samples: 0, 32767, -32768, 0 → bytes 00 00, FF 7F, 00 80, 00 00 (little-endian).
        let bytes = [0x00, 0x00, 0xFF, 0x7F, 0x00, 0x80, 0x00, 0x00];
        let out = decode_pcm(&bytes, &cfg);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].len(), 4);
        // 0 and ±32768 are exact; 32767 / 32768 is the closest representable f32 ≈ 0.999969.
        assert_eq!(out[0][0], 0.0);
        assert!((out[0][1] - 1.0).abs() < 1e-4, "{}", out[0][1]);
        assert_eq!(out[0][2], -1.0);
        assert_eq!(out[0][3], 0.0);
    }
}

/// Resample-read `frames` from planar source audio at `src_rate` into a buffer at `rate`,
/// starting at output sample `start` (linear interpolation; the audio crate adds sinc later).
pub fn read_resampled(src: &[Vec<f32>], src_rate: u32, start: i64, frames: usize, rate: u32) -> filmcraft_media::Result<AudioBuffer> {
    if rate == 0 {
        return Err(MediaError::Decode("audio sample rate must be nonzero".into()));
    }
    let ch = src.len().max(1);
    filmcraft_media::validate_audio_buffer_shape(ch, frames)?;
    let mut out = AudioBuffer::silence(rate, ch, frames);
    let total = src.first().map_or(0, Vec::len);
    let ratio = src_rate as f64 / rate as f64;
    for i in 0..frames {
        let pos = (start + i as i64) as f64 * ratio;
        if pos < 0.0 {
            continue;
        }
        let i0 = pos.floor() as usize;
        if i0 >= total {
            break;
        }
        let f = (pos - i0 as f64) as f32;
        for (c, s) in src.iter().enumerate() {
            let a = s[i0];
            let b = s.get(i0 + 1).copied().unwrap_or(a);
            out.channels[c][i] = a + (b - a) * f;
        }
    }
    Ok(out)
}

/// A standalone audio file: the bytes are kept and the decoded PCM lives in the process-wide
/// [`audio_cache`] (`AUDIO_BUDGET`), so importing a music library costs the size of the files and
/// not the size of their samples. A source whose PCM was evicted decodes its file again on the
/// next read.
pub struct AudioFileSource {
    info: MediaInfo,
    rate: u32,
    bytes: Arc<[u8]>,
    key: u64,
}

/// Most decoded PCM (all standalone audio sources together) held at once: ~22 minutes of 48 kHz
/// stereo f32. Beyond it the least recently read sources give their samples up and re-decode on
/// the next read.
pub const AUDIO_BUDGET: usize = 1 << 29;

static PCM: std::sync::LazyLock<filmcraft_media::AudioCache> = std::sync::LazyLock::new(|| filmcraft_media::AudioCache::new(AUDIO_BUDGET));
static NEXT_KEY: AtomicU64 = AtomicU64::new(1);

/// The process-wide cache of decoded standalone-audio PCM (`perf.stats` `decode.audioCacheMB`).
pub fn audio_cache() -> &'static filmcraft_media::AudioCache {
    &PCM
}

pub(crate) fn fresh_key() -> u64 {
    NEXT_KEY.fetch_add(1, Ordering::Relaxed)
}

impl AudioFileSource {
    pub fn decode(name: &str, bytes: Arc<[u8]>) -> Result<Self> {
        let (info, rate, samples) = Self::decode_file(name, &bytes)?;
        let key = fresh_key();
        audio_cache().insert(key, Arc::new(samples));
        Ok(Self { info, rate, bytes, key })
    }

    /// (info, rate, planar samples): the full decode, run once at open and again on a cache miss.
    fn decode_file(name: &str, bytes: &Arc<[u8]>) -> Result<(MediaInfo, u32, Vec<Vec<f32>>)> {
        let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        if matches!(ext.as_str(), "mp2" | "mp3")
            && let Some((layer, rate, samples)) = decode_mpeg_layer12(bytes)?
        {
            let frames = samples.first().map_or(0, Vec::len);
            let info = MediaInfo {
                name: name.to_string(),
                kind: MediaKind::AudioOnly,
                duration: Tick::from_units(frames as i64, rate as i64),
                video: None,
                audio_streams: vec![AudioStreamInfo {
                    sample_rate: rate,
                    channels: samples.len() as u32,
                    codec: format!("MP{layer}"),
                    bits_per_sample: None,
                    name: None,
                }],
                container: ext.to_uppercase(),
                start_timecode: None,
                file_size: Some(bytes.len() as u64),
            };
            return Ok((info, rate, samples));
        }
        if ext == "aac" {
            let (rate, samples) = decode_adts(bytes)?.ok_or_else(|| CodecError::Decode(format!("{name}: no ADTS AAC frames")))?;
            let frames = samples.first().map_or(0, Vec::len);
            let info = MediaInfo {
                name: name.to_string(),
                kind: MediaKind::AudioOnly,
                duration: Tick::from_units(frames as i64, rate as i64),
                video: None,
                audio_streams: vec![AudioStreamInfo {
                    sample_rate: rate,
                    channels: samples.len() as u32,
                    codec: "AAC".into(),
                    bits_per_sample: None,
                    name: None,
                }],
                container: "ADTS".into(),
                start_timecode: None,
                file_size: Some(bytes.len() as u64),
            };
            return Ok((info, rate, samples));
        }
        let mss = MediaSourceStream::new(Box::new(std::io::Cursor::new(bytes.clone())), Default::default());
        let mut hint = Hint::new();
        hint.with_extension(&ext);
        // gapless: trim the encoder delay/padding that MP3 (LAME/Xing tag) files declare, so audio lands on the timeline where other editors put it.
        // MP3 only: the other formats' timing (AAC priming in MP4 edit lists, …) is handled elsewhere and checked against ffmpeg.
        let fmt_opts = FormatOptions { enable_gapless: ext == "mp3", ..FormatOptions::default() };
        let probed =
            symphonia::default::get_probe().format(&hint, mss, &fmt_opts, &MetadataOptions::default()).map_err(|e| CodecError::Unsupported(e.to_string()))?;
        let mut format = probed.format;
        let track = format.default_track().ok_or_else(|| CodecError::Unsupported("no audio track".into()))?.clone();
        let rate = track.codec_params.sample_rate.unwrap_or(48_000);
        let mut dec =
            symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default()).map_err(|e| CodecError::Unsupported(e.to_string()))?;
        let mut samples: Vec<Vec<f32>> = Vec::new();
        // FLAC: symphonia's demuxer drops a frame whose checksum fails and resyncs on the next one,
        // and a frame that does not decode is skipped below, so the file decoded short and all later
        // audio came out early. The jump in the timestamps (native FLAC counts frames from 0) is the
        // audio that was lost; it becomes silence.
        let params = &track.codec_params;
        let counts_frames = params.time_base.is_none_or(|tb| tb.numer == 1 && tb.denom == rate);
        let mut flac_next = (params.codec == CODEC_TYPE_FLAC && counts_frames).then_some(0u64);
        let declared = params.n_frames.filter(|&n| n > 0);
        while let Ok(pkt) = format.next_packet() {
            if pkt.track_id() != track.id {
                continue;
            }
            let Ok(buf) = dec.decode(&pkt) else { continue };
            let spec = *buf.spec();
            let ch = spec.channels.count().max(1);
            if samples.is_empty() {
                samples = vec![Vec::new(); ch];
            }
            if let Some(next) = flac_next {
                let lost = flac_gap(next, pkt.ts(), declared, samples.first().map_or(0, Vec::len), samples.len());
                if lost > 0 {
                    log::warn!("{name}: {lost} FLAC frames lost to damage at frame {next}; they play as silence");
                    for c in &mut samples {
                        c.resize(c.len() + lost, 0.0);
                    }
                }
                let dur = if pkt.dur() > 0 { pkt.dur() } else { buf.frames() as u64 };
                flac_next = Some(pkt.ts().saturating_add(dur));
            }
            let mut sb = SampleBuffer::<f32>::new(buf.capacity() as u64, spec);
            sb.copy_interleaved_ref(buf);
            for (i, v) in sb.samples().iter().enumerate() {
                if let Some(c) = samples.get_mut(i % ch) {
                    c.push(*v);
                }
            }
        }
        if samples.is_empty() {
            return Err(CodecError::Decode("no audio decoded".into()));
        }
        let frames = samples[0].len();
        let codec_name =
            symphonia::default::get_codecs().get_codec(track.codec_params.codec).map(|d| d.short_name.to_uppercase()).unwrap_or_else(|| ext.to_uppercase());
        let info = MediaInfo {
            name: name.to_string(),
            kind: MediaKind::AudioOnly,
            duration: Tick::from_units(frames as i64, rate as i64),
            video: None,
            audio_streams: vec![AudioStreamInfo {
                sample_rate: rate,
                channels: samples.len() as u32,
                codec: codec_name,
                bits_per_sample: track.codec_params.bits_per_sample,
                name: None,
            }],
            container: ext.to_uppercase(),
            start_timecode: None,
            file_size: Some(bytes.len() as u64),
        };
        Ok((info, rate, samples))
    }
}

/// Most frames of silence a jump in a FLAC file's timestamps stands for when the file declares no
/// length: more than any packet holds is not believed.
const MAX_FLAC_GAP_FRAMES: u64 = 1 << 20;

/// Most samples (all channels together) a FLAC file decodes to with its lost frames filled in;
/// past it a gap stays out, as it did before (4 GiB of f32, as [`MAX_ADTS_SAMPLES`]).
const MAX_FLAC_GAP_TOTAL: u64 = 1 << 30;

/// Frames of silence before a FLAC packet stamped at `ts` when the previous one ended at `next`:
/// the frames the demuxer dropped. Never past the `declared` length (the file says how long it
/// is), without one at most [`MAX_FLAC_GAP_FRAMES`], and never so many that `decoded` frames of
/// `channels` grow past [`MAX_FLAC_GAP_TOTAL`] samples. 0 for no gap.
fn flac_gap(next: u64, ts: u64, declared: Option<u64>, decoded: usize, channels: usize) -> usize {
    let lost = ts.saturating_sub(next);
    let room = declared.map_or(MAX_FLAC_GAP_FRAMES, |n| n.saturating_sub(next));
    let total = (decoded as u64).saturating_add(lost).saturating_mul(channels.max(1) as u64);
    if lost > room || total > MAX_FLAC_GAP_TOTAL {
        return 0;
    }
    usize::try_from(lost).unwrap_or(0)
}

/// The length of an ID3v2 tag at the start of `bytes` (0 without one): a 10-byte header, a
/// syncsafe size, and a 10-byte footer when flagged (ID3v2.4 §3).
fn id3v2_len(bytes: &[u8]) -> usize {
    match bytes {
        [b'I', b'D', b'3', _, _, flags, s0, s1, s2, s3, ..] => {
            let size = [*s0, *s1, *s2, *s3].iter().fold(0usize, |a, &b| (a << 7) | (b & 0x7F) as usize);
            size.saturating_add(if flags & 0x10 != 0 { 20 } else { 10 })
        }
        _ => 0,
    }
}

/// Decoded-packet caches (AVI, MP4, Matroska) keep at most this many packets and this many bytes:
/// one packet can decode to far more than it holds (a PCM chunk, or overlapping references that
/// each decode in full), so the count alone does not bound memory. 16 MiB per file is about 40 s of
/// 48 kHz stereo f32; the waveform scan reads every open file end to end, so a larger budget adds
/// up to gigabytes across a project with many proxies.
pub(crate) const MAX_PACKET_CACHE_ENTRIES: usize = 4096;
pub(crate) const MAX_PACKET_CACHE_BYTES: usize = 16 << 20;

/// A cached decoded packet: how many bytes it holds.
pub(crate) trait PacketBytes {
    fn packet_bytes(&self) -> usize;
}

impl PacketBytes for Vec<Vec<f32>> {
    fn packet_bytes(&self) -> usize {
        self.iter().map(|c| c.len().saturating_mul(4)).fold(0, usize::saturating_add)
    }
}

/// Add packet `i` to a cache (`packets`, oldest-first `order`, running `bytes`), then drop the
/// oldest packets, keeping the newest, until the cache is within both limits.
pub(crate) fn cache_packet<P: PacketBytes>(packets: &mut HashMap<usize, Arc<P>>, order: &mut Vec<usize>, bytes: &mut usize, i: usize, p: &Arc<P>) {
    packets.insert(i, p.clone());
    order.push(i);
    *bytes = bytes.saturating_add(p.packet_bytes());
    while order.len() > 1 && (order.len() > MAX_PACKET_CACHE_ENTRIES || *bytes > MAX_PACKET_CACHE_BYTES) {
        let old = order.remove(0);
        if let Some(q) = packets.remove(&old) {
            *bytes = bytes.saturating_sub(q.packet_bytes());
        }
    }
}

/// Marks the thread's request deferred again when dropped, if it was before.
struct RestorePending(bool);

impl Drop for RestorePending {
    fn drop(&mut self) {
        if self.0 {
            filmcraft_media::pending::mark();
        }
    }
}

/// Read a decoder pre-roll packet, telling a deferred web read from an ordinary I/O error: a
/// deferred read is an `Err`, which stops the request at once, and an I/O error is `Ok(None)`, so
/// the target packet can still be decoded without its history, for this request only.
pub(crate) fn read_preroll<T>(read: impl FnOnce() -> crate::Result<T>) -> crate::Result<Option<T>> {
    let _restore = RestorePending(filmcraft_media::pending::take());
    let result = read();
    let deferred = filmcraft_media::pending::is_set();
    match result {
        Ok(data) => Ok(Some(data)),
        Err(e) if deferred => Err(e),
        Err(_) => Ok(None),
    }
}

/// The indices of a `len`-sample read window starting at sample `window_start` that samples
/// `start..end` cover (empty when they miss it), for silencing a packet that failed to decode in
/// place. Any positions, however hostile, give a range inside `0..len`.
pub(crate) fn window_span(start: i64, end: i64, window_start: i64, len: usize) -> std::ops::Range<usize> {
    let at = |x: i64| usize::try_from((i128::from(x) - i128::from(window_start)).max(0)).unwrap_or(usize::MAX).min(len);
    let begin = at(start);
    begin..at(end).max(begin)
}

/// Most samples (all channels together) a standalone ADTS file decodes into memory: 4 GiB of f32,
/// about three hours of 48 kHz stereo. Longer files are refused rather than allocated.
const MAX_ADTS_SAMPLES: usize = 1 << 30;

/// The length of the ADTS frame starting `b` (ISO/IEC 13818-7 §6.2: 12-bit sync word, layer `00`,
/// 13-bit `frame_length` including the header), when it starts with a header and fits in `b`.
fn adts_frame_len(b: &[u8]) -> Option<usize> {
    let [0xFF, b1, _, b3, b4, b5, ..] = *b else { return None };
    if b1 & 0xF6 != 0xF0 {
        return None;
    }
    let len = ((b3 as usize & 3) << 11) | (b4 as usize) << 3 | (b5 as usize) >> 5;
    let hdr = if b1 & 1 != 0 { 7 } else { 9 };
    (len > hdr && len <= b.len()).then_some(len)
}

/// A raw ADTS stream (`.aac`) decoded with our AAC decoder: (output sample rate, planar samples).
/// Frames follow each other from the first header (after an ID3v2 tag); damaged data is skipped
/// up to the next header, frames with another configuration than the first are skipped, and a
/// frame that does not decode keeps its duration as silence. HE-AAC is upsampled to its output
/// rate. `Ok(None)` when no frame decodes.
fn decode_adts(bytes: &[u8]) -> Result<Option<(u32, Vec<Vec<f32>>)>> {
    let mut frames: Vec<(Vec<u8>, &[u8])> = Vec::new();
    let mut p = id3v2_len(bytes);
    while let Some(rest) = bytes.get(p..).filter(|r| r.len() >= 7) {
        match adts_frame_len(rest).and_then(|len| Some((len, adts_split(rest.get(..len)?)?))) {
            Some((len, f)) => {
                frames.push(f);
                p += len;
            }
            None => p += 1,
        }
    }
    let Some(asc) = frames.first().map(|f| f.0.clone()) else { return Ok(None) };
    let Some(rate) = aac_output_rate(&asc, frames.iter().take(8).map(|f| f.1)) else { return Ok(None) };
    let mut dec = PacketDecoder::aac(&asc, rate)?;
    let mut out: Vec<Vec<f32>> = Vec::new();
    let mut total = 0usize;
    let mut last = 0usize;
    for (cfg, payload) in frames {
        if cfg != asc {
            continue;
        }
        let decoded = dec.decode(payload, 0).ok().filter(|c| out.is_empty() || c.len() == out.len());
        match decoded {
            Some(c) if out.is_empty() => {
                last = c.first().map_or(0, Vec::len);
                out = c;
            }
            Some(c) => {
                last = c.first().map_or(0, Vec::len);
                for (o, s) in out.iter_mut().zip(c) {
                    o.extend(s);
                }
            }
            None => {
                for o in out.iter_mut() {
                    o.resize(o.len() + last, 0.0);
                }
            }
        }
        total = total.saturating_add(last.saturating_mul(out.len()));
        if total > MAX_ADTS_SAMPLES {
            return Err(CodecError::Unsupported("AAC file too long to import as raw ADTS (over 4 GiB decoded): remux it to .m4a".into()));
        }
    }
    Ok(out.first().is_some_and(|c| !c.is_empty()).then_some((rate, out)))
}

/// A raw MPEG audio Layer I / II stream (`.mp2`) decoded with our decoder: (layer, sample rate,
/// planar samples). Frames follow each other from the first frame header (after an ID3v2 tag);
/// damaged data is skipped up to the next frame header of the same layer and rate, and a frame
/// with another channel count keeps its duration as silence. `None` when the stream does not start
/// with a Layer I / II frame followed by another frame (or the end), e.g. MP3. `Err` when the
/// stream would decode past the in-memory budget ([`MAX_ADTS_SAMPLES`]): a frame decodes to far
/// more than it holds (a 96-byte frame to 1152 samples per channel).
fn decode_mpeg_layer12(bytes: &[u8]) -> Result<Option<(u8, u32, Vec<Vec<f32>>)>> {
    decode_mpeg_layer12_with(bytes, MAX_ADTS_SAMPLES)
}

/// [`decode_mpeg_layer12`] with a budget of `budget` samples (all channels together).
fn decode_mpeg_layer12_with(bytes: &[u8], budget: usize) -> Result<Option<(u8, u32, Vec<Vec<f32>>)>> {
    let mut p = id3v2_len(bytes);
    let frame_at = |p: usize| bytes.get(p..).and_then(|b| filmcraft_mpa::parse_header(b).ok()).filter(|h| h.frame_bytes > 0);
    let Some(first) = frame_at(p) else { return Ok(None) };
    let next = p.saturating_add(first.frame_bytes);
    if first.layer == 3 || (next < bytes.len() && frame_at(next).is_none_or(|h| h.layer != first.layer || h.sample_rate != first.sample_rate)) {
        return Ok(None);
    }
    let mut dec = filmcraft_mpa::Decoder::new();
    let mut out: Vec<Vec<f32>> = vec![Vec::new(); first.channels()];
    let mut total = 0usize;
    while let Some(rest) = bytes.get(p..).filter(|r| r.len() >= 4) {
        match dec.decode(rest) {
            Ok(f) if f.header.layer == first.layer && f.header.sample_rate == first.sample_rate => {
                let n = f.header.samples();
                let add = if f.channels.len() == out.len() {
                    f.channels.iter().map(Vec::len).fold(0usize, usize::saturating_add)
                } else {
                    n.saturating_mul(out.len())
                };
                total = total.saturating_add(add);
                if total > budget {
                    return Err(CodecError::Unsupported("MPEG audio file too long to decode into memory (over 4 GiB decoded): shorten or transcode it".into()));
                }
                if f.channels.len() == out.len() {
                    for (o, c) in out.iter_mut().zip(f.channels) {
                        o.extend(c);
                    }
                } else {
                    for o in out.iter_mut() {
                        o.resize(o.len() + n, 0.0);
                    }
                }
                p += f.header.frame_bytes;
            }
            _ => p += 1,
        }
    }
    Ok(out.first().is_some_and(|c| !c.is_empty()).then_some((first.layer, first.sample_rate, out)))
}

impl MediaSource for AudioFileSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn video_frame(&self, _req: FrameRequest) -> std::result::Result<Arc<VideoFrame>, MediaError> {
        Err(MediaError::NoStream("video"))
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> std::result::Result<AudioBuffer, MediaError> {
        let samples = audio_cache()
            .get_or_insert_with(self.key, || Self::decode_file(&self.info.name, &self.bytes).map(|(_, _, s)| Arc::new(s)))
            .map_err(MediaError::from)?;
        read_resampled(&samples, self.rate, start, frames, sample_rate)
    }
}

impl Drop for AudioFileSource {
    /// A closed source gives its PCM back at once instead of holding budget until it is evicted.
    fn drop(&mut self) {
        audio_cache().remove(&self.key);
    }
}

pub fn opener(name: &str, bytes: Arc<[u8]>) -> Option<std::result::Result<SharedSource, MediaError>> {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if !matches!(ext.as_str(), "mp3" | "mp2" | "aac" | "flac" | "ogg" | "oga" | "aif" | "aiff" | "aifc") {
        return None;
    }
    Some(AudioFileSource::decode(name, bytes).map(|s| Arc::new(s) as SharedSource).map_err(Into::into))
}

#[cfg(test)]
mod resample_bounds_tests {
    use super::*;

    #[test]
    fn read_resampled_rejects_an_oversized_window() {
        let src = vec![vec![0.0f32; 48]; 2];
        assert!(read_resampled(&src, 48_000, 0, usize::MAX / 8, 48_000).is_err());
        assert!(read_resampled(&src, 48_000, 0, filmcraft_media::MAX_AUDIO_BUFFER_BYTES, 48_000).is_err());
        assert_eq!(read_resampled(&src, 48_000, 0, 24, 48_000).unwrap().channels[0].len(), 24);
        assert!(read_resampled(&src, 48_000, 0, 24, 0).is_err(), "a zero output rate must not divide");
    }

    /// The span a failed packet silences stays inside the window, whatever the positions.
    #[test]
    fn window_span_stays_inside_the_window() {
        assert_eq!(window_span(10, 20, 0, 100), 10..20);
        assert_eq!(window_span(10, 20, 15, 100), 0..5, "a packet that started before the window");
        assert_eq!(window_span(10, 20, 30, 100), 0..0, "a packet that ended before the window");
        assert_eq!(window_span(90, 200, 0, 100), 90..100);
        assert_eq!(window_span(20, 10, 0, 100), 20..20, "an end before the start covers nothing");
        for (start, end, at) in [(i64::MIN, i64::MAX, 0), (i64::MAX, i64::MIN, i64::MIN), (0, i64::MAX, i64::MIN), (i64::MIN, i64::MIN, i64::MAX)] {
            let span = window_span(start, end, at, 64);
            assert!(span.start <= span.end && span.end <= 64, "{start} {end} {at}: {span:?}");
        }
    }
}

#[cfg(test)]
mod mpeg_layer12_tests {
    use super::*;

    /// A silent 48 kHz MPEG-1 Layer II frame (all-zero allocations) of `bitrate_index` and `mode`.
    fn silent_frame(bitrate_index: u8, mode: u8) -> Vec<u8> {
        let h = [0xFF, 0xFD, bitrate_index << 4 | 0x04, mode << 6];
        let mut f = h.to_vec();
        f.resize(filmcraft_mpa::parse_header(&h).unwrap().frame_bytes, 0);
        f
    }

    /// #809: mono MP2 at 384 kbit/s (ffmpeg's default for mono) is outside ISO/IEC 11172-3's
    /// allowed combinations, and symphonia rejected every frame, so the track played as silence.
    #[test]
    fn mono_mp2_at_384k_decodes() {
        let mut d = PacketDecoder::mpeg_audio(2, 48_000).unwrap();
        let out = d.decode(&silent_frame(14, 3), 0).unwrap();
        assert_eq!((out.len(), out[0].len(), d.channels), (1, 1152, 1));
        // a packet of two stereo frames decodes to both
        let two = [silent_frame(10, 0), silent_frame(10, 0)].concat();
        let out = d.decode(&two, 1152).unwrap();
        assert_eq!((out.len(), out[0].len()), (2, 2304));
        // damage: an error for the first frame, the good frames before it otherwise
        assert!(d.decode(&[0u8; 8], 0).is_err());
        assert!(d.decode(&silent_frame(10, 0)[..100], 0).is_err());
        let partial = [silent_frame(10, 0), vec![0xFF, 0xFD, 0xA4]].concat();
        assert_eq!(d.decode(&partial, 0).unwrap()[0].len(), 1152);
        d.reset();
    }

    /// Raw `.mp2` files: after an ID3v2 tag, frame after frame, skipping damage.
    #[test]
    fn raw_streams_resync_after_damage() {
        let mono = silent_frame(14, 3);
        let file = [&b"ID3\x04\0\0\0\0\0\x05abcde"[..], &mono, &mono, &[0xFF, 0xFD, 0x13, 0x37, 0x42], &mono].concat();
        let (layer, rate, samples) = decode_mpeg_layer12(&file).unwrap().unwrap();
        assert_eq!((layer, rate, samples.len(), samples[0].len()), (2, 48_000, 1, 3 * 1152));
        let src = AudioFileSource::decode("x.mp2", file.clone().into()).unwrap();
        assert_eq!(src.info().audio().map(|a| (a.channels, a.codec.as_str())), Some((1, "MP2")));
        // MP3, junk and truncated data are not ours (symphonia gets them)
        assert!(decode_mpeg_layer12(&[0xFF, 0xFB, 0x90, 0x44, 0, 0]).unwrap().is_none());
        for n in 0..40 {
            assert!(decode_mpeg_layer12(&file[..n]).unwrap().is_none(), "{n}");
        }
        assert!(decode_mpeg_layer12(&[&mono[..], &[0x12; 50]].concat()).unwrap().is_none());
        // an ID3v2 tag claiming the largest size (with a footer) points past the end
        assert!(decode_mpeg_layer12(&[&b"ID3\x04\0\x10\x7F\x7F\x7F\x7F"[..], &mono].concat()).unwrap().is_none());
    }

    /// Every frame decodes to far more samples than it holds bytes, so a long raw stream stops with
    /// an error at the decode budget instead of exhausting memory.
    #[test]
    fn raw_streams_keep_within_the_decode_budget() {
        let frame = silent_frame(14, 3);
        let file = [&frame[..], &frame, &frame].concat();
        let ok = decode_mpeg_layer12_with(&file, 3 * 1152).unwrap().unwrap();
        assert_eq!(ok.2[0].len(), 3 * 1152);
        let err = match decode_mpeg_layer12_with(&file, 2 * 1152) {
            Ok(_) => panic!("the budget must stop the stream"),
            Err(e) => e,
        };
        assert!(matches!(err, CodecError::Unsupported(_)), "{err:?}");
        // the full budget still opens the stream as before
        assert!(decode_mpeg_layer12(&file).unwrap().is_some());
    }

    /// #2473: an evicted source decodes its file again on the next read instead of holding every sample.
    #[test]
    fn evicted_source_redecodes_on_read() {
        let mono = silent_frame(14, 3);
        let file = [&mono[..], &mono, &mono].concat();
        let src = AudioFileSource::decode("x.mp2", file.into()).unwrap();
        let rate = src.info().audio().map_or(0, |a| a.sample_rate);
        let first = src.audio(0, 1152, rate).unwrap();
        assert_eq!(first.frames(), 1152);
        // Drop this source's PCM (what the budget does to the least recently read source).
        crate::audio::audio_cache().remove(&src.key);
        let again = src.audio(0, 1152, rate).unwrap();
        assert_eq!(again, first);
    }

    /// A closed source gives its PCM back at once, as it did when it held the samples itself: the
    /// budget is for the sources still open.
    #[test]
    fn dropped_source_frees_its_pcm() {
        let mono = silent_frame(14, 3);
        let src = AudioFileSource::decode("x.mp2", [&mono[..], &mono].concat().into()).unwrap();
        let key = src.key;
        assert!(crate::audio::audio_cache().get(&key).is_some());
        drop(src);
        assert!(crate::audio::audio_cache().get(&key).is_none());
    }
}

#[cfg(test)]
mod he_aac_tests {
    use super::*;

    /// AAC-LC config, 22.05 kHz stereo.
    const LC_22K: [u8; 2] = [0x13, 0x90];
    /// An access unit holding only a fill element with SBR data (ID_FIL, EXT_SBR_DATA, ID_END).
    const SBR_FILL: [u8; 3] = [0b1100_0011, 0b1010_0001, 0b1100_0000];

    #[test]
    fn output_rate_doubles_for_he_aac() {
        // explicit: the extension rate from the config
        assert_eq!(aac_output_rate(&[0x2B, 0x92, 0x08, 0x00], []), Some(44_100));
        // implicit: SBR data in the first access units of a ≤ 24 kHz AAC-LC stream
        assert_eq!(aac_output_rate(&LC_22K, [&SBR_FILL[..]]), Some(44_100));
        assert_eq!(aac_output_rate(&LC_22K, []), Some(22_050));
        // AAC-LC at 44.1 kHz stays as it is, even with SBR-looking fill data
        assert_eq!(aac_output_rate(&[0x12, 0x10], [&SBR_FILL[..]]), Some(44_100));
    }

    #[test]
    fn upsampler_interpolates_continuously_across_packets() {
        let f = 1000.0 / 22_050.0;
        let x: Vec<f32> = (0..4096).map(|i| (2.0 * std::f32::consts::PI * f * i as f32).sin()).collect();
        let mut up = Upsample2x::new(1);
        let mut y = Vec::new();
        for chunk in x.chunks(1024) {
            y.extend(up.process(vec![chunk.to_vec()]).remove(0));
        }
        assert_eq!(y.len(), 8192);
        // output 2k + 1 is input k − UPSAMPLE_DELAY + ½ (the SBR filterbanks' delay), within 0.1 %
        let d = UPSAMPLE_DELAY as f32;
        for k in 600..4000 {
            let want = (2.0 * std::f32::consts::PI * f * (k as f32 - d + 0.5)).sin();
            assert!((y[2 * k + 1] - want).abs() < 1e-3, "{k}: {} vs {want}", y[2 * k + 1]);
            assert_eq!(y[2 * k], x[k - UPSAMPLE_DELAY]);
        }
    }

    /// The output lags the input by the SBR filterbanks' delay, whatever the block size: HE-AAC
    /// played about 20 ms early against other decoders.
    #[test]
    fn the_upsampler_delays_by_the_sbr_filterbanks() {
        let mut impulse = vec![0.0; 2000];
        impulse[100] = 1.0;
        let mut up = Upsample2x::new(1);
        let mut out = Vec::new();
        for block in impulse.chunks(300) {
            out.extend(up.process(vec![block.to_vec()]).remove(0));
        }
        assert_eq!(out.len(), 4000);
        assert_eq!(UPSAMPLE_DELAY, 481);
        assert_eq!(out[(100 + 481) * 2], 1.0);
        assert!(out[..(100 + 481 - UPSAMPLE_HALF) * 2].iter().all(|&s| s == 0.0));
        // a change of channel count starts each channel's history afresh
        let mut fresh = Upsample2x::new(2);
        let block = vec![vec![0.5; 1024], vec![0.25; 1024]];
        let mut up = Upsample2x::new(2);
        up.process(block.clone());
        up.process(vec![vec![0.5; 1024]]);
        assert_eq!(up.process(block.clone()), fresh.process(block));
        // a reset forgets the history
        up.reset();
        assert!(up.process(vec![vec![0.0; 600]]).remove(0).iter().all(|&s| s == 0.0));
    }

    /// A signalled output rate that is not twice the core's is not upsampled to, so the core plays
    /// at its own rate (it was reported at the signalled rate with the core's samples).
    #[test]
    fn an_sbr_rate_other_than_twice_the_core_plays_the_core() {
        // AOT 5, 24 kHz, mono, extension 44.1 kHz, core AOT 2
        let mut bw = filmcraft_bitstream::BitWriter::new();
        for (value, bits) in [(5, 5), (6, 4), (1, 4), (4, 4), (2, 5), (0, 3)] {
            bw.write_bits(value, bits);
        }
        let asc = bw.finish();
        assert_eq!(aac_output_rate(&asc, []), Some(24_000));
        // twice the core is upsampled to, as before
        assert_eq!(aac_output_rate(&[0x2B, 0x92, 0x08, 0x00], []), Some(44_100));
    }
}

#[cfg(test)]
mod eac3_7_1_tests {
    use super::*;

    /// A syncframe header of `bytes` bytes: E-AC-3 (bsid 16) of stream type `strmtyp`, or AC-3.
    fn frame(eac3: bool, strmtyp: u8, bytes: usize) -> Vec<u8> {
        let mut f = vec![0u8; bytes];
        f[..2].copy_from_slice(&[0x0B, 0x77]);
        if eac3 {
            let words = bytes / 2 - 1;
            f[2] = strmtyp << 6 | (words >> 8) as u8;
            f[3] = words as u8;
            f[4] = 3 << 4 | 7 << 1 | 1;
            f[5] = 16 << 3;
        } else {
            // 48 kHz, frmsizecod 0 (64 words), bsid 8, acmod 2
            f[4] = 0;
            f[5] = 8 << 3;
            f[6] = 2 << 5;
        }
        f
    }

    #[test]
    fn packets_split_into_access_units_at_each_primary_syncframe() {
        let (core, dep) = (frame(true, 0, 64), frame(true, 1, 32));
        let packet = [core.clone(), dep.clone(), core.clone(), core.clone(), dep.clone()].concat();
        let units = ac3_access_units(&packet);
        assert_eq!(units.iter().map(|u| u.len()).collect::<Vec<_>>(), [96, 64, 96]);
        assert!(ac3_has_dependent(units[0]) && !ac3_has_dependent(units[1]));
        // a leading dependent syncframe opens the first unit; garbage after a syncframe stays in its
        // unit; a packet that does not parse is one unit; nothing is one unit of nothing
        assert_eq!(ac3_access_units(&[dep.clone(), core.clone()].concat()).len(), 2);
        assert_eq!(ac3_access_units(&[core.clone(), vec![1, 2, 3]].concat()).len(), 1);
        assert_eq!(ac3_access_units(&[9, 9, 9]), vec![&[9u8, 9, 9][..]]);
        assert!(ac3_access_units(&[]).is_empty());
        // AC-3 syncframes are each a unit
        let ac3 = frame(false, 0, 128);
        assert_eq!(ac3_access_units(&[ac3.clone(), ac3].concat()).len(), 2);
    }

    #[test]
    fn a_core_is_placed_in_7_1_with_its_surrounds_on_the_sides() {
        let ch = |n: usize| (0..n).map(|c| vec![c as f32 + 1.0; 4]).collect::<Vec<_>>();
        let first = |out: Vec<Vec<f32>>| out.iter().map(|c| c[0]).collect::<Vec<_>>();
        // 3/2 + LFE (WAV order L R C LFE Ls Rs)
        assert_eq!(first(core_into_7_1(ch(6), 7, true)), [1., 2., 3., 4., 0., 0., 5., 6.]);
        // 2/2: L R Ls Rs
        assert_eq!(first(core_into_7_1(ch(4), 6, false)), [1., 2., 0., 0., 0., 0., 3., 4.]);
        // 3/1: one surround on both sides at -3 dB
        let k = std::f32::consts::FRAC_1_SQRT_2;
        assert_eq!(first(core_into_7_1(ch(4), 5, false)), [1., 2., 3., 0., 0., 0., 4. * k, 4. * k]);
        // mono to the centre; 1+1 to the fronts; too few channels leave silence, not a panic
        assert_eq!(first(core_into_7_1(ch(1), 1, false)), [0., 0., 1., 0., 0., 0., 0., 0.]);
        assert_eq!(first(core_into_7_1(ch(2), 0, false)), [1., 2., 0., 0., 0., 0., 0., 0.]);
        assert_eq!(core_into_7_1(ch(2), 7, true).len(), 8);
        assert!(core_into_7_1(Vec::new(), 7, true).iter().all(Vec::is_empty));
    }

    /// Garbage, truncated syncframes and lone dependent substreams give errors or silence-filled
    /// eight-channel output, never a panic, and the decoder keeps going.
    #[test]
    fn garbage_packets_never_panic() {
        let mut d = PacketDecoder::eac3_7_1();
        let mut x = 0x005E_ED71_u32;
        for len in [0usize, 1, 7, 40, 300, 3000, 9000] {
            for _ in 0..200 {
                let mut p: Vec<u8> = (0..len)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 17;
                        x ^= x << 5;
                        x as u8
                    })
                    .collect();
                if len >= 6 {
                    p[..2].copy_from_slice(&[0x0B, 0x77]);
                    p[5] = (p[5] & 7) | 16 << 3;
                }
                if let Ok(out) = d.decode(&p, 0) {
                    assert!(out.is_empty() || out.len() == 8);
                }
            }
        }
        let lone = frame(true, 1, 64);
        assert!(d.decode(&lone, 0).is_ok_and(|o| o.is_empty()));
        assert!(!eac3_programme_7_1(&lone) && !eac3_programme_7_1(&[]));
    }
}

#[cfg(test)]
mod surround_order_tests {
    use super::*;

    /// Power of `x` at `hz` (Goertzel), normalised by length.
    fn power(x: &[f32], hz: f32, rate: f32) -> f32 {
        let k = 2.0 * (std::f32::consts::TAU * hz / rate).cos();
        let (mut s1, mut s2) = (0.0f32, 0.0f32);
        for &v in x {
            let s0 = v + k * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        (s1 * s1 + s2 * s2 - k * s1 * s2) / x.len() as f32
    }

    /// #721: 5.1 AAC (configuration 6, coded C L R Ls Rs LFE) decodes to WAV/SMPTE order
    /// L R C LFE Ls Rs, as the rest of FilmCraft and the AAC export path expect.
    #[test]
    fn aac_51_decodes_in_wav_order() {
        let rate = 48_000u32;
        // tones per speaker, in WAV order: L, R, C, LFE, Ls, Rs
        let hz = [300.0f32, 400.0, 500.0, 60.0, 700.0, 800.0];
        let tone = |f: f32| (0..rate as usize).map(|i| 0.25 * (std::f32::consts::TAU * f * i as f32 / rate as f32).sin()).collect::<Vec<f32>>();
        let wav: Vec<Vec<f32>> = hz.iter().map(|&f| tone(f)).collect();
        // the encoder takes AAC element order (as the exporter feeds it): C L R Ls Rs LFE
        let coded: Vec<&[f32]> = [2usize, 0, 1, 4, 5, 3].iter().map(|&c| wav[c].as_slice()).collect();
        let mut enc = filmcraft_aac::Encoder::new(filmcraft_aac::EncoderConfig::cbr(rate, 6, 384_000)).unwrap();
        let mut units = enc.encode(&coded);
        units.extend(enc.flush());

        let mut dec = PacketDecoder::aac(&enc.audio_specific_config(), rate).unwrap();
        let mut out = vec![Vec::new(); 6];
        for u in &units {
            for (o, c) in out.iter_mut().zip(dec.decode(u, 0).unwrap()) {
                o.extend(c);
            }
        }
        assert_eq!(dec.channels, 6);
        for (ch, samples) in out.iter().enumerate() {
            let window = &samples[4800..38_400];
            let own = power(window, hz[ch], rate as f32);
            for (other, &f) in hz.iter().enumerate().filter(|&(o, _)| o != ch) {
                let p = power(window, f, rate as f32);
                assert!(own > 100.0 * p, "channel {ch}: {} Hz {own} vs {f} Hz (channel {other}) {p}", hz[ch]);
            }
        }
    }

    /// A program config element that lists a centre and a front pair (configuration 3's elements, as
    /// ffmpeg's `-aac_pce` and AudioToolbox write) has configuration 3's speakers: it decodes to L R
    /// C. Its decoded order C L R was kept, so the centre played on the left.
    #[test]
    fn a_program_config_shaped_like_a_configuration_decodes_in_wav_order() {
        let rate = 48_000u32;
        // tones per speaker, in WAV order: L, R, C
        let hz = [300.0f32, 400.0, 500.0];
        let tone = |f: f32| (0..rate as usize).map(|i| 0.25 * (std::f32::consts::TAU * f * i as f32 / rate as f32).sin()).collect::<Vec<f32>>();
        let wav: Vec<Vec<f32>> = hz.iter().map(|&f| tone(f)).collect();
        // configuration 3 in AAC element order: C, L R
        let coded: Vec<&[f32]> = [2usize, 0, 1].iter().map(|&c| wav[c].as_slice()).collect();
        let mut enc = filmcraft_aac::Encoder::new(filmcraft_aac::EncoderConfig::cbr(rate, 3, 192_000)).unwrap();
        let mut units = enc.encode(&coded);
        units.extend(enc.flush());
        // the same elements, described by a program config element instead of configuration 3
        let pce = filmcraft_aac::ProgramConfig { object_type: 1, sf_index: 3, front: vec![(false, 0), (true, 0)], ..Default::default() };
        let asc = filmcraft_aac::AudioSpecificConfig { pce: Some(pce), ..filmcraft_aac::AudioSpecificConfig::lc(3, 0) };
        let mut dec = PacketDecoder::aac(&asc.to_bytes().unwrap(), rate).unwrap();
        let mut out = vec![Vec::new(); 3];
        for u in &units {
            for (o, c) in out.iter_mut().zip(dec.decode(u, 0).unwrap()) {
                o.extend(c);
            }
        }
        assert_eq!(dec.channels, 3);
        for (ch, samples) in out.iter().enumerate() {
            let window = &samples[4800..38_400];
            let own = power(window, hz[ch], rate as f32);
            for (other, &f) in hz.iter().enumerate().filter(|&(o, _)| o != ch) {
                let p = power(window, f, rate as f32);
                assert!(own > 100.0 * p, "channel {ch}: {} Hz {own} vs {f} Hz (channel {other}) {p}", hz[ch]);
            }
        }
    }

    #[test]
    fn reorder_leaves_mismatched_channel_counts_alone() {
        let chans = vec![vec![1.0], vec![2.0]];
        assert_eq!(reorder(chans.clone(), aac_to_wav_order(6)), chans);
        assert_eq!(reorder(vec![vec![0.0], vec![1.0], vec![2.0]], aac_to_wav_order(3)), vec![vec![1.0], vec![2.0], vec![0.0]]);
    }
}

#[cfg(test)]
mod packet_time_tests {
    use super::*;

    /// 1024-sample frames at 48 kHz stamped to the nearest millisecond, then back in samples.
    fn ms_stamps(count: i64) -> Vec<i64> {
        (0..count).map(|k| (k * 1024 * 1000 + 24_000) / 48_000 * 48).collect()
    }

    fn timed(stamps: &[i64], samples: Option<i64>) -> Vec<PacketTime> {
        stamps.iter().map(|&stamp| PacketTime { stamp, stamped: true, samples }).collect()
    }

    #[test]
    fn rounded_stamps_give_back_to_back_packets() {
        let stamps = ms_stamps(200);
        assert_eq!(&stamps[..4], [0, 1008, 2064, 3072]);
        let starts = contiguous_starts(timed(&stamps, Some(1024)), 512);
        assert_eq!(starts, (0..200).map(|k| k * 1024).collect::<Vec<_>>());
    }

    #[test]
    fn real_gaps_and_overlaps_resynchronise() {
        // a 100 ms gap after packet 3, then a packet stamped 600 samples early
        let mut stamps: Vec<i64> = (0..8).map(|k| k * 1024).collect();
        for s in &mut stamps[4..] {
            *s += 4800;
        }
        stamps[7] -= 600;
        let starts = contiguous_starts(timed(&stamps, Some(1024)), 512);
        assert_eq!(starts, [0, 1024, 2048, 3072, 8896, 9920, 10944, 11368]);
        // within the tolerance: runs on
        stamps[7] += 200;
        assert_eq!(contiguous_starts(timed(&stamps, Some(1024)), 512)[7], 11968);
    }

    #[test]
    fn unstamped_packets_follow_on_and_unknown_lengths_resynchronise() {
        // a laced block of three frames that repeat its timestamp
        let packets = [0, 1024, 1024, 1024, 4096].map(|stamp| PacketTime { stamp, stamped: true, samples: Some(1024) });
        let mut laced = packets;
        laced[2].stamped = false;
        laced[3].stamped = false;
        assert_eq!(contiguous_starts(laced, 512), [0, 1024, 2048, 3072, 4096]);
        // a packet whose length is unknown: the next one starts at its own stamp
        let mut unknown = timed(&[0, 1024, 2100, 3124], Some(1024));
        unknown[1].samples = None;
        assert_eq!(contiguous_starts(unknown, 512), [0, 1024, 2100, 3124]);
    }

    #[test]
    fn hostile_values_stay_finite() {
        let packets = [
            PacketTime { stamp: i64::MAX, stamped: true, samples: Some(i64::MAX) },
            PacketTime { stamp: i64::MIN, stamped: false, samples: Some(-5) },
            PacketTime { stamp: 0, stamped: true, samples: Some(i64::MIN) },
            PacketTime { stamp: 7, stamped: true, samples: None },
        ];
        assert_eq!(contiguous_starts(packets, i64::MIN).len(), 4);
        assert_eq!(contiguous_starts(packets, i64::MAX).len(), 4);
        assert!(contiguous_starts([], 512).is_empty());
    }

    #[test]
    fn fixed_frame_lengths() {
        // AAC-LC 48 kHz stereo; HE-AAC (24 kHz core) played at 48 kHz is upsampled
        assert_eq!(fixed_packet_samples(FixedFrames::Aac(&[0x11, 0x90]), &[], 48_000), Some(1024));
        assert_eq!(fixed_packet_samples(FixedFrames::Aac(&[0x13, 0x10]), &[], 48_000), Some(2048));
        assert_eq!(fixed_packet_samples(FixedFrames::Aac(&[]), &[], 48_000), None);
        // MPEG-1 layer III 44.1 kHz, 128 kbps; MPEG-2 layer III 22.05 kHz
        assert_eq!(fixed_packet_samples(FixedFrames::MpegAudio, &[0xFF, 0xFB, 0x90, 0x44], 44_100), Some(1152));
        assert_eq!(fixed_packet_samples(FixedFrames::MpegAudio, &[0xFF, 0xF3, 0x90, 0x44], 22_050), Some(576));
        // the header's rate must be the stream's
        assert_eq!(fixed_packet_samples(FixedFrames::MpegAudio, &[0xFF, 0xFB, 0x90, 0x44], 48_000), None);
        assert_eq!(fixed_packet_samples(FixedFrames::MpegAudio, &[0xFF], 44_100), None);
        assert_eq!(fixed_packet_samples(FixedFrames::Ac3, &[0x0B, 0x77], 48_000), None);
        // E-AC-3 access units: 8-byte syncframes (frmsiz 3) at 48 kHz, stereo. A six-block
        // independent frame with a dependent substream (7.1) is 1536 samples; two one-block
        // frames are 512
        let frame = |strmtyp: u8, numblkscod: u8| [0x0B, 0x77, strmtyp << 6, 3, (numblkscod << 4) | (2 << 1), 16 << 3, 0, 0];
        let au = |frames: &[[u8; 8]]| frames.concat();
        assert_eq!(fixed_packet_samples(FixedFrames::Eac3, &au(&[frame(0, 3), frame(1, 3)]), 48_000), Some(1536));
        assert_eq!(fixed_packet_samples(FixedFrames::Eac3, &au(&[frame(0, 0), frame(0, 0)]), 48_000), Some(512));
        assert_eq!(fixed_packet_samples(FixedFrames::Eac3, &au(&[frame(0, 3)]), 44_100), None);
        assert_eq!(fixed_packet_samples(FixedFrames::Eac3, &[0x0B, 0x77], 48_000), None);
    }
}

#[cfg(test)]
mod mpeg_audio_tests {
    use super::*;

    /// A silent mono 48 kHz MPEG-1 frame of `layer` (2: 64 kbps, 192 bytes; 3: 56 kbps, 168
    /// bytes): header, then all-zero bit allocation / side information.
    fn silent_frame(layer: u8) -> Vec<u8> {
        let (b1, len) = if layer == 2 { (0xFD, 192) } else { (0xFB, 168) };
        let mut f = vec![0xFF, b1, 0x44, 0xC0];
        f.resize(len, 0);
        f
    }

    #[test]
    fn layer_comes_from_the_frame_header() {
        assert_eq!(mpeg_audio_layer(&[0xFF, 0xFF, 0x10, 0xC0]), Some(1));
        assert_eq!(mpeg_audio_layer(&silent_frame(2)), Some(2));
        assert_eq!(mpeg_audio_layer(&silent_frame(3)), Some(3));
        // MPEG-2 layer III, MPEG-2.5 layer II
        assert_eq!(mpeg_audio_layer(&[0xFF, 0xF3, 0x90, 0x44]), Some(3));
        assert_eq!(mpeg_audio_layer(&[0xFF, 0xE5, 0x90, 0x44]), Some(2));
        // reserved layer, no sync word, too short
        for bad in [&[0xFF, 0xF9, 0x44, 0xC0][..], &[0xFF, 0x1D], &[0x00, 0xFD], &[0xFF], &[]] {
            assert_eq!(mpeg_audio_layer(bad), None, "{bad:?}");
        }
    }

    /// #800: ffmpeg stores MP2 in MP4 as `mp4a` + object type 0x6B, which names no layer. Handing
    /// it to the layer III decoder rejected every frame and the track played as silence.
    #[test]
    fn mp4_mpeg_audio_decodes_the_layer_its_frames_name() {
        for layer in [2u8, 3] {
            let mut d = PacketDecoder::for_isobmff(&filmcraft_isobmff::CodecConfig::Mp3, 48_000).unwrap();
            // a packet without a frame header is an error, not a crash, and configures nothing
            assert!(d.decode(&[0u8; 16], 0).is_err());
            d.reset();
            for k in 0..3u64 {
                let out = d.decode(&silent_frame(layer), k * 1152).unwrap_or_else(|e| panic!("layer {layer}: {e}"));
                assert_eq!(out.len(), 1, "layer {layer}");
                assert_eq!(out[0].len(), 1152, "layer {layer}");
                assert!(out[0].iter().all(|&s| s == 0.0), "layer {layer}");
            }
        }
    }
}

#[cfg(test)]
mod gapless_tests {
    use super::*;

    const FRAME_LEN: usize = 417;
    const AUDIO_FRAMES: usize = 10;

    /// CRC-16 as used by the LAME tag (polynomial 0x8005, reflected, start 0).
    fn crc16(data: &[u8]) -> u16 {
        let mut crc = 0u16;
        for &b in data {
            crc ^= b as u16;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xA001 } else { crc >> 1 };
            }
        }
        crc
    }

    /// Silent mono 44.1 kHz 128 kbps MPEG-1 layer III file: an Info frame carrying a LAME tag with
    /// an encoder delay of 576 samples and no padding, then ten frames of silence.
    fn tagged_mp3() -> Vec<u8> {
        let header = [0xFF, 0xFB, 0x90, 0xC0];
        let mut info = vec![0u8; FRAME_LEN];
        info[..4].copy_from_slice(&header);
        info[21..25].copy_from_slice(b"Info");
        info[25..29].copy_from_slice(&0x0Fu32.to_be_bytes());
        info[29..33].copy_from_slice(&(AUDIO_FRAMES as u32).to_be_bytes());
        info[33..37].copy_from_slice(&((FRAME_LEN * (AUDIO_FRAMES + 1)) as u32).to_be_bytes());
        info[141..150].copy_from_slice(b"LAME3.100");
        // encoder delay 576 (12 bits), padding 0 (12 bits)
        info[162..165].copy_from_slice(&[0x24, 0x00, 0x00]);
        let crc = crc16(&info[..175]);
        info[175..177].copy_from_slice(&crc.to_be_bytes());
        let mut file = info;
        for _ in 0..AUDIO_FRAMES {
            let mut f = vec![0u8; FRAME_LEN];
            f[..4].copy_from_slice(&header);
            file.extend_from_slice(&f);
        }
        file
    }

    /// #1137: the LAME tag's encoder delay (576) plus the decoder delay (529) is cut from the start.
    #[test]
    fn mp3_encoder_delay_is_trimmed() {
        let src = AudioFileSource::decode("tagged.mp3", Arc::from(tagged_mp3())).unwrap();
        let pcm = audio_cache().get(&src.key).expect("open inserted the PCM into the audio cache");
        assert_eq!(pcm[0].len(), AUDIO_FRAMES * 1152 - (576 + 529));
    }
}

/// A damaged FLAC keeps its length and timing: the frames that were lost are silence.
#[cfg(test)]
mod flac_damage_tests {
    use super::*;

    /// Frames each FLAC frame holds.
    const BLOCK: usize = 4096;
    /// FLAC frames in the test file.
    const FRAMES: usize = 10;

    fn crc(data: &[u8], bits: u32, poly: u32) -> u32 {
        let mut c = 0u32;
        for &b in data {
            c ^= u32::from(b) << (bits - 8);
            for _ in 0..8 {
                c = if c & (1 << (bits - 1)) != 0 { (c << 1) ^ poly } else { c << 1 };
            }
        }
        c & ((1 << bits) - 1)
    }

    fn tone() -> Vec<i16> {
        (0..BLOCK * FRAMES).map(|i| (8000.0 * (i as f64 * 0.05).sin()).round() as i16).collect()
    }

    /// A 48 kHz mono 16-bit FLAC of `tone()` in verbatim subframes (RFC 9639), declaring
    /// `declared` frames in STREAMINFO (0: unknown). Frame `k` is numbered `number(k)` (below 128,
    /// one byte), and the frames in `damaged` get a sample byte flipped, so their CRC-16 fails.
    fn flac(declared: u64, number: impl Fn(usize) -> usize, damaged: &[usize]) -> Vec<u8> {
        let mut out = b"fLaC".to_vec();
        out.extend_from_slice(&[0x80, 0, 0, 34]);
        // block sizes 4096, frame sizes unknown, 48 kHz, mono, 16 bits, `declared` samples, no MD5
        out.extend_from_slice(&[0x10, 0x00, 0x10, 0x00, 0, 0, 0, 0, 0, 0]);
        let packed = (48_000u64 << 44) | (15u64 << 36) | (declared & 0xF_FFFF_FFFF);
        out.extend_from_slice(&packed.to_be_bytes());
        out.extend_from_slice(&[0; 16]);
        let samples = tone();
        for k in 0..FRAMES {
            let n = number(k);
            assert!(n < 128);
            // fixed blocking, 4096 frames, 48 kHz, mono, 16 bits, the frame number
            let mut frame = vec![0xFF, 0xF8, 0xCA, 0x08, n as u8];
            frame.push(crc(&frame, 8, 0x07) as u8);
            frame.push(0x02); // verbatim subframe, no wasted bits
            for s in &samples[k * BLOCK..(k + 1) * BLOCK] {
                frame.extend_from_slice(&s.to_be_bytes());
            }
            let sum = crc(&frame, 16, 0x8005) as u16;
            frame.extend_from_slice(&sum.to_be_bytes());
            if damaged.contains(&k) {
                frame[100] ^= 0x5A;
            }
            out.extend_from_slice(&frame);
        }
        out
    }

    fn decode(bytes: Vec<u8>) -> Vec<f32> {
        let (_, rate, mut planes) = AudioFileSource::decode_file("t.flac", &Arc::from(bytes)).unwrap();
        assert_eq!((rate, planes.len()), (48_000, 1));
        planes.swap_remove(0)
    }

    /// `got` is the tone with exactly the frames in `lost` silent.
    fn assert_tone_with_silence(got: &[f32], lost: std::ops::Range<usize>) {
        let src = tone();
        assert_eq!(got.len(), src.len());
        for (i, (a, &b)) in got.iter().zip(&src).enumerate() {
            let want = if lost.contains(&i) { 0.0 } else { f32::from(b) / 32768.0 };
            assert!((a - want).abs() < 1e-6, "frame {i}: {a} vs {want}");
        }
    }

    #[test]
    fn an_intact_flac_decodes_whole() {
        assert_tone_with_silence(&decode(flac((BLOCK * FRAMES) as u64, |k| k, &[])), 0..0);
    }

    /// The demuxer drops a frame whose checksum fails; the audio after it came out one block early
    /// and the file decoded one block short.
    #[test]
    fn a_corrupt_flac_frame_becomes_silence_in_place() {
        assert_tone_with_silence(&decode(flac((BLOCK * FRAMES) as u64, |k| k, &[4])), 4 * BLOCK..5 * BLOCK);
        // a run of them is one gap
        assert_tone_with_silence(&decode(flac((BLOCK * FRAMES) as u64, |k| k, &[3, 4, 5])), 3 * BLOCK..6 * BLOCK);
        // and so is a lost first frame
        assert_tone_with_silence(&decode(flac((BLOCK * FRAMES) as u64, |k| k, &[0])), 0..BLOCK);
    }

    /// A timestamp that jumps past the declared length is not padded: the file says how long it is.
    /// With no declared length, a jump of up to 2^20 frames is lost audio; a longer one is not
    /// believed.
    #[test]
    fn a_jump_is_silence_only_within_the_length() {
        let src = tone();
        let jump = |shift: usize| move |k: usize| if k < 5 { k } else { k + shift };
        let got = decode(flac((BLOCK * FRAMES) as u64, jump(30), &[]));
        assert!(got.len() <= src.len(), "{} frames", got.len());
        // 100 frames of 4096 (409 600) are missing before frame 5
        let got = decode(flac(0, jump(100), &[]));
        assert_eq!(got.len(), src.len() + 100 * BLOCK);
        assert!(got[5 * BLOCK..105 * BLOCK].iter().all(|&s| s == 0.0));
        assert!((got[105 * BLOCK + 10] - f32::from(src[5 * BLOCK + 10]) / 32768.0).abs() < 1e-6);
        assert_eq!(flac_gap(5 * BLOCK as u64, 5 * BLOCK as u64 + MAX_FLAC_GAP_FRAMES + 1, None, 5 * BLOCK, 1), 0);
        assert_eq!(flac_gap(0, 100, Some(50), 0, 1), 0);
        assert_eq!(flac_gap(0, 100, Some(500), 0, 1), 100);
        // a declared length cannot make the decode grow without bound
        assert_eq!(flac_gap(0, 1 << 34, Some(1 << 35), 0, 2), 0);
    }
}

#[cfg(test)]
mod bounded_latm_tests {
    use super::*;

    #[test]
    fn a_latm_payload_length_beyond_the_frame_is_refused_before_it_is_reserved() {
        // useSameStreamMux, then a run of 255s that claims far more payload than the 24-byte frame holds
        let mut frame = vec![0x56, 0xE0, 0x00];
        frame.extend([0xFF; 20]);
        frame.push(0x7F);
        let mut last = Some(LatmConfig { asc: vec![0x11, 0x90], sample_rate: 48_000, channels: 2 });
        assert_eq!(latm_split(&frame, &mut last), None);
    }

    /// A LOAS frame: `fields` (value, bits) after the 3-byte header, then `payload` with its
    /// length, padded to a byte; the header's length is set to the body's.
    fn loas(fields: &[(u32, u32)], payload: &[u8]) -> Vec<u8> {
        let mut w = filmcraft_bitstream::BitWriter::new();
        for &(v, n) in fields {
            w.write_bits(v, n);
        }
        let mut len = payload.len();
        while len >= 255 {
            w.write_bits(255, 8);
            len -= 255;
        }
        w.write_bits(len as u32, 8);
        for &b in payload {
            w.write_bits(u32::from(b), 8);
        }
        w.align_zero();
        let body = w.finish();
        [&[0x56, 0xE0 | (body.len() >> 8) as u8, body.len() as u8][..], &body].concat()
    }

    /// `useSameStreamMux` 0 and a version-0 `StreamMuxConfig` for AAC-LC at `sf` with `ch`.
    fn config_fields(sf: u32, ch: u32) -> Vec<(u32, u32)> {
        // useSameStreamMux, audioMuxVersion, allStreamsSameTimeFraming, numSubFrames, numProgram,
        // numLayer; object type, rate index, configuration, its three flags; frameLengthType,
        // latmBufferFullness, otherDataPresent, crcCheckPresent
        vec![(0, 1), (0, 1), (1, 1), (0, 6), (0, 4), (0, 3), (2, 5), (sf, 4), (ch, 4), (0, 3), (0, 3), (0xFF, 8), (0, 1), (0, 1)]
    }

    #[test]
    fn a_channel_configuration_is_not_a_channel_count() {
        for (config, channels) in [(1, 1), (2, 2), (3, 3), (4, 4), (5, 5), (6, 6), (7, 8), (11, 7), (12, 8)] {
            let got = latm_config(&loas(&config_fields(3, config), &[0; 4])).unwrap_or_else(|| panic!("configuration {config} refused"));
            assert_eq!((got.channels, got.sample_rate), (channels, 48_000), "configuration {config}");
        }
    }

    #[test]
    fn a_reserved_channel_configuration_is_refused() {
        for config in [8, 9, 10, 13, 14, 15] {
            assert_eq!(latm_config(&loas(&config_fields(3, config), &[0; 4])), None, "configuration {config}");
        }
    }

    /// 5.1 as a program config element (centre, front pair, back pair, LFE) in the
    /// `StreamMuxConfig`, with `audioMuxVersion` 0 (the configuration inline) and 1 (`ascLen`
    /// before it, one fill byte after it): six channels, and the element is in the configuration
    /// the decoder gets. It played as silent stereo.
    #[test]
    fn a_program_config_element_in_the_stream_mux_config_gives_the_layout() {
        use filmcraft_aac::{AudioSpecificConfig, ProgramConfig};
        let pce = ProgramConfig { sf_index: 3, front: vec![(false, 0), (true, 0)], back: vec![(true, 1)], lfe: vec![0], ..Default::default() };
        // the AudioSpecificConfig on its own, to know its length and copy its bits
        let mut w = filmcraft_bitstream::BitWriter::new();
        w.write_bits(2, 5);
        w.write_bits(3, 4);
        w.write_bits(0, 4);
        w.write_bits(0, 3);
        pce.write(&mut w).unwrap();
        let asc_bits = w.bit_len();
        let asc = w.finish();
        let asc_fields: Vec<(u32, u32)> = (0..asc_bits).map(|i| (u32::from(asc[i / 8] >> (7 - i % 8) & 1), 1)).collect();
        let tail = [(0, 3), (0xFF, 8), (0, 1), (0, 1)];
        for version in [0, 1] {
            let mut f = vec![(0, 1), (version, 1)];
            if version == 1 {
                f.extend([(0, 1), (0, 2), (0xFF, 8)]); // audioMuxVersionA, taraBufferFullness
            }
            f.extend([(1, 1), (0, 6), (0, 4), (0, 3)]);
            if version == 1 {
                f.extend([(0, 2), (asc_bits as u32 + 8, 8)]); // ascLen, with a byte of fill
            }
            f.extend(asc_fields.iter().copied());
            if version == 1 {
                f.push((0xA5, 8));
            }
            f.extend(tail);
            let frame = loas(&f, &[9; 12]);
            let cfg = latm_config(&frame).unwrap_or_else(|| panic!("version {version} refused"));
            assert_eq!((cfg.channels, cfg.sample_rate), (6, 48_000), "version {version}");
            let parsed = AudioSpecificConfig::parse(&cfg.asc).unwrap();
            assert_eq!((parsed.channel_config, parsed.pce.as_ref().map(|p| p.layout())), (0, Some(pce.layout())), "version {version}");
            // the payload is found after the configuration
            assert_eq!(latm_split(&frame, &mut None).map(|(_, p)| p), Some(vec![9; 12]), "version {version}");
        }
        // a configuration 0 with an element that does not parse is refused, not played as stereo
        let mut f = config_fields(3, 0);
        f.truncate(9);
        assert_eq!(latm_config(&loas(&f, &[])), None);
    }

    #[test]
    fn mutated_latm_frames_never_panic() {
        let base = loas(&config_fields(3, 2), &[7; 40]);
        let mut x = 0x2545_F491u32;
        for _ in 0..20_000 {
            let mut f = base.clone();
            for _ in 0..1 + x % 4 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                let at = x as usize % f.len();
                f[at] = (x >> 8) as u8;
            }
            f.truncate(f.len() - (x >> 20) as usize % 8);
            let _ = latm_config(&f);
            let _ = latm_split(&f, &mut None);
            let mut last = latm_config(&base);
            let _ = latm_split(&f, &mut last);
        }
    }
}

#[cfg(test)]
mod packet_cache_tests {
    use super::*;

    /// A packet that claims a size (nothing is allocated).
    struct Claim(usize);
    impl PacketBytes for Claim {
        fn packet_bytes(&self) -> usize {
            self.0
        }
    }

    #[test]
    fn the_cache_is_held_to_its_byte_budget_and_keeps_the_newest() {
        let (mut packets, mut order, mut bytes) = (HashMap::new(), Vec::new(), 0usize);
        let third = MAX_PACKET_CACHE_BYTES / 3 + 1;
        for i in 0..5 {
            cache_packet(&mut packets, &mut order, &mut bytes, i, &Arc::new(Claim(third)));
        }
        assert_eq!(order, [3, 4], "only what fits in the budget stays, newest last");
        assert_eq!(bytes, 2 * third);
        // one packet over the whole budget is still kept (it is the newest)
        cache_packet(&mut packets, &mut order, &mut bytes, 9, &Arc::new(Claim(MAX_PACKET_CACHE_BYTES * 2)));
        assert_eq!(order, [9]);
        assert!(packets.contains_key(&9) && packets.len() == 1);
    }

    #[test]
    fn a_full_scan_of_pcm_packets_stays_within_16_mib() {
        let (mut packets, mut order, mut bytes) = (HashMap::new(), Vec::new(), 0usize);
        // 200 PCM chunks of 1 MiB each, as a waveform scan reads a long file
        for i in 0..200 {
            cache_packet(&mut packets, &mut order, &mut bytes, i, &Arc::new(Claim(1 << 20)));
            assert!(bytes <= 16 << 20, "cache holds {bytes} bytes after packet {i}");
        }
        assert_eq!(order.len(), 16);
    }

    #[test]
    fn the_entry_limit_still_applies() {
        let (mut packets, mut order, mut bytes) = (HashMap::new(), Vec::new(), 0usize);
        for i in 0..MAX_PACKET_CACHE_ENTRIES + 10 {
            cache_packet(&mut packets, &mut order, &mut bytes, i, &Arc::new(Claim(1)));
        }
        assert_eq!(order.len(), MAX_PACKET_CACHE_ENTRIES);
        assert_eq!(packets.len(), MAX_PACKET_CACHE_ENTRIES);
    }
}
