//! [`HybridDecoder`]: a hardware decoder that turns into the software decoder for the same stream
//! when it fails mid-stream (decode error, session lost to a GPU change or sleep, an in-band
//! parameter-set change it was not set up for), without the caller noticing.
//!
//! The hybrid keeps the samples fed since a point decoding can restart from (the run's first sample,
//! then every IDR / IRAP access unit): the last one before which every picture has been returned. A
//! hardware decoder works on a few samples at once, so it can lose a picture and say so only after
//! the next restart point went in, or in a flush. On a failure it builds the software decoder
//! ([`filmcraft_codecs::software_video_decoder`], skipping registered factories), replays those
//! samples through it and carries on, dropping pictures the hardware already returned and keeping
//! the ones it had decoded but not yet returned, so the output is the software decoder's own
//! sequence. That replay log is bounded; past the bound a failure is reported as an error, the
//! decoder asks for a restart ([`VideoDecoder::must_restart`]) and goes on in software from the next
//! seek ([`VideoDecoder::reset`]) or restart point.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use filmcraft_codecs::hw::StreamInfo;
use filmcraft_codecs::{CodecError, DecodedFrame, Result, VideoDecoder};
use filmcraft_isobmff::SampleEntry;

/// Replay log bounds: samples and bytes since the last restart point.
const LOG_MAX_SAMPLES: usize = 600;
const LOG_MAX_BYTES: usize = 256 << 20;
/// Presentation times remembered as returned (older ones are forgotten first).
const EMITTED_MAX: usize = 4096;
/// Pictures held while software replays a hardware run.  The replay log is bounded by bytes and
/// samples, but an invalid stream can still make one sample produce many decoded pictures.
const REPLAY_OUTPUT_MAX: usize = 4096;

/// A sample of the replay log decoding can restart at.
struct Restart {
    /// Its index in the log.
    at: usize,
    /// Everything before it can be forgotten once a picture with this pts, or a later one, was
    /// returned (pictures come out in presentation order).
    after: i64,
}

/// A hardware decoder with a transparent software fallback.
pub struct HybridDecoder {
    hw: Option<Box<dyn VideoDecoder>>,
    sw: Option<Box<dyn VideoDecoder>>,
    entry: SampleEntry,
    info: StreamInfo,
    draft: bool,
    /// Samples (and pts) a failure is replayed from; `None` once the bound was passed.
    log: Option<Vec<(Vec<u8>, i64)>>,
    log_bytes: usize,
    /// The log's restart points, the first at its start.
    restarts: VecDeque<Restart>,
    /// The highest pts among samples that are no longer in the log although their picture had not
    /// been returned: a failure before it has been cannot be replayed.
    forgotten: Option<i64>,
    /// Pictures returned since the last reset (by pts).
    emitted: BTreeSet<i64>,
    /// The highest pts returned since the last reset.
    returned: Option<i64>,
    /// A failure could not be replayed: nothing comes out until the next restart point.
    restart: bool,
    /// What the last `flush` could not make up for.
    flush_error: Option<CodecError>,
    /// Pictures the hardware had decoded but not returned when it failed.
    carry: BTreeMap<i64, DecodedFrame>,
    /// The VP9 format baseline is still to come, from the run's first key frame
    /// ([`HybridDecoder::defer_vp9_baseline`]).
    vp9_baseline_pending: bool,
    /// Whether the baseline is deferred at all, so `reset` can wait for the next run's.
    vp9_baseline_deferred: bool,
}

impl HybridDecoder {
    /// Wrap `hw`, a decoder for `entry` (whose stream is described by `info`).
    pub fn new(hw: Box<dyn VideoDecoder>, entry: SampleEntry, info: impl Into<StreamInfo>) -> Self {
        let info = info.into();
        filmcraft_codecs::hw::note_hw_session();
        Self {
            hw: Some(hw),
            sw: None,
            entry,
            info,
            draft: false,
            log: Some(Vec::new()),
            log_bytes: 0,
            restarts: VecDeque::new(),
            forgotten: None,
            emitted: BTreeSet::new(),
            returned: None,
            restart: false,
            flush_error: None,
            carry: BTreeMap::new(),
            vp9_baseline_pending: false,
            vp9_baseline_deferred: false,
        }
    }

