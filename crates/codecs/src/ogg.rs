//! Ogg audio source (`filmcraft-ogg` demux): Ogg Opus with our Opus decoder and Ogg Vorbis with the
//! bootstrap Vorbis decoder.
//!
//! Opus (RFC 7845): packet positions come from granule positions and TOC durations
//! ([`filmcraft_ogg::OpusTiming`]); the pre-skip samples land before 0 and are never returned, the
//! final page's end trimming is applied, and random access decodes [`crate::audio::OPUS_PRE_ROLL`]
//! of preceding packets first (so a seek gives the same samples as continuous playback).
//!
//! Vorbis: decoded once when opened into the shared audio cache (a compressed file's decoded
//! PCM costs far more than the file itself), each packet at the place its page's granule position
//! gives it ([`filmcraft_ogg::VorbisTiming`]): leading samples before the first page's granule and
//! samples after the last page's granule are dropped, a lost page (or a packet that does not
//! decode) is silence and the audio after it keeps its place, and a granule position jump past
//! what the file can hold is taken out ([`filmcraft_ogg::bound_gaps`]). See [`decode_vorbis`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaError, MediaInfo, MediaKind, MediaSource, SharedSource};
use filmcraft_ogg::{Codec, OggFile, OpusTiming};
use filmcraft_time::Tick;

use crate::CodecError;
use crate::audio::{OPUS_PRE_ROLL, OPUS_RATE, PacketDecoder, read_resampled};

impl filmcraft_ogg::ByteSource for crate::Src {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.0.read_at(offset, buf)
    }
}

pub fn sniff(head: &[u8]) -> bool {
    filmcraft_ogg::sniff(head)
}

struct OpusState {
    decoder: Option<PacketDecoder>,
    packets: HashMap<usize, Arc<Vec<Vec<f32>>>>,
    order: Vec<usize>,
    last_decoded: Option<usize>,
}

enum Kind {
    Opus {
        head: Box<filmcraft_opus::OpusHead>,
        timing: OpusTiming,
        state: Mutex<Box<OpusState>>,
    },
    /// Fully decoded planar samples, held in the shared audio cache (`pcm_key`); evicted
    /// sources decode the file again on the next read (#2473).
    Pcm {
        rate: u32,
        pcm_key: u64,
    },
}

pub struct OggSource {
    info: MediaInfo,
    bytes: crate::Src,
    file: OggFile,
    stream: usize,
    kind: Kind,
}

impl OggSource {
    pub fn open(name: &str, bytes: Arc<[u8]>) -> crate::Result<Self> {
        Self::open_reader(name, Arc::new(filmcraft_media::reader::MemReader(bytes)))
    }

