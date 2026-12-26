//! B-frames in an MP4 without composition offsets ([`crate::picture_order`]).

use filmcraft_isobmff::{Brand, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use filmcraft_media::{FrameRequest, MediaSource};
use filmcraft_time::Tick;

use crate::mp4::Mp4Source;
use crate::picture_order::{REORDER_PROBE, order_pictures};

/// H.264 with B-frames, a 25 fps 64×64 MP4 whose picture `k` has luma `20 + 6k`: `offsets` writes the
/// composition offsets, which say in which order the pictures are shown.
fn b_frame_mp4(n: usize, offsets: bool) -> Vec<u8> {
    b_frame_cut(n, offsets, 0, &[], None)
}

/// [`b_frame_mp4`] from the stored picture `from` on, the samples `instant` with no duration, played
/// from the media time `start`.
fn b_frame_cut(n: usize, offsets: bool, from: usize, instant: &[usize], start: Option<i64>) -> Vec<u8> {
    use filmcraft_h264enc::{Encoder, EncoderConfig, PacketFormat, YuvFrame};
    let mut enc = Encoder::new(EncoderConfig { format: PacketFormat::LengthPrefixed, ..EncoderConfig::new(64, 64, 25, 1) }).expect("encoder");
    let chroma = vec![128u8; 32 * 32];
    let mut packets = Vec::new();
    for k in 0..n {
        let y = vec![luma_of(k); 64 * 64];
        packets.extend(enc.try_encode(&YuvFrame { y: &y, u: &chroma, v: &chroma, y_stride: 64, uv_stride: 32 }, k as i64).expect("encode"));
    }
    packets.extend(enc.flush());
    assert!(packets.windows(2).any(|p| p[1].pts < p[0].pts), "the stream has no B-frames");
    let entry = SampleEntry::avc(filmcraft_isobmff::AvcConfig::parse(&enc.avcc()).expect("avcC"), 64, 64);
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).expect("writer");
    let t = mux.add_track(TrackConfig { media_start: start, ..TrackConfig::new(entry, 25) }).expect("track");
    for (i, p) in packets[from..].iter().enumerate() {
        let composition_offset = if offsets { (p.pts - p.dts) as i32 } else { 0 };
        let duration = u32::from(!instant.contains(&i));
        mux.write_sample(t, WriteSample { data: &p.data, duration, composition_offset, is_sync: p.keyframe || i == 0 }).expect("sample");
    }
    mux.finish_faststart().expect("finish").into_inner()
}

fn luma_of(k: usize) -> u8 {
    20u8.wrapping_add(6u8.wrapping_mul(k as u8))
}

/// The pictures `src` shows at frames `0..n`, known by their luma.
fn shown(src: &Mp4Source, n: usize) -> Vec<usize> {
    let picture = |k: usize| {
        let f = src.video_frame(FrameRequest::full(Tick::from_rational(k as i64, 1, 25))).expect("frame");
        let y = i32::from(crate::tests::yuv_bytes(&f)[32 * 64 + 32]);
        (0..n).min_by_key(|&k| (i32::from(luma_of(k)) - y).abs()).expect("a picture")
    };
    (0..n).map(picture).collect()
}

/// #5320: an MP4 that leaves out the composition offsets of its B-frames has only decode times. Its
/// pictures were shown, and exported, in the order they are stored in: a few forward, one back.
#[test]
fn b_frames_without_composition_offsets_play_in_order() {
    let open = |bytes: Vec<u8>| Mp4Source::open("b.mp4", bytes.into()).expect("open");
    let n = 30;
    let in_order: Vec<usize> = (0..n).collect();
    assert_eq!(shown(&open(b_frame_mp4(n, true)), n), in_order);
    let bare = b_frame_mp4(n, false);
    let src = open(bare.clone());
    assert_eq!(shown(&src, n), in_order);
    assert_eq!(src.info().duration, Tick::from_rational(n as i64, 1, 25));
    // a file cut short keeps the order of the pictures it still has
    let last = src.file.tracks[0].samples[19];
    let cut = open(bare[..(last.offset + u64::from(last.size)) as usize].to_vec());
    let pictures = shown(&cut, n);
    assert!(pictures.windows(2).all(|p| p[0] <= p[1]), "{pictures:?}");
    assert_eq!(pictures[..16], in_order[..16]);
}