    /// Establish the VP9 format baseline from the first key frame instead of the sample entry.
    ///
    /// Only for a decoder that builds its session from that key frame (VideoToolbox: a VP9
    /// entry may carry provisional defaults, e.g. a WebM without `CodecPrivate`). A decoder
    /// whose session was set up from the entry (Media Foundation) must not defer: there the
    /// first key frame disagreeing with the entry is a change the session cannot handle, and
    /// the hybrid falls back to software for it. A no-op for other codecs.
    pub fn defer_vp9_baseline(mut self) -> Self {
        self.vp9_baseline_pending = matches!(&self.info, StreamInfo::Frame(i) if i.codec == filmcraft_codecs::hw::FrameCodec::Vp9);
        self.vp9_baseline_deferred = self.vp9_baseline_pending;
        self
    }

    /// Whether the hardware decoder is still in use (false after a fallback).
    pub fn is_hardware(&self) -> bool {
        self.hw.is_some()
    }

    /// Add a sample to the replay log, and drop from its front what no failure needs any more.
    fn remember(&mut self, sample: &[u8], pts: i64) {
        while let Some(next) = self.restarts.get(1)
            && self.returned.is_some_and(|r| r >= next.after)
        {
            self.forget_first_run();
        }
        if self.info.is_irap(sample) {
            // Replaying from an HEVC CRA itself would treat it as a first picture and drop its RASL
            // pictures, which the hardware decodes: the run before it stays until the CRA's own
            // picture, which follows them, is out.
            let cra = self.info.keeps_previous_restart(sample).then_some(pts);
            match self.log.as_ref() {
                Some(log) => {
                    let after = log.iter().map(|s| s.1).chain(cra).max().unwrap_or(i64::MIN);
                    self.restarts.push_back(Restart { at: log.len(), after });
                }
                None => {
                    self.log = Some(Vec::new());
                    self.log_bytes = 0;
                    self.restarts = VecDeque::from([Restart { at: 0, after: i64::MIN }]);
                    self.forgotten = self.forgotten.max(cra);
                }
            }
        } else if self.restarts.is_empty() && self.log.is_some() {
            self.restarts.push_back(Restart { at: 0, after: i64::MIN });
        }
        let over = |log: &[(Vec<u8>, i64)], bytes: usize| log.len() >= LOG_MAX_SAMPLES || bytes.saturating_add(sample.len()) > LOG_MAX_BYTES;
        while self.restarts.len() > 1 && self.log.as_ref().is_some_and(|l| over(l, self.log_bytes)) {
            self.forgotten = self.forgotten.max(self.restarts.get(1).map(|r| r.after));
            self.forget_first_run();
        }
        match self.log.as_mut() {
            Some(log) if !over(log, self.log_bytes) => {
                self.log_bytes = self.log_bytes.saturating_add(sample.len());
                log.push((sample.to_vec(), pts));
            }
            log => {
                let lost = log.into_iter().flat_map(|l| l.iter().map(|s| s.1)).chain([pts]).max();
                self.forgotten = self.forgotten.max(lost);
                self.log = None;
                self.log_bytes = 0;
                self.restarts.clear();
            }
        }
    }

    /// Start the log at its second restart point.
    fn forget_first_run(&mut self) {
        self.restarts.pop_front();
        let Some(n) = self.restarts.front().map(|r| r.at) else { return };
        if let Some(log) = self.log.as_mut() {
            log.drain(..n.min(log.len()));
            self.log_bytes = log.iter().map(|s| s.0.len()).sum();
        }
        for r in &mut self.restarts {
            r.at = r.at.saturating_sub(n);
        }
    }

    fn note_emitted(&mut self, out: &[DecodedFrame]) {
        for f in out {
            self.emitted.insert(f.pts);
            self.returned = self.returned.max(Some(f.pts));
        }
        while self.emitted.len() > EMITTED_MAX {
            self.emitted.pop_first();
        }
    }