    pub fn open_reader(name: &str, reader: filmcraft_media::SharedReader) -> crate::Result<Self> {
        let bytes = crate::Src(reader);
        let file = filmcraft_ogg::open(&bytes).map_err(|e| CodecError::Container(e.to_string()))?;
        for w in &file.warnings {
            log::warn!("{name}: {w}");
        }
        let stream = file
            .streams
            .iter()
            .position(|s| matches!(s.codec, Codec::Opus | Codec::Vorbis) && !s.packets.is_empty())
            .ok_or_else(|| CodecError::Unsupported("Ogg: no Opus or Vorbis stream".into()))?;
        let st = &file.streams[stream];
        let (kind, rate, channels, codec, pcm_frames) = match st.codec {
            Codec::Opus => {
                let head = filmcraft_opus::OpusHead::parse(&st.headers[0]).map_err(|e| CodecError::Unsupported(format!("Opus: {e}")))?;
                // A packet whose TOC gives no duration is concealed at the previous packet's
                // length (20 ms before any), so it takes that much of the timeline too.
                let mut last_duration = 960;
                let mut timing = OpusTiming::of_with_durations(st, head.pre_skip as u32, |packet| {
                    if let Some(duration) = filmcraft_ogg::opus_packet_samples(packet.prefix, packet.size) {
                        last_duration = duration;
                    }
                    last_duration
                });
                // a granule position jump past what the file can hold is damage, not silence
                if timing.bound_gaps(bytes.0.len()).contains(&true) {
                    log::warn!("{name}: a granule position jumps past what the file can hold; the audio after it follows on");
                }
                let channels = head.channels as u32;
                (
                    Kind::Opus {
                        head: Box::new(head),
                        timing,
                        state: Mutex::new(Box::new(OpusState { decoder: None, packets: HashMap::new(), order: Vec::new(), last_decoded: None })),
                    },
                    OPUS_RATE,
                    channels,
                    "Opus",
                    0,
                )
            }
            _ => {
                let VorbisPcm { rate, samples, damaged } = decode_vorbis(&file, &bytes, stream)?;
                if damaged {
                    log::warn!(
                        "{name}: a damaged granule position (a jump past what the file can hold, or a raised first page) is taken out; the audio after it follows on"
                    );
                }
                let ch = samples.len() as u32;
                let frames = samples.first().map_or(0, Vec::len) as i64;
                let pcm_key = crate::audio::fresh_key();
                crate::audio::audio_cache().insert(pcm_key, Arc::new(samples));
                (Kind::Pcm { rate, pcm_key }, rate, ch, "Vorbis", frames)
            }
        };
        let frames = match &kind {
            Kind::Opus { timing, .. } => timing.total,
            Kind::Pcm { .. } => pcm_frames,
        };
        let info = MediaInfo {
            name: name.to_string(),
            kind: MediaKind::AudioOnly,
            duration: Tick::from_units(frames, rate as i64),
            video: None,
            audio_streams: vec![AudioStreamInfo { sample_rate: rate, channels: channels.max(1), codec: codec.into(), bits_per_sample: None, name: None }],
            container: "Ogg".into(),
            start_timecode: None,
            file_size: Some(bytes.0.len()),
        };
        Ok(Self { info, bytes, file, stream, kind })
    }

    /// The demuxed file.
    pub fn file(&self) -> &OggFile {
        &self.file
    }

    /// Decoded Opus packet `i`. `None`: the packet failed to decode. It isn't cached, so a later
    /// read tries it again, and the decoder's position is forgotten: it may have advanced, so the
    /// next packet resets and primes it instead of decoding on from a half-consumed state.
    fn opus_packet(&self, st: &mut OpusState, head: &filmcraft_opus::OpusHead, timing: &OpusTiming, i: usize) -> crate::Result<Option<Arc<Vec<Vec<f32>>>>> {
        if let Some(p) = st.packets.get(&i) {
            return Ok(Some(p.clone()));
        }
        let read = |k: usize| self.file.read_packet(&self.bytes, self.stream, k).map_err(|e| CodecError::Container(e.to_string()));
        if st.decoder.is_none() {
            st.decoder = Some(PacketDecoder::opus(head.clone())?);
        }
        // false when an ordinary I/O pre-roll read failed: the packet is concealed for this request
        // without caching, while a deferred web read stops the request immediately (AV581)
        let mut primed = true;
        // Non-sequential access: reset and decode the pre-roll (RFC 7845 §4.6; see OPUS_PRE_ROLL).
        if st.last_decoded.is_none_or(|l| l + 1 != i) {
            st.last_decoded = None;
            let d = st.decoder.as_mut().ok_or_else(|| CodecError::Decode("no audio decoder".into()))?;
            d.reset();
            let at = timing.starts.get(i).copied().unwrap_or(i64::MAX);
            let from = timing.starts.partition_point(|&x| x <= at.saturating_sub(OPUS_PRE_ROLL as i64)).saturating_sub(1);
            for j in from..i {
                match crate::audio::read_preroll(|| read(j))? {
                    Some(prev) => {
                        let _ = d.decode(&prev, 0);
                    }
                    None => primed = false,
                }
            }
        }
        let data = read(i)?;
        let r = st.decoder.as_mut().ok_or_else(|| CodecError::Decode("no audio decoder".into()))?.decode(&data, 0);
        let samples = match r {
            Ok(samples) => samples,
            Err(e) => {
                log::debug!("Opus packet {i} failed to decode: {e}");
                st.last_decoded = None;
                return Ok(None);
            }
        };
        st.last_decoded = primed.then_some(i);
        let p = Arc::new(samples);
        if !primed {
            return Ok(Some(p));
        }
        st.packets.insert(i, p.clone());
        st.order.push(i);
        if st.order.len() > 2048 {
            let old = st.order.remove(0);
            st.packets.remove(&old);
        }
        Ok(Some(p))
    }
}