/// Samples of no duration give two pictures the same time, and say as little about their order as
/// times that only go up: one of the two is passed over, and the rest play in order.
#[test]
fn b_frames_without_composition_offsets_play_in_order_past_samples_of_no_duration() {
    let n = 30;
    for instant in [&[7][..], &[0, 12], &[4, 5]] {
        let src = Mp4Source::open("b.mp4", b_frame_cut(n, false, 0, instant, None).into()).expect("open");
        let pictures = &shown(&src, n)[..n - instant.len()];
        assert!(pictures.windows(2).all(|p| p[0] < p[1]), "{instant:?}: {pictures:?}");
        assert_eq!(pictures.last(), Some(&(n - 1)), "{instant:?}");
    }
}

/// A stream copy cut from the middle of a movie (`ffmpeg -ss … -c copy`) starts at the keyframe
/// before the cut, and its edit list hides the pictures up to it.
#[test]
fn b_frames_without_composition_offsets_play_in_order_from_the_start_of_the_edit() {
    let (n, start) = (30, 5);
    let src = Mp4Source::open("cut.mp4", b_frame_cut(n, false, 0, &[], Some(start as i64)).into()).expect("open");
    assert_eq!(src.file.tracks[0].edit_offset, -(start as i64));
    assert_eq!(shown(&src, n)[..n - start], (start..n).collect::<Vec<_>>());
    assert_eq!(src.info().duration, Tick::from_rational((n - start) as i64, 1, 25));
}

/// The first picture of such a cut need not be an IDR one: the order counts then start anywhere.
#[test]
fn b_frames_without_composition_offsets_are_in_order_when_the_first_picture_is_no_idr() {
    let order = |offsets, from| {
        let src = Mp4Source::open("cut.mp4", b_frame_cut(40, offsets, from, &[], None).into()).expect("open");
        let mut order: Vec<usize> = (0..40 - from).collect();
        order.sort_by_key(|&i| src.file.tracks[0].samples[i].pts);
        order
    };
    for from in 1..12 {
        assert_eq!(order(false, from), order(true, from), "cut before stored picture {from}");
    }
}

/// Where reads go through a cache (the web), the pictures of a file longer than it can't all be read in one open:
/// it opens with the pictures in stored order, instead of being fetched over and over.
#[test]
fn a_file_too_long_for_the_read_cache_is_not_read_for_its_picture_order() {
    use filmcraft_media::reader::{ByteReader, MemReader};
    use std::sync::atomic::{AtomicU64, Ordering};
    struct Farthest(MemReader, AtomicU64);
    impl ByteReader for Farthest {
        fn len(&self) -> u64 {
            self.0.len()
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            self.1.fetch_max(offset, Ordering::Relaxed);
            self.0.read_at(offset, buf)
        }
    }
    let n = REORDER_PROBE + 20;
    let reader = std::sync::Arc::new(Farthest(MemReader(b_frame_cut(n, false, 0, &[], None).into()), AtomicU64::new(0)));
    let bytes = crate::Src(reader.clone());
    let mut track = filmcraft_isobmff::open(&bytes).unwrap().tracks.remove(0);
    let times = |t: &filmcraft_isobmff::Track| t.samples.iter().map(|s| s.pts).collect::<Vec<_>>();
    let (stored, last) = (times(&track), track.samples[n - 1]);
    let stretch = last.offset + u64::from(last.size) - track.samples[0].offset;
    reader.1.store(0, Ordering::Relaxed);
    assert!(!order_pictures(&mut track, n, &bytes, stretch - 1).unwrap());
    assert!(times(&track) == stored && reader.1.load(Ordering::Relaxed) < last.offset);
    assert!(order_pictures(&mut track, n, &bytes, stretch).unwrap());
    assert_ne!(times(&track), stored);
}

/// The picture order is read from every sample: while one is still being fetched the open fails, to
/// be tried again, instead of keeping the stored order for as long as the clip is open.
#[test]
fn picture_order_waits_for_a_sample_being_fetched() {
    use filmcraft_media::{pending, reader::ByteReader};
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Fetching(Vec<u8>, u64, AtomicBool);
    impl ByteReader for Fetching {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            if offset == self.1 && !self.2.swap(true, Ordering::Relaxed) {
                return Err(pending::would_block());
            }
            buf.copy_from_slice(&self.0[offset as usize..][..buf.len()]);
            Ok(())
        }
    }
    let bytes = b_frame_mp4(30, false);
    let at = Mp4Source::open("b.mp4", bytes.clone().into()).expect("open").file.tracks[0].samples[10].offset;
    let reader = std::sync::Arc::new(Fetching(bytes, at, AtomicBool::new(false)));
    let _ = pending::take();
    assert!(Mp4Source::open_reader("b.mp4", reader.clone()).is_err());
    assert!(pending::take());
    assert_eq!(shown(&Mp4Source::open_reader("b.mp4", reader).expect("open"), 30), (0..30).collect::<Vec<_>>());
}