    /// Retain software replay output without letting a corrupt access unit turn the bounded
    /// sample replay into an unbounded frame queue.
    fn retain_replay(frames: &mut Vec<DecodedFrame>, mut out: Vec<DecodedFrame>) -> Result<()> {
        if frames.len().saturating_add(out.len()) > REPLAY_OUTPUT_MAX {
            return Err(CodecError::Decode("software fallback replay produced too many frames".into()));
        }
        frames.append(&mut out);
        Ok(())
    }

    /// In-band parameter sets (sequence header, key frame format) that differ from the baseline
    /// the hardware session was set up from: the sample entry's, or, for a VP9 decoder deferred
    /// with [`HybridDecoder::defer_vp9_baseline`], the first key frame's (whose header is
    /// authoritative when the entry carries only provisional defaults).
    ///
    /// VP9 colour counts only for a deferred baseline: that decoder fixes the colour when it
    /// makes its session, while one set up from the entry (Media Foundation) follows colour
    /// changes itself.
    fn parameter_sets_changed(&self, sample: &[u8]) -> bool {
        self.info.parameters_changed(sample) || (self.vp9_baseline_deferred && matches!(&self.info, StreamInfo::Frame(i) if i.vp9_color_changed(sample)))
    }

    /// Software output after a fallback: pictures already returned are dropped, carried hardware
    /// pictures are merged in presentation order (a software picture replaces the carried one with
    /// the same pts).
    fn merge(&mut self, frames: Vec<DecodedFrame>) -> Vec<DecodedFrame> {
        let mut out = Vec::with_capacity(frames.len());
        for f in frames {
            if self.emitted.contains(&f.pts) {
                self.carry.remove(&f.pts);
                continue;
            }
            while let Some(e) = self.carry.first_entry() {
                if *e.key() >= f.pts {
                    break;
                }
                out.push(e.remove());
            }
            self.carry.remove(&f.pts);
            out.push(f);
        }
        self.note_emitted(&out);
        out
    }

    /// Switch to the software decoder after `err`, replaying the log (which ends with the sample
    /// that failed). The replay goes on past samples the software decoder rejects, as decoding in
    /// software from the restart point would: one that the hardware had already decoded is logged
    /// (its call returned long ago), and if the failed sample itself is rejected its error is this
    /// call's, while the pictures replayed before it are kept for the next output.
    fn fall_back(&mut self, err: CodecError) -> Result<Vec<DecodedFrame>> {
        let Some(mut hw) = self.hw.take() else { return Err(err) };
        log::warn!("{} failed ({err}); continuing with the software decoder", hw.name());
        filmcraft_codecs::hw::note_hw_fallback_because(hw.name(), &self.entry, &err.to_string());
        for f in hw.flush() {
            if !self.emitted.contains(&f.pts) {
                self.carry.insert(f.pts, f);
            }
        }
        drop(hw);
        let mut sw = filmcraft_codecs::software_video_decoder(&self.entry).map_err(|e| CodecError::Decode(format!("{err}; no software decoder: {e}")))?;
        sw.set_draft(self.draft);
        self.sw = Some(sw);
        let missing = self.forgotten.is_some_and(|f| self.returned.is_none_or(|r| r < f));
        let Some(log) = self.log.take().filter(|_| !missing) else {
            // Too far from a restart point to replay: the next seek restarts in software.
            self.carry.clear();
            self.restart = true;
            return Err(CodecError::Decode(format!("{err} (continuing in software after the next seek)")));
        };
        let mut frames = Vec::new();
        let mut rejected = None;
        let last = log.len().saturating_sub(1);
        for (i, (s, p)) in log.iter().enumerate() {
            let Some(sw) = self.sw.as_mut() else { break };
            match sw.decode(s, *p) {
                Ok(out) => Self::retain_replay(&mut frames, out)?,
                Err(e) if i == last => rejected = Some(e),
                Err(e) => log::warn!("software replay after the hardware decoder failed: {e}"),
            }
        }
        self.log = Some(log);
        match rejected {
            None => Ok(self.merge(frames)),
            Some(e) => {
                for f in frames {
                    if !self.emitted.contains(&f.pts) {
                        self.carry.insert(f.pts, f);
                    }
                }
                Err(e)
            }
        }
    }
}