/// Samples (all channels together) the gaps between an Ogg Vorbis stream's packets (lost pages)
/// may always add to its decoded PCM, besides as many as its audio holds. The stream is decoded
/// whole, and [`filmcraft_ogg::bound_gaps`] lets gaps hold one longest packet per byte of the
/// file, which can ask for far more memory than the audio; past this budget the gaps stay out and
/// the packets follow on, as they did before (2^25 samples: 128 MiB of f32, about six minutes of
/// 48 kHz stereo).
const MAX_VORBIS_GAP_SAMPLES: u64 = 1 << 25;

/// An Ogg Vorbis stream decoded whole.
struct VorbisPcm {
    rate: u32,
    /// Planar samples from the first one to play.
    samples: Vec<Vec<f32>>,
    /// A damaged granule position was taken out: a jump past what the file (or the memory budget)
    /// can hold, or a raised first page.
    damaged: bool,
}

/// Decode a Vorbis stream fully, each packet at its place on the stream's timeline.
///
/// The places come from [`filmcraft_ogg::VorbisTiming`]: the samples each packet returns (from the
/// block sizes of its mode and the one before, Vorbis I §4.3.8) placed by the pages' granule
/// positions (§A.2), with the first page's negative start and the last page's end trimming. A
/// setup header whose modes our reader does not take (symphonia may) places the packets by what
/// they decode to instead. Leading packets that decode to nothing (the priming packet) take the
/// first sounding packet's place, and gaps between places are bounded by the file's size
/// ([`filmcraft_ogg::bound_gaps`]) and by [`MAX_VORBIS_GAP_SAMPLES`].
///
/// symphonia's output of each packet is written at its place into a zeroed buffer as long as the
/// stream plays, so a lost page stays silent and the audio after it keeps its place (it played
/// early by the lost length), as does a packet that fails to decode, for its block-size length. A
/// stream whose only audio packet is the first (which returns nothing), or of which no packet
/// decodes, is an error: "stream contains no audio".
fn decode_vorbis(file: &OggFile, bytes: &crate::Src, s: usize) -> crate::Result<VorbisPcm> {
    use symphonia::core::codecs::CODEC_TYPE_VORBIS;
    let no_audio = || CodecError::Decode("Vorbis: stream contains no audio".into());
    let st = file.streams.get(s).ok_or_else(|| CodecError::Decode("Vorbis: no such stream".into()))?;
    let [id, _, setup, ..] = st.headers.as_slice() else {
        return Err(CodecError::Decode("Vorbis: missing header packets".into()));
    };
    let vi = filmcraft_ogg::VorbisInfo::parse(id).ok_or_else(|| CodecError::Decode("Vorbis: bad identification header".into()))?;
    let mut extra = id.clone();
    extra.extend_from_slice(setup);
    let mut dec = PacketDecoder::new(CODEC_TYPE_VORBIS, vi.sample_rate, Some(extra))?;
    let ch = usize::from(vi.channels.max(1));
    let read = |i: usize| file.read_packet(bytes, s, i).map_err(|e| CodecError::Container(e.to_string()));
    // Packets decoded before they are placed: only when the modes do not read, and the places
    // come from what each packet decodes to.
    let mut decoded: Option<Vec<Option<Vec<Vec<f32>>>>> = None;
    let timing = match filmcraft_ogg::VorbisModes::parse(id, setup) {
        Some(modes) => filmcraft_ogg::VorbisTiming::with_modes(st, &modes),
        None => {
            let mut all = Vec::with_capacity(st.packets.len());
            for i in 0..st.packets.len() {
                all.push(dec.decode(&read(i)?, 0).ok());
            }
            let mut lengths = all.iter().map(|p| p.as_ref().and_then(|pcm| pcm.first()).map_or(0, |c| u32::try_from(c.len()).unwrap_or(u32::MAX)));
            let timing = filmcraft_ogg::VorbisTiming::of_with_durations(st, |_| lengths.next().unwrap_or(0));
            decoded = Some(all);
            timing
        }
    };
    // The presented timeline starts at the first sample to play (a stream cut from a longer one
    // starts later than 0); decoded samples before it keep negative places. Leading packets that
    // decode to nothing (the priming packet, on a page of its own or not) take the place of the
    // first packet that decodes to samples.
    let mut starts: Vec<i64> = timing.starts.iter().map(|x| x.saturating_sub(timing.first)).collect();
    let k = timing.durations.iter().position(|&d| d > 0).ok_or_else(no_audio)?;
    if let Some(&place) = starts.get(k) {
        starts.iter_mut().take(k).for_each(|x| *x = place);
    }
    let durations: Vec<u64> = timing.durations.iter().map(|&d| u64::from(d)).collect();
    let mut placed = starts.clone();
    let mut total = timing.total;
    let jumps = filmcraft_ogg::bound_gaps(&mut placed, &durations, &mut total, bytes.0.len());
    let mut damaged = timing.first_damaged || jumps.contains(&true);
    // decoded whole: gaps that would hold more silence than the audio holds samples and the
    // budget allows stay out, and the packets follow on
    let content = durations.iter().fold(0u64, |a, &d| a.saturating_add(d));
    let gaps = u64::try_from(total).unwrap_or(0).saturating_sub(content);
    if gaps.saturating_mul(ch as u64) > content.saturating_mul(ch as u64).max(MAX_VORBIS_GAP_SAMPLES) {
        placed = starts;
        total = timing.total;
        filmcraft_ogg::bound_gaps(&mut placed, &durations, &mut total, 0);
        damaged = true;
    }
    let frames = usize::try_from(total.max(0)).map_err(|_| CodecError::Decode("Vorbis: stream too long".into()))?;
    let mut out: Vec<Vec<f32>> = vec![vec![0.0; frames]; ch];
    let mut sounded = false;
    for (i, &at) in placed.iter().enumerate() {
        let pcm = match decoded.as_mut() {
            Some(all) => all.get_mut(i).and_then(Option::take),
            None => dec.decode(&read(i)?, 0).ok(),
        };
        // a packet that does not decode leaves its place silent
        let Some(pcm) = pcm else { continue };
        sounded |= pcm.first().is_some_and(|c| !c.is_empty());
        // the part of the packet on the presented timeline, from 0 to `frames`
        let from = usize::try_from(at.saturating_neg()).unwrap_or(0);
        let to = usize::try_from(at).unwrap_or(0);
        for (o, src) in out.iter_mut().zip(&pcm) {
            if let (Some(src), Some(dst)) = (src.get(from..), o.get_mut(to..)) {
                let n = src.len().min(dst.len());
                if let (Some(d), Some(s)) = (dst.get_mut(..n), src.get(..n)) {
                    d.copy_from_slice(s);
                }
            }
        }
    }
    if !sounded {
        return Err(no_audio());
    }
    Ok(VorbisPcm { rate: vi.sample_rate, samples: out, damaged })
}

