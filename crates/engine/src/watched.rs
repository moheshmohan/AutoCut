//! Which of a source's pictures could not be decoded.
//!
//! The renderer leaves out a picture it can't get and carries on, so what is made of a damaged
//! file has nothing where they were, and nobody would know. A [`Watched`] source remembers them:
//! proxies and transcodes fail or warn by it (`proxies`), exports warn
//! ([`crate::media_pool::PoolProvider::undecoded`]).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::raw::{RawInfo, RawSettings};
use filmcraft_media::spherical::LensModel;
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaError, MediaInfo, MediaSource, SharedSource, Spherical};
use filmcraft_time::Tick;

/// Most pictures the times are kept of.
const MAX_UNDECODED: usize = 100_000;

/// What became of the pictures asked of a source so far.
#[derive(Clone, Debug, Default)]
pub(crate) struct Seen {
    decoded: bool,
    failed: BTreeSet<Tick>,
    /// What the decoder said of the first one that failed.
    why: String,
}

impl Seen {
    fn note(&mut self, time: Tick, r: &filmcraft_media::Result<Arc<VideoFrame>>) {
        match r {
            Ok(_) => {
                self.decoded = true;
                // (asked again, it worked)
                self.failed.remove(&time);
            }
            Err(e @ (MediaError::Decode(_) | MediaError::Io(_) | MediaError::Unsupported(_)))
                if !filmcraft_media::pending::is_set() && self.failed.len() < MAX_UNDECODED =>
            {
                if self.failed.is_empty() {
                    self.why = e.to_string();
                }
                self.failed.insert(time);
            }
            Err(_) => {}
        }
    }

    /// Add what `other`, of the same media, saw.
    pub(crate) fn add(&mut self, other: &Seen) {
        if self.failed.is_empty() {
            self.why.clone_from(&other.why);
        }
        self.decoded |= other.decoded;
        self.failed.extend(other.failed.iter().take(MAX_UNDECODED.saturating_sub(self.failed.len())));
    }

    /// What `made` (the copy, the export) of the media `name` misses: `None` when nothing does,
    /// `Err` when none of the pictures asked for could be decoded.
    pub(crate) fn missing(&self, name: &str, made: &str) -> std::result::Result<Option<String>, String> {
        let Some(first) = self.failed.first() else { return Ok(None) };
        if !self.decoded {
            return Err(format!("{name}: none of its pictures could be decoded ({})", self.why));
        }
        let n = self.failed.len();
        let what = if n == 1 { "1 picture".to_string() } else { format!("{n} pictures") };
        Ok(Some(format!("{name}: {what} could not be decoded and are missing in the {made} (first at {:.2} s: {})", first.seconds(), self.why)))
    }
}

/// A source that remembers which of its pictures could not be decoded.
pub(crate) struct Watched {
    inner: SharedSource,
    seen: Arc<Mutex<Seen>>,
}

impl Watched {
    /// `inner`, noting its pictures in `seen` (which others may share).
    pub(crate) fn new(inner: SharedSource, seen: Arc<Mutex<Seen>>) -> Arc<Self> {
        Arc::new(Self { inner, seen })
    }
}

impl MediaSource for Watched {
    fn info(&self) -> &MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let r = self.inner.video_frame(req);
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).note(req.time, &r);
        r
    }
    fn plain_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        self.inner.plain_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.inner.audio(start, frames, sample_rate)
    }
    fn audio_info(&self) -> Option<&AudioStreamInfo> {
        self.inner.audio_info()
    }
    fn is_offline_slate(&self) -> bool {
        self.inner.is_offline_slate()
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.inner.audio_stream(stream, start, frames, sample_rate)
    }
    fn reel(&self) -> Option<String> {
        self.inner.reel()
    }
    fn spherical(&self) -> Option<Spherical> {
        self.inner.spherical()
    }
    fn spherical_by(&self, lens: LensModel) -> Option<Spherical> {
        self.inner.spherical_by(lens)
    }
    fn max_scale(&self) -> f32 {
        self.inner.max_scale()
    }
    fn time_detail(&self) -> u32 {
        self.inner.time_detail()
    }
    fn raw_info(&self) -> Option<RawInfo> {
        self.inner.raw_info()
    }
    fn with_raw_settings(&self, settings: &RawSettings) -> Option<SharedSource> {
        self.inner.with_raw_settings(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_missing_is_counted_once_and_said_once() {
        let picture = || Ok(Arc::new(VideoFrame::rgba8(2, 2, vec![0; 16])));
        let bad = || Err(MediaError::Decode("slice 0".into()));
        let mut a = Seen::default();
        assert_eq!(a.missing("a.mov", "export"), Ok(None), "nothing asked for");
        for t in [5, 7, 5] {
            a.note(Tick(t), &bad());
        }
        assert!(a.missing("a.mov", "export").unwrap_err().contains("none of its pictures"));
        // decoded ahead it failed, asked again it did not
        a.note(Tick(7), &picture());
        a.note(Tick(9), &Err(MediaError::Cancelled));
        let said = a.missing("a.mov", "export").unwrap().unwrap();
        assert!(said.starts_with("a.mov: 1 picture could not be decoded") && said.contains("missing in the export") && said.contains("slice 0"), "{said}");
        // a subclip of the same media
        let mut b = Seen::default();
        b.note(Tick(5), &bad());
        b.note(Tick(6), &bad());
        a.add(&b);
        assert!(a.missing("a.mov", "copy").unwrap().unwrap().contains("2 pictures"));
    }
}