impl VideoDecoder for HybridDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        if self.restart {
            if !self.info.is_irap(sample) {
                return Err(CodecError::Decode("the software decoder waits for a seek or a key frame".into()));
            }
            self.restart = false;
        }
        if let Some(sw) = self.sw.as_mut() {
            let frames = sw.decode(sample, pts)?;
            return Ok(self.merge(frames));
        }
        self.remember(sample, pts);
        if self.vp9_baseline_pending
            && let StreamInfo::Frame(info) = &mut self.info
            && let Some(p) = info.picture_params(sample)
        {
            info.profile = p.profile;
            info.size = p.size;
            info.bit_depth = p.bit_depth;
            info.subsampling = p.subsampling;
            info.color = Some(p.color);
            self.vp9_baseline_pending = false;
        }
        if self.parameter_sets_changed(sample) {
            return self.fall_back(CodecError::Decode("in-band parameter sets differ from the sample entry".into()));
        }
        let Some(hw) = self.hw.as_mut() else {
            return Err(CodecError::Decode("no decoder".into()));
        };
        match hw.decode(sample, pts) {
            Ok(out) => {
                filmcraft_codecs::hw::note_hw_frames(out.len());
                self.note_emitted(&out);
                Ok(out)
            }
            Err(e) => self.fall_back(e),
        }
    }

    fn flush(&mut self) -> Vec<DecodedFrame> {
        let mut out = Vec::new();
        if let Some(hw) = self.hw.as_mut() {
            let pictures = hw.flush();
            let Some(err) = hw.flush_error() else {
                filmcraft_codecs::hw::note_hw_frames(pictures.len());
                self.note_emitted(&pictures);
                return pictures;
            };
            // One is missing: the others wait for the replay to give it.
            self.carry.extend(pictures.into_iter().map(|f| (f.pts, f)));
            match self.fall_back(err) {
                Ok(replayed) => out = replayed,
                Err(e) if self.restart => {
                    self.flush_error = Some(e);
                    return Vec::new();
                }
                Err(e) => log::warn!("software replay after the hardware decoder failed: {e}"),
            }
        }
        let frames = self.sw.as_mut().map(|d| d.flush()).unwrap_or_default();
        out.extend(self.merge(frames));
        out.extend(std::mem::take(&mut self.carry).into_values());
        out
    }

    fn flush_error(&mut self) -> Option<CodecError> {
        self.flush_error.take()
    }

    fn must_restart(&self) -> bool {
        self.restart
    }

    fn reset(&mut self) {
        if let Some(hw) = self.hw.as_mut() {
            hw.reset();
        }
        if let Some(sw) = self.sw.as_mut() {
            sw.reset();
        }
        self.log = Some(Vec::new());
        self.log_bytes = 0;
        self.restarts.clear();
        self.forgotten = None;
        self.returned = None;
        self.restart = false;
        self.flush_error = None;
        self.emitted.clear();
        self.carry.clear();
        // The next run's first key frame sets the baseline again: `info` still holds this run's
        // parameters, and comparing the new run with them would send it to software.
        self.vp9_baseline_pending = self.vp9_baseline_deferred;
    }

    fn name(&self) -> &str {
        match (&self.hw, &self.sw) {
            (Some(hw), _) => hw.name(),
            (None, Some(sw)) => sw.name(),
            (None, None) => "hardware decoder",
        }
    }

    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        self.info.is_random_access(sample)
    }

    fn is_disposable(&self, sample: &[u8]) -> bool {
        self.info.is_disposable(sample)
    }

    fn set_draft(&mut self, on: bool) {
        self.draft = on;
        if let Some(sw) = self.sw.as_mut() {
            sw.set_draft(on);
        }
    }
}

#[cfg(test)]
mod tests {
    use filmcraft_frame::VideoFrame;

    use super::*;

    fn frame(pts: i64) -> DecodedFrame {
        DecodedFrame { pts, frame: VideoFrame::rgba8(1, 1, vec![0, 0, 0, 255]), draft: false }
    }