impl Drop for OggSource {
    /// A closed Vorbis source gives its PCM back at once instead of holding budget until evicted.
    fn drop(&mut self) {
        if let Kind::Pcm { pcm_key, .. } = &self.kind {
            crate::audio::audio_cache().remove(pcm_key);
        }
    }
}

impl MediaSource for OggSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn video_frame(&self, _req: FrameRequest) -> Result<Arc<VideoFrame>, MediaError> {
        Err(MediaError::NoStream("video"))
    }

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer, MediaError> {
        let (head, timing, state) = match &self.kind {
            Kind::Pcm { rate, pcm_key } => {
                let samples = crate::audio::audio_cache()
                    .get_or_insert_with(*pcm_key, || decode_vorbis(&self.file, &self.bytes, self.stream).map(|p| Arc::new(p.samples)))
                    .map_err(MediaError::from)?;
                return read_resampled(&samples, *rate, start, frames, sample_rate);
            }
            Kind::Opus { head, timing, state } => (head, timing, state),
        };
        if sample_rate == 0 {
            return Err(MediaError::Decode("audio sample rate must be nonzero".into()));
        }
        let ch = head.channels.max(1);
        // Bound the request before the Opus frame count is derived from it (a rate of 1 Hz at most scales it by 48000).
        filmcraft_media::validate_audio_buffer_shape(ch, frames)?;
        let ratio = OPUS_RATE as f64 / sample_rate as f64;
        let exact = sample_rate == OPUS_RATE;
        let s0 = if exact { start } else { (start as f64 * ratio).floor() as i64 };
        let need = if exact { frames as i64 } else { (frames as f64 * ratio).ceil() as i64 + 2 };
        // OpusHead may declare up to 255 channels; the shared limit also bounds both buffers
        filmcraft_media::validate_audio_buffer_shape(ch, need.max(0) as usize)?;
        let mut src: Vec<Vec<f32>> = vec![vec![0.0; need.max(0) as usize]; ch];
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        let n = timing.starts.len();
        let mut i = timing.starts.partition_point(|&x| x <= s0.max(0)).saturating_sub(1);
        while i < n {
            let pk_start = timing.starts[i];
            if pk_start >= s0 + need || pk_start >= timing.total {
                break;
            }
            let Some(pk) = self.opus_packet(&mut st, head, timing, i)? else {
                // A packet that fails to decode is silence in its place (as MP4 plays one), up to
                // the next packet's start, whichever packet's sound ran into it before.
                let end = timing.starts.get(i + 1).copied().unwrap_or(i64::MAX);
                let span = crate::audio::window_span(pk_start, end, s0, src.first().map_or(0, Vec::len));
                for dst in &mut src {
                    if let Some(span) = dst.get_mut(span.clone()) {
                        span.fill(0.0);
                    }
                }
                i += 1;
                continue;
            };
            for (c, dst) in src.iter_mut().enumerate() {
                let Some(chan) = pk.get(c.min(pk.len().saturating_sub(1))) else { continue };
                for (k, v) in chan.iter().enumerate() {
                    let pos = pk_start + k as i64;
                    // before 0: pre-skip; at or after total: end trimming
                    if pos < 0 || pos >= timing.total {
                        continue;
                    }
                    let at = pos - s0;
                    if at >= 0 && (at as usize) < dst.len() {
                        dst[at as usize] = *v;
                    }
                }
            }
            i += 1;
        }
        drop(st);
        let mut out = AudioBuffer::silence(sample_rate, ch, frames);
        if exact {
            out.channels = src;
            return Ok(out);
        }
        filmcraft_media::resample_window_into(&src, s0, OPUS_RATE, start, sample_rate, &mut out.channels);
        Ok(out)
    }
}