    #[test]
    fn replay_output_has_a_hard_limit() {
        let mut retained = Vec::new();
        HybridDecoder::retain_replay(&mut retained, (0..REPLAY_OUTPUT_MAX as i64).map(frame).collect()).unwrap();

        let err = HybridDecoder::retain_replay(&mut retained, vec![frame(REPLAY_OUTPUT_MAX as i64)]).unwrap_err();
        assert!(err.to_string().contains("too many frames"));
        assert_eq!(retained.len(), REPLAY_OUTPUT_MAX);
    }

    struct StubHwDecoder;

    impl VideoDecoder for StubHwDecoder {
        fn decode(&mut self, _sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
            Ok(vec![frame(pts)])
        }
        fn flush(&mut self) -> Vec<DecodedFrame> {
            Vec::new()
        }
        fn reset(&mut self) {}
        fn name(&self) -> &str {
            "stub-hw"
        }
    }

    /// The hardware counters are process-wide: tests that drive a `HybridDecoder` hold this, so
    /// one test's fallback does not show up in another's counter comparison.
    static COUNTERS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn counters() -> std::sync::MutexGuard<'static, ()> {
        COUNTERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn vp9_keyframe_header(w: u16, h: u16) -> Vec<u8> {
        let wm1 = w - 1;
        let hm1 = h - 1;
        let mut out = vec![0u8; 32];
        out[0] = 0x82;
        out[1] = 0x49;
        out[2] = 0x83;
        out[3] = 0x42;
        out[4] = (wm1 >> 12) as u8;
        out[5] = (wm1 >> 4) as u8;
        out[6] = ((wm1 & 0x0f) << 4) as u8 | (hm1 >> 12) as u8;
        out[7] = (hm1 >> 4) as u8;
        out[8] = ((hm1 & 0x0f) << 4) as u8;
        // header_size_in_bytes = 1 (bits 96..112 -> bytes 12..14)
        out[13] = 1;
        out
    }

    #[test]
    fn deferred_vp9_baseline_accepts_first_keyframe_and_catches_later_change() {
        let _counters = counters();
        let entry = filmcraft_isobmff::SampleEntry::video(
            filmcraft_isobmff::FourCc(*b"vp09"),
            filmcraft_isobmff::CodecConfig::Vp9(filmcraft_isobmff::VpcConfig::default()),
            32,
            32,
        );
        let info = filmcraft_codecs::hw::FrameStreamInfo::from_entry(&entry).unwrap().unwrap();
        let mut hybrid = HybridDecoder::new(Box::new(StubHwDecoder), entry, info).defer_vp9_baseline();

        let kf64 = vp9_keyframe_header(64, 64);
        hybrid.decode(&kf64, 0).unwrap();
        assert!(hybrid.is_hardware(), "first keyframe should establish baseline without software fallback");

        let kf32 = vp9_keyframe_header(32, 32);
        hybrid.decode(&kf32, 1).unwrap();
        assert!(!hybrid.is_hardware(), "later keyframe with different dimensions should trigger software fallback");
    }

    #[test]
    fn deferred_vp9_baseline_is_reestablished_after_reset() {
        let _counters = counters();
        let entry = filmcraft_isobmff::SampleEntry::video(
            filmcraft_isobmff::FourCc(*b"vp09"),
            filmcraft_isobmff::CodecConfig::Vp9(filmcraft_isobmff::VpcConfig::default()),
            32,
            32,
        );
        let info = filmcraft_codecs::hw::FrameStreamInfo::from_entry(&entry).unwrap().unwrap();
        let mut hybrid = HybridDecoder::new(Box::new(StubHwDecoder), entry, info).defer_vp9_baseline();

        hybrid.decode(&vp9_keyframe_header(64, 64), 0).unwrap();
        assert!(hybrid.is_hardware(), "first run establishes its baseline");
        hybrid.reset();
        hybrid.decode(&vp9_keyframe_header(32, 32), 1).unwrap();
        assert!(hybrid.is_hardware(), "after a reset the next run re-establishes its baseline instead of comparing against the previous run");
    }

    /// Fails at one sample; before it, returns the pictures two samples late.
    struct FailsAt {
        held: VecDeque<i64>,
        at: i64,
    }

    impl VideoDecoder for FailsAt {
        fn decode(&mut self, _sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
            if pts == self.at {
                return Err(CodecError::Decode("session lost (test)".into()));
            }
            self.held.push_back(pts);
            Ok(if self.held.len() > 2 { self.held.pop_front().map(frame).into_iter().collect() } else { Vec::new() })
        }
        fn flush(&mut self) -> Vec<DecodedFrame> {
            self.held.drain(..).map(frame).collect()
        }
        fn reset(&mut self) {
            self.held.clear();
        }
        fn name(&self) -> &str {
            "fails at"
        }
    }

    /// The replay log drops a run once its pictures are out, keeps it while one is not, and says so
    /// when a failure needs samples it no longer has.
    #[test]
    fn the_replay_log_keeps_what_a_failure_may_need() {
        let _counters = counters();
        let entry = filmcraft_isobmff::SampleEntry::video(
            filmcraft_isobmff::FourCc(*b"vp09"),
            filmcraft_isobmff::CodecConfig::Vp9(filmcraft_isobmff::VpcConfig::default()),
            32,
            32,
        );
        let info = filmcraft_codecs::hw::FrameStreamInfo::from_entry(&entry).unwrap().unwrap();
        let key = vp9_keyframe_header(32, 32);
        let delta = [0x86u8, 0, 0];
        let long = LOG_MAX_SAMPLES as i64 + 50;
        let run = |at: i64, keys: &[i64], n: i64| {
            let hw = FailsAt { held: VecDeque::new(), at };
            let mut d = HybridDecoder::new(Box::new(hw), entry.clone(), info.clone()).defer_vp9_baseline();
            for p in 0..n {
                d.decode(if keys.contains(&p) { &key } else { &delta }, p).unwrap();
            }
            d
        };
        // Two samples in flight: right after a key frame both runs are kept, soon after only one.
        let d = run(i64::MAX, &[0, 20], 21);
        assert_eq!((d.log.as_ref().map(Vec::len), d.restarts.len()), (Some(21), 2));
        let d = run(i64::MAX, &[0, 20], 24);
        assert_eq!((d.log.as_ref().map(Vec::len), d.restarts.len()), (Some(4), 1));
        assert_eq!(d.log_bytes, key.len() + 3 * delta.len());
        // All key frames: only the ones whose picture may be missing.
        let d = run(i64::MAX, &(0..50).collect::<Vec<_>>(), 50);
        assert_eq!(d.log.as_ref().map(Vec::len), Some(3));

        // A run past the bound cannot be replayed: a restart is asked for, until a key frame or a reset.
        let mut d = run(long, &[0], long);
        assert!(d.log.is_none() && !d.must_restart());
        assert!(d.decode(&delta, long).is_err() && d.must_restart());
        assert!(d.decode(&delta, long + 1).is_err() && d.must_restart());
        d.reset();
        assert!(!d.must_restart() && !d.is_hardware());
        // Nor can a picture of it that is still missing when the next run has begun.
        let mut d = run(long + 1, &[0, long], long + 1);
        assert!(d.decode(&delta, long + 1).is_err() && d.must_restart());
        // Once its pictures are out, a failure in the next run is replayed (the stand-in samples
        // are not decodable, so the replay reports an error of its own).
        let mut d = run(long + 6, &[0, long], long + 6);
        assert!(d.decode(&delta, long + 6).is_err() && !d.must_restart());
    }

    #[test]
    fn vp9_entry_based_decoder_keeps_the_entry_baseline() {
        let _counters = counters();
        // Without deferral (Media Foundation: its session was made from the entry) a first key
        // frame disagreeing with the entry in size is a change it cannot handle: software.
        let entry = filmcraft_isobmff::SampleEntry::video(
            filmcraft_isobmff::FourCc(*b"vp09"),
            filmcraft_isobmff::CodecConfig::Vp9(filmcraft_isobmff::VpcConfig::default()),
            32,
            32,
        );
        let info = filmcraft_codecs::hw::FrameStreamInfo::from_entry(&entry).unwrap().unwrap();
        let mut hybrid = HybridDecoder::new(Box::new(StubHwDecoder), entry, info);

        hybrid.decode(&vp9_keyframe_header(64, 64), 0).unwrap();
        assert!(!hybrid.is_hardware(), "first keyframe disagreeing with the entry should trigger software fallback");
    }
}