/// Ogg Opus / Vorbis; other Ogg codecs (FLAC) fall through to the bootstrap audio opener.
fn handles(head: &[u8]) -> bool {
    sniff(head) && (head.windows(8).any(|w| w == b"OpusHead") || head.windows(7).any(|w| w == b"\x01vorbis"))
}

pub fn opener(name: &str, bytes: Arc<[u8]>) -> Option<Result<SharedSource, MediaError>> {
    if !handles(&bytes[..bytes.len().min(4096)]) {
        return None;
    }
    Some(OggSource::open(name, bytes).map(|s| Arc::new(s) as SharedSource).map_err(Into::into))
}

/// [`filmcraft_media::ReaderOpener`] for Ogg Opus / Vorbis.
pub fn reader_opener(name: &str, head: &[u8], reader: &filmcraft_media::SharedReader) -> Option<Result<SharedSource, MediaError>> {
    if !handles(&head[..head.len().min(4096)]) {
        return None;
    }
    Some(OggSource::open_reader(name, reader.clone()).map(|s| Arc::new(s) as SharedSource).map_err(Into::into))
}

#[cfg(test)]
mod cut_tests {
    use super::*;

    /// Ogg CRC-32 (polynomial 0x04C11DB7, no reflection, no final XOR; RFC 3533).
    fn crc(data: &[u8]) -> u32 {
        let mut crc = 0u32;
        for &b in data {
            crc ^= u32::from(b) << 24;
            for _ in 0..8 {
                crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
            }
        }
        crc
    }

    /// One page holding whole packets (each under 255 bytes).
    pub(super) fn page(out: &mut Vec<u8>, flags: u8, granule: i64, seq: u32, packets: &[&[u8]]) {
        let start = out.len();
        out.extend_from_slice(b"OggS");
        out.push(0);
        out.push(flags);
        out.extend_from_slice(&granule.to_le_bytes());
        out.extend_from_slice(&9u32.to_le_bytes());
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.push(packets.len() as u8);
        out.extend(packets.iter().map(|p| p.len() as u8));
        for p in packets {
            out.extend_from_slice(p);
        }
        let sum = crc(&out[start..]);
        out[start + 22..start + 26].copy_from_slice(&sum.to_le_bytes());
    }

    /// An Ogg Opus file of CELT 20 ms packets with pseudo-random payloads, 3 packets a page.
    fn opus_file(packets: usize) -> Vec<u8> {
        opus_file_with_gain(packets, 0)
    }

    /// As [`opus_file`], with `output_gain` (Q7.8 dB) written into the `OpusHead`.
    fn opus_file_with_gain(packets: usize, output_gain: i16) -> Vec<u8> {
        let mut head = b"OpusHead".to_vec();
        head.extend_from_slice(&[1, 1, 0, 0]);
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&output_gain.to_le_bytes());
        head.push(0);
        let mut f = Vec::new();
        page(&mut f, 0x02, 0, 0, &[&head]);
        page(&mut f, 0, 0, 1, &[b"OpusTags\0\0\0\0\0\0\0\0"]);
        let noise = filmcraft_testkit::cuts::noise(packets * 120, 6);
        let pkts: Vec<Vec<u8>> = noise
            .chunks(120)
            .map(|c| {
                let mut p = vec![0xF8];
                p.extend(c.iter().map(|v| (v * 127.0 + 128.0) as u8));
                p
            })
            .collect();
        let mut done = 0;
        for (seq, chunk) in (2u32..).zip(pkts.chunks(3)) {
            done += chunk.len();
            let refs: Vec<&[u8]> = chunk.iter().map(Vec::as_slice).collect();
            page(&mut f, if done == packets { 0x04 } else { 0 }, done as i64 * 960, seq, &refs);
        }
        f
    }

    /// Resampled audio must not depend on where a read starts (#4673): Opus (48 kHz) read at 47 kHz.
    #[test]
    fn resampled_opus_does_not_depend_on_the_read_cuts() {
        let src = OggSource::open("cuts.opus", opus_file(30).into()).unwrap();
        filmcraft_testkit::cuts::assert_cut_independent("Opus 48 kHz at 47 kHz", 1_000, 20_000, |s, n| src.audio(s, n, 47_000).unwrap().channels);
    }

    /// The `OpusHead` output gain is applied on import: -6 dB is about half the amplitude
    /// (upstream beecb2bfb).
    #[test]
    fn opus_head_output_gain_reaches_the_imported_samples() {
        let rms = |gain| {
            let src = OggSource::open("gain.opus", opus_file_with_gain(10, gain).into()).unwrap();
            let audio = src.audio(0, 9_600, 48_000).unwrap();
            let energy: f32 = audio.channels.iter().flatten().map(|s| s * s).sum();
            (energy / audio.channels.iter().map(Vec::len).sum::<usize>() as f32).sqrt()
        };
        let ratio = rms(-1_536) / rms(0);
        assert!((ratio - 0.5).abs() < 0.05, "-6 dB gain halves the level, got a ratio of {ratio}");
    }

    /// Upstream #5870 (beecb2bfb, 173d50524, b3b30c633, 1f146c059), adapted: a packet that fails
    /// to decode after the decoder has made progress plays as silence in its place, as MP4 plays
    /// one, rather than failing the read. It isn't cached (empty, as it used to be), the decoder's
    /// position is forgotten, and a later read decodes it again from reset, like a fresh source.
    #[test]
    fn a_failed_packet_is_silence_not_cached_and_retries_from_reset() {
        let bytes: Arc<[u8]> = opus_file(10).into();
        let src = OggSource::open("fail-once.opus", bytes.clone()).unwrap();
        let fresh = OggSource::open("fresh.opus", bytes).unwrap().audio(960, 960, 48_000).unwrap();
        assert!(fresh.channels[0].iter().any(|&v| v != 0.0), "packet 1 sounds");
        let Kind::Opus { state, .. } = &src.kind else { panic!("Opus source") };
        // packet 0 decodes first, so the decoder has progress (and a position) to lose
        src.audio(0, 960, 48_000).unwrap();
        {
            let mut st = state.lock().unwrap();
            assert_eq!(st.last_decoded, Some(0));
            st.decoder.as_mut().expect("decoder after packet 0").fail_next_decode();
        }
        let failed = src.audio(960, 960, 48_000).expect("a packet that fails to decode doesn't fail the read");
        assert!(failed.channels.iter().flatten().all(|&v| v == 0.0), "the failed packet is silence in its place");
        {
            let st = state.lock().unwrap();
            assert!(!st.packets.contains_key(&1), "the failed packet must not be cached");
            assert_eq!(st.last_decoded, None, "the decoder position must be forgotten for the retry");
        }
        let retried = src.audio(960, 960, 48_000).unwrap();
        assert_eq!(retried.channels, fresh.channels, "the retry decodes from reset state, like a fresh source");
    }
}

/// Ogg Vorbis placed by granule position (craft-libs' Vorbis timing series): the synthetic Vorbis
/// stream of [`crate::audio_timing_tests::synthetic_vorbis`] in Ogg pages.
#[cfg(test)]
mod vorbis_tests {
    use super::cut_tests::page;
    use super::*;
    use crate::audio_timing_tests::{SyntheticVorbis, synthetic_vorbis};

    const RATE: u32 = 48_000;

    /// Where packet `k`'s samples end in `v.want`.
    fn end_of(v: &SyntheticVorbis, k: usize) -> i64 {
        v.starts.get(k + 1).copied().unwrap_or(v.want[0].len() as i64)
    }

    /// The first `count` packets of `v` in an Ogg Vorbis file: the identification header on the
    /// first page, the comment and setup headers on the second, then `per_page` audio packets a
    /// page, each page's granule position where its last packet's samples end, the last page the
    /// end of the stream. `granule` may change a page's granule position; the audio pages in
    /// `lost` are left out (their sequence numbers too, as a lost page leaves them).
    fn ogg_file(v: &SyntheticVorbis, count: usize, per_page: usize, lost: &[usize], granule: impl Fn(usize, i64) -> i64) -> Vec<u8> {
        let mut f = Vec::new();
        page(&mut f, 0x02, 0, 0, &[&v.id]);
        page(&mut f, 0, 0, 1, &[&v.comment, &v.setup]);
        let pages: Vec<&[Vec<u8>]> = v.packets[..count].chunks(per_page).collect();
        for (p, packets) in pages.iter().enumerate() {
            if lost.contains(&p) {
                continue;
            }
            let last = p * per_page + packets.len() - 1;
            let refs: Vec<&[u8]> = packets.iter().map(Vec::as_slice).collect();
            page(&mut f, if p + 1 == pages.len() { 0x04 } else { 0 }, granule(p, end_of(v, last)), 2 + p as u32, &refs);
        }
        f
    }

    fn all_of(src: &OggSource) -> Vec<Vec<f32>> {
        let frames = src.info().duration.to_rational_floor(1, i64::from(RATE)) as usize;
        src.audio(0, frames, RATE).unwrap().channels
    }

    /// The whole file plays its packets back to back, as they decode.
    #[test]
    fn ogg_vorbis_packets_play_where_their_granule_positions_put_them() {
        let v = synthetic_vorbis(RATE);
        let src = OggSource::open("whole.ogg", ogg_file(&v, v.packets.len(), 4, &[], |_, g| g).into()).unwrap();
        assert_eq!(src.info().duration, Tick::from_units(v.want[0].len() as i64, i64::from(RATE)));
        let got = all_of(&src);
        for (c, w) in got.iter().zip(&v.want) {
            assert!(c.iter().zip(w).all(|(a, b)| a == b), "the packets decoded back to back");
        }
    }

    /// A lost page (here the third of audio, packets 8 to 11) is silence, and the audio after it
    /// keeps its place: the packets were appended as they decoded, so everything after a lost
    /// page played early by its length, and the file was that much shorter.
    #[test]
    fn audio_after_a_lost_ogg_vorbis_page_keeps_its_place() {
        let v = synthetic_vorbis(RATE);
        let whole = OggSource::open("whole.ogg", ogg_file(&v, v.packets.len(), 4, &[], |_, g| g).into()).unwrap();
        let lost = OggSource::open("lost.ogg", ogg_file(&v, v.packets.len(), 4, &[2], |_, g| g).into()).unwrap();
        assert_eq!(lost.info().duration, whole.info().duration, "the file keeps its length");
        let got = all_of(&lost);
        let (gap_from, gap_to, after) = (v.starts[8] as usize, v.starts[12] as usize, v.starts[13] as usize);
        for (c, w) in got.iter().zip(&v.want) {
            assert!(c[gap_from..gap_to].iter().all(|&x| x == 0.0), "the lost page is silent");
            assert!(c[..gap_from].iter().zip(&w[..gap_from]).all(|(a, b)| a == b), "the audio before it is untouched");
            // packet 12 overlaps with packet 7's block, not 11's; from packet 13 on the decode is the same
            assert!(c[after..].iter().zip(&w[after..]).all(|(a, b)| a == b), "the audio after it keeps its place");
        }
    }

    /// A stream whose only audio packet is the first, which only primes the decoder, holds no
    /// audio: it opened as media of no length.
    #[test]
    fn an_ogg_vorbis_stream_whose_only_audio_packet_is_the_first_is_an_error() {
        let v = synthetic_vorbis(RATE);
        let err = OggSource::open("one.ogg", ogg_file(&v, 1, 4, &[], |_, g| g).into()).err().expect("a stream without audio fails to open");
        assert!(err.to_string().contains("no audio"), "{err}");
        // two packets hold audio
        assert!(OggSource::open("two.ogg", ogg_file(&v, 2, 4, &[], |_, g| g).into()).is_ok());
    }

    /// A damaged granule position far past what the file can hold is taken out: the audio after it
    /// follows on, and the file is not months long (nor is that much silence allocated).
    #[test]
    fn a_damaged_ogg_vorbis_granule_position_is_taken_out() {
        let v = synthetic_vorbis(RATE);
        let whole = OggSource::open("whole.ogg", ogg_file(&v, v.packets.len(), 4, &[], |_, g| g).into()).unwrap();
        for jump in [1i64 << 40, filmcraft_ogg::MAX_OPUS_GRANULE] {
            // the fourth audio page, and every page after it, jumps
            let src =
                OggSource::open("jump.ogg", ogg_file(&v, v.packets.len(), 4, &[], |p, g| if p >= 3 { g.saturating_add(jump) } else { g }).into()).unwrap();
            assert!(src.info().duration <= whole.info().duration, "jump {jump}: lasts {:?}", src.info().duration);
            assert!(src.info().duration > Tick::ZERO);
            // only the fourth page jumps
            let src =
                OggSource::open("jump.ogg", ogg_file(&v, v.packets.len(), 4, &[], |p, g| if p == 3 { g.saturating_add(jump) } else { g }).into()).unwrap();
            assert!(src.info().duration <= whole.info().duration, "jump {jump} on one page: lasts {:?}", src.info().duration);
        }
    }
}
