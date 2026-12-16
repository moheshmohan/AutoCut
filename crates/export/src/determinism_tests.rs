//! An export depends only on the project and the settings: the same file on every machine, however
//! many cores render it and however the work is cut into steps.

use super::*;
use crate::tests::project;

/// An MP4 or MOV export writes the creation time its settings give into the movie and its tracks
/// (for example the shoot day; exports used to say 0, unknown), and the track titles they give;
/// without a time the file says unknown, so it depends only on the project and the settings
/// (craft-libs 82521b9c1 and c5a90f3d6).
#[test]
fn an_export_carries_the_creation_time_and_track_titles_it_is_given() {
    let (p, seq, m) = project();
    let day = 1_797_379_200; // 2026-12-16 00:00 UTC
    for (format, ext) in [(Format::H264, "mp4"), (Format::ProRes, "mov")] {
        let metadata =
            ExportMetadata { creation_time: Some(day), video_track_title: "Picture".into(), audio_track_title: " Dialogue ".into(), ..Default::default() };
        let set = ExportSettings { format, path: tmp(&format!("ctime-set.{ext}")), metadata, ..Default::default() };
        export(&p, seq, &set, &m, &Progress::default()).unwrap();
        let f = filmcraft_isobmff::open(std::fs::read(&set.path).unwrap().as_slice()).unwrap();
        assert_eq!(f.creation_time, Some(day as u64 + filmcraft_isobmff::SECONDS_FROM_1904_TO_1970), "{}", format.label());
        let titles: Vec<_> = f.tracks.iter().map(|t| (t.kind, t.name.as_deref())).collect();
        assert!(titles.contains(&(filmcraft_isobmff::TrackKind::Video, Some("Picture"))), "{}: {titles:?}", format.label());
        assert!(titles.contains(&(filmcraft_isobmff::TrackKind::Audio, Some("Dialogue"))), "{}: {titles:?}", format.label());
    }
    let plain = ExportSettings { format: Format::H264, path: tmp("ctime-none.mp4"), ..Default::default() };
    export(&p, seq, &plain, &m, &Progress::default()).unwrap();
    let f = filmcraft_isobmff::open(std::fs::read(&plain.path).unwrap().as_slice()).unwrap();
    assert_eq!(f.creation_time, None, "no time asked for, none written");
    assert!(f.tracks.iter().all(|t| t.name.is_none()), "no titles unless asked");
    // before 1904 there is no time to write: unknown
    assert_eq!(ExportMetadata { creation_time: Some(-3_000_000_000), ..Default::default() }.mp4_creation_time(), None);
}

fn tmp(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("fc-export-det-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name).to_string_lossy().to_string()
}

/// Export on a machine with `threads` cores: `export` renders one frame per core of the pool it
/// runs in.
fn export_with_cores(threads: usize, settings: &ExportSettings) -> Vec<u8> {
    let (p, seq, m) = project();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
    pool.install(|| export(&p, seq, settings, &m, &Progress::default())).unwrap();
    std::fs::read(&settings.path).unwrap()
}

/// Export a step at a time with `batch` frames per step (the web app uses 1).
fn export_stepped(batch: i64, settings: &ExportSettings) -> Vec<u8> {
    let (p, seq, m) = project();
    let prog = Progress::default();
    let mut ex = Exporter::new(p, seq, settings, &prog).unwrap();
    ex.set_batch(batch);
    while !matches!(ex.step(&m, &prog).unwrap(), Step::Done(_)) {}
    std::fs::read(&settings.path).unwrap()
}

#[test]
fn same_file_whatever_the_core_count() {
    // 24 frames: one full interleave group and a partial one
    for (format, ext) in [(Format::ProRes, "mov"), (Format::H264, "mp4"), (Format::Mjpeg, "mov"), (Format::Uncompressed, "mov")] {
        let settings = |name: &str| ExportSettings { format, path: tmp(&format!("{name}.{ext}")), ..Default::default() };
        let reference = export_with_cores(2, &settings(&format!("{}-2", format.id())));
        for threads in [3, 5, 16] {
            let other = export_with_cores(threads, &settings(&format!("{}-{threads}", format.id())));
            assert!(reference == other, "{}: {threads} cores give a different file than 2 cores", format.label());
        }
        for batch in [1, 7] {
            let other = export_stepped(batch, &settings(&format!("{}-b{batch}", format.id())));
            assert!(reference == other, "{}: {batch} frame(s) per step give a different file", format.label());
        }
    }
}

#[test]
fn an_export_adds_up_the_wall_time_of_its_stages() {
    let before: Vec<(Stage, u64)> = stage_times();
    let s = ExportSettings { format: Format::H264, path: tmp("stages.mp4"), ..Default::default() };
    let (p, seq, m) = project();
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let after = stage_times();
    let grew = |stage: Stage| {
        let at = |v: &[(Stage, u64)]| v.iter().find(|(s, _)| *s == stage).map_or(0, |(_, ns)| *ns);
        at(&after) > at(&before)
    };
    // other tests export in parallel, so the counters can only be checked for growth
    for stage in [Stage::Setup, Stage::Render, Stage::Encode, Stage::Convert, Stage::Audio, Stage::Mux, Stage::Finish] {
        assert!(grew(stage), "{} did not grow", stage.name());
    }
    assert_eq!(Stage::ALL.len(), after.len(), "one counter per stage");
}

/// Slice NAL units (types 1 and 5) in a length-prefixed (4-byte) H.264 sample.
fn slices_in(sample: &[u8]) -> usize {
    let (mut n, mut i) = (0, 0);
    while i + 4 <= sample.len() {
        let len = u32::from_be_bytes([sample[i], sample[i + 1], sample[i + 2], sample[i + 3]]) as usize;
        if let Some(&h) = sample.get(i + 4)
            && matches!(h & 0x1f, 1 | 5)
        {
            n += 1;
        }
        i += 4 + len;
    }
    n
}

/// `first_mb_in_slice` of a slice NAL unit: the first Exp-Golomb code after the one-byte header.
fn first_mb_of(nal: &[u8]) -> Option<u32> {
    let mut zeros = 0;
    let mut bits = nal.get(1..)?.iter().flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1));
    while bits.next()? == 0 {
        zeros += 1;
        if zeros > 31 {
            return None;
        }
    }
    let mut v = 1u32;
    for _ in 0..zeros {
        v = (v << 1) | u32::from(bits.next()?);
    }
    Some(v - 1)
}

/// The `first_mb_in_slice` of every slice in a length-prefixed H.264 sample.
fn slice_starts(sample: &[u8]) -> Vec<u32> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= sample.len() {
        let len = u32::from_be_bytes([sample[i], sample[i + 1], sample[i + 2], sample[i + 3]]) as usize;
        if let Some(nal) = sample.get(i + 4..(i + 4 + len).min(sample.len()))
            && nal.first().is_some_and(|h| matches!(h & 0x1f, 1 | 5))
        {
            out.extend(first_mb_of(nal));
        }
        i += 4 + len;
    }
    out
}

#[test]
fn h264_slices_never_exceed_what_hardware_decoders_keep() {
    // 1080p is under the cap and keeps one slice per four macroblock rows
    assert_eq!(h264_slices(1080), 17);
    for height in [1, 16, 1080, 2048, 2160, 4320, 8640, u32::MAX] {
        let n = h264_slices(height);
        assert!((1..=H264_MAX_SLICES).contains(&n), "{height} lines give {n} slices");
    }
    assert!(h264_slices(4320) >= h264_slices(2160), "a taller frame never gets fewer slices");
}

#[test]
fn a_2160_line_h264_export_has_at_most_32_slices_covering_the_picture() {
    // 2160 lines = 135 macroblock rows = 34 slices of four rows without the cap
    let path = tmp("uhd-height.mp4");
    let s = ExportSettings { format: Format::H264, path: path.clone(), frame_size: Some((64, 2160)), include_audio: false, ..Default::default() };
    let (p, seq, m) = project();
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let file = filmcraft_isobmff::open(bytes.as_slice()).unwrap();
    let vt = file.track_of_kind(filmcraft_isobmff::TrackKind::Video).unwrap();
    assert_eq!(file.tracks[vt].samples.len(), 24);
    for i in 0..file.tracks[vt].samples.len() {
        let sample = file.read_sample(bytes.as_slice(), vt, i).unwrap();
        let starts = slice_starts(&sample);
        assert!(starts.len() <= H264_MAX_SLICES, "picture {i}: {} slices", starts.len());
        assert_eq!(starts.first(), Some(&0), "picture {i}: the first slice starts at the top");
        assert!(starts.windows(2).all(|w| w[0] < w[1]), "picture {i}: slices start further down one after the other: {starts:?}");
        assert_eq!(slices_in(&sample), starts.len(), "picture {i}: every slice header parsed");
    }
}

#[test]
fn h264_slices_follow_the_frame_size_not_the_cores() {
    // 1024 lines = 64 macroblock rows: one slice per four rows on every machine, also on machines
    // with fewer than 16 cores (the encoder's default caps the slices at the core count)
    let path = tmp("tall.mp4");
    let s = ExportSettings { format: Format::H264, path: path.clone(), frame_size: Some((64, 1024)), include_audio: false, ..Default::default() };
    let (p, seq, m) = project();
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let file = filmcraft_isobmff::open(bytes.as_slice()).unwrap();
    let vt = file.track_of_kind(filmcraft_isobmff::TrackKind::Video).unwrap();
    assert_eq!(file.tracks[vt].samples.len(), 24);
    for i in 0..file.tracks[vt].samples.len() {
        let sample = file.read_sample(bytes.as_slice(), vt, i).unwrap();
        assert_eq!(slices_in(&sample), 16, "picture {i}");
    }
}

// ---------------------------------------------------------------------------------------------
// rendering the next batch while the current one is encoded (job.rs, "Overlapping render and encode")
// ---------------------------------------------------------------------------------------------

use filmcraft_media::SharedSource;
use filmcraft_render::SourceMap;
use std::sync::atomic::AtomicUsize;

fn pool(threads: usize) -> rayon::ThreadPool {
    rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap()
}

/// Step an export on a pool of `threads` cores with `batch` frames per step, rendering ahead or
/// not; returns the file and how many steps rendered ahead.
fn export_overlapped(threads: usize, batch: i64, overlap: bool, settings: &ExportSettings) -> (Vec<u8>, u64) {
    let (p, seq, m) = project();
    pool(threads).install(|| {
        let prog = Progress::default();
        let mut ex = Exporter::new(p, seq, settings, &prog).unwrap();
        ex.set_batch(batch);
        ex.set_overlap(overlap);
        while !matches!(ex.step(&m, &prog).unwrap(), Step::Done(_)) {}
        assert_eq!(prog.done.load(Ordering::Relaxed), prog.total.load(Ordering::Relaxed), "every frame is counted once");
        assert_eq!(ex.frames_ahead(), 0, "nothing is left rendered at the end");
        (std::fs::read(&settings.path).unwrap(), ex.overlapped_steps())
    })
}

#[test]
fn rendering_ahead_does_not_change_the_file() {
    for (format, ext) in [(Format::ProRes, "mov"), (Format::H264, "mp4"), (Format::Mjpeg, "mov"), (Format::Uncompressed, "mov")] {
        let settings = |name: &str| ExportSettings { format, path: tmp(&format!("{name}.{ext}")), ..Default::default() };
        let (reference, ahead) = export_overlapped(3, 7, false, &settings(&format!("ov-{}-off", format.id())));
        assert_eq!(ahead, 0, "{}: overlap is off", format.label());
        for (threads, batch) in [(2, 1), (3, 3), (5, 7), (16, 24)] {
            let (other, ahead) = export_overlapped(threads, batch, true, &settings(&format!("ov-{}-{threads}-{batch}", format.id())));
            // 24 frames in one batch (the last case) has nothing to render ahead; the others do
            assert_eq!(ahead > 0, batch < 24, "{}: {ahead} overlapped steps at batch {batch}", format.label());
            assert!(reference == other, "{}: rendering ahead ({threads} cores, {batch} per step) gives a different file", format.label());
        }
    }
}

#[test]
fn rendering_ahead_in_a_two_pass_export() {
    let settings = |name: &str| ExportSettings {
        format: Format::H264,
        path: tmp(name),
        bitrate_mode: BitrateMode::Vbr2Pass,
        bitrate_kbps: 2000,
        include_audio: false,
        ..Default::default()
    };
    let (reference, _) = export_overlapped(3, 5, false, &settings("2pass-off.mp4"));
    let (other, ahead) = export_overlapped(3, 5, true, &settings("2pass-on.mp4"));
    assert!(ahead > 0);
    assert!(reference == other, "two-pass: rendering ahead gives a different file");
    // the whole export, with audio, through `export`: both passes counted once
    let prog = Progress::default();
    let (p, seq, m) = project();
    pool(4).install(|| export(&p, seq, &ExportSettings { include_audio: true, ..settings("2pass-all.mp4") }, &m, &prog)).unwrap();
    assert_eq!(prog.total.load(Ordering::Relaxed), 48);
    assert_eq!(prog.done.load(Ordering::Relaxed), 48);
}

#[test]
fn hdr_with_audio_is_the_same_file_when_the_memory_budget_caps_the_batch() {
    use filmcraft_color::{ColorPipeline, WorkingSpace};
    for (format, ext) in [(Format::ProRes, "mov"), (Format::H264, "mp4")] {
        let run = |name: &str, batch: i64, overlap: bool, budget: Option<u64>| {
            let (p, seq, m) = project();
            let mut p = (*p).clone();
            p.sequence_mut(seq).unwrap().settings.color = ColorPipeline { working: WorkingSpace::Rec2100Pq, ..ColorPipeline::REC709 };
            let p = Arc::new(p);
            let s = ExportSettings { format, path: tmp(&format!("{name}.{ext}")), ..Default::default() };
            pool(3).install(|| {
                let prog = Progress::default();
                let mut ex = Exporter::new(p, seq, &s, &prog).unwrap();
                ex.set_batch(batch);
                ex.set_overlap(overlap);
                if let Some(b) = budget {
                    ex.set_budget(b);
                }
                let mut first_ahead = None;
                loop {
                    let step = ex.step(&m, &prog).unwrap();
                    first_ahead.get_or_insert(ex.frames_ahead());
                    if matches!(step, Step::Done(_)) {
                        break;
                    }
                }
                (std::fs::read(&s.path).unwrap(), first_ahead.unwrap_or(0))
            })
        };
        let (reference, _) = run(&format!("hdrcap-{}-ref", format.id()), 16, false, None);
        // 320 x 180 HDR frames are 691 200 bytes: a budget of six of them lets two batches of three be in
        // flight, so a batch of 16 is cut to 3 and the interleave cut at frame 16 falls in a prefetched batch
        let budget = 6 * frame_bytes_for_test();
        let (capped, ahead) = run(&format!("hdrcap-{}-3", format.id()), 16, true, Some(budget));
        assert_eq!(ahead, 3, "{}: the batch was not capped to 3", format.label());
        assert!(reference == capped, "{}: a capped HDR batch gives a different file", format.label());
        let (one, ahead) = run(&format!("hdrcap-{}-1", format.id()), 16, true, Some(1));
        assert_eq!(ahead, 1);
        assert!(reference == one, "{}: one-frame HDR batches give a different file", format.label());
        let (full, ahead) = run(&format!("hdrcap-{}-16", format.id()), 16, true, None);
        assert_eq!(ahead, 8, "{}: 24 frames in batches of 16 leave 8 ahead", format.label());
        assert!(reference == full, "{}: an uncapped HDR batch gives a different file", format.label());
    }
}

/// Bytes of one HDR frame of the test project (320 x 180, three f32 per pixel).
fn frame_bytes_for_test() -> u64 {
    320 * 180 * 12
}

/// A provider that answers like an asynchronous (web) reader whose bytes have not arrived yet for
/// the calls numbered in `loading` (marks pending, offers no source), and can be told to panic.
struct Flaky<'a> {
    inner: &'a SourceMap,
    calls: AtomicUsize,
    loading: std::ops::Range<usize>,
    panic_from: AtomicUsize,
}

impl<'a> Flaky<'a> {
    fn new(inner: &'a SourceMap, loading: std::ops::Range<usize>) -> Self {
        Self { inner, calls: AtomicUsize::new(0), loading, panic_from: AtomicUsize::new(usize::MAX) }
    }
}

impl SourceProvider for Flaky<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n >= self.panic_from.load(Ordering::SeqCst) {
            panic!("a source blew up (test)");
        }
        if self.loading.contains(&n) {
            filmcraft_media::pending::mark();
            return None;
        }
        self.inner.source(item)
    }
}

#[test]
fn a_batch_rendered_ahead_with_missing_media_is_never_encoded() {
    let settings = |name: &str| ExportSettings { format: Format::Mjpeg, path: tmp(name), include_audio: false, ..Default::default() };
    let (reference, _) = export_overlapped(3, 3, false, &settings("pending-ref.mov"));
    let (p, seq, m) = project();
    let flaky = Flaky::new(&m, 5..70);
    let s = settings("pending.mov");
    let pendings = pool(3).install(|| {
        let prog = Progress::default();
        let mut ex = Exporter::new(p, seq, &s, &prog).unwrap();
        ex.set_batch(3);
        let mut pendings = 0;
        for _ in 0..1000 {
            match ex.step(&flaky, &prog).unwrap() {
                Step::Done(_) => {
                    assert_eq!(prog.done.load(Ordering::Relaxed), 24);
                    return pendings;
                }
                Step::Pending => {
                    pendings += 1;
                    // the batch that was not complete is not kept for the next step
                    assert_eq!(ex.frames_ahead(), 0);
                }
                Step::Progress => {}
            }
        }
        panic!("the export did not finish");
    });
    assert!(pendings > 0, "the missing media was never noticed");
    // a frame drawn without its media would be black, not the red of the matte
    assert!(std::fs::read(&s.path).unwrap() == reference, "frames rendered without their media were encoded");
}

#[test]
fn cancelling_drops_the_batch_rendered_ahead() {
    let s = ExportSettings { format: Format::Mjpeg, path: tmp("cancel.mov"), ..Default::default() };
    let (p, seq, m) = project();
    pool(3).install(|| {
        let prog = Progress::default();
        let mut ex = Exporter::new(p, seq, &s, &prog).unwrap();
        ex.set_batch(4);
        assert!(matches!(ex.step(&m, &prog).unwrap(), Step::Progress));
        assert_eq!(ex.frames_ahead(), 4, "the second batch was rendered while the first was encoded");
        assert_eq!(prog.done.load(Ordering::Relaxed), 4);
        prog.cancel.store(true, Ordering::Relaxed);
        assert!(matches!(ex.step(&m, &prog), Err(ExportError::Cancelled)));
        assert_eq!(ex.frames_ahead(), 0);
        assert_eq!(prog.done.load(Ordering::Relaxed), 4, "nothing more was encoded");
    });
}

#[test]
fn a_panic_while_rendering_ahead_is_an_error() {
    let s = ExportSettings { format: Format::Mjpeg, path: tmp("panic.mov"), include_audio: false, ..Default::default() };
    let (p, seq, m) = project();
    let flaky = Flaky::new(&m, 0..0);
    pool(3).install(|| {
        let prog = Progress::default();
        let mut ex = Exporter::new(p, seq, &s, &prog).unwrap();
        ex.set_batch(4);
        assert!(matches!(ex.step(&flaky, &prog).unwrap(), Step::Progress));
        // the batch rendered ahead during the next step is the one that panics
        flaky.panic_from.store(flaky.calls.load(Ordering::SeqCst), Ordering::SeqCst);
        let r = ex.step(&flaky, &prog);
        assert!(matches!(r, Err(ExportError::Encode(_))), "{:?}", r.map(|_| ()));
    });
}

/// Remembers the name of every thread that asked for a source.
struct Watched<'a> {
    inner: &'a SourceMap,
    threads: std::sync::Mutex<std::collections::BTreeSet<String>>,
}

impl SourceProvider for Watched<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        let name = std::thread::current().name().unwrap_or("").to_string();
        self.threads.lock().unwrap().insert(name);
        self.inner.source(item)
    }
}

#[test]
fn frames_render_on_a_pool_of_the_exports_own() {
    // the encoding side's parallel work (colour conversion, audio mix) goes to the caller's pool;
    // frames rendered there too would keep its workers from it
    let settings = |name: &str| ExportSettings { format: Format::Mjpeg, path: tmp(name), include_audio: false, ..Default::default() };
    let (reference, _) = export_overlapped(3, 4, false, &settings("own-pool-ref.mov"));
    let (p, seq, m) = project();
    let watched = Watched { inner: &m, threads: Default::default() };
    let s = settings("own-pool.mov");
    pool(3).install(|| {
        let prog = Progress::default();
        let mut ex = Exporter::new(p, seq, &s, &prog).unwrap();
        ex.set_batch(4);
        while !matches!(ex.step(&watched, &prog).unwrap(), Step::Done(_)) {}
        assert!(ex.overlapped_steps() > 0);
    });
    let threads = watched.threads.into_inner().unwrap();
    assert!(!threads.is_empty());
    // (the thread decoding the batch after next asks for sources too, and renders nothing)
    assert!(threads.iter().all(|t| t.starts_with("filmcraft-export-render-") || t == "filmcraft-export-decode-ahead"), "frames rendered on {threads:?}");
    assert!(threads.iter().any(|t| t.starts_with("filmcraft-export-render-")), "frames rendered on {threads:?}");
    assert!(std::fs::read(&s.path).unwrap() == reference, "the render pool changed the file");
}

/// Decoding the batch after next while the next one renders (job.rs, "Decoding ahead") asks the
/// sources ahead of the render, and the file stays the same with it, without it, without overlap,
/// at any batch size and core count.
#[test]
fn decoding_ahead_does_not_change_the_file() {
    for (format, ext) in [(Format::ProRes, "mov"), (Format::H264, "mp4")] {
        let settings = |name: &str| ExportSettings { format, path: tmp(&format!("{name}.{ext}")), ..Default::default() };
        let (reference, _) = export_overlapped(3, 7, false, &settings(&format!("warm-{}-off", format.id())));
        for (threads, batch, warm) in [(2, 1, true), (3, 3, true), (3, 3, false), (5, 7, true), (16, 24, true)] {
            let (p, seq, m) = project();
            let watched = Watched { inner: &m, threads: Default::default() };
            let s = settings(&format!("warm-{}-{threads}-{batch}-{warm}", format.id()));
            pool(threads).install(|| {
                let prog = Progress::default();
                let mut ex = Exporter::new(p, seq, &s, &prog).unwrap();
                ex.set_batch(batch);
                ex.set_warm_ahead(warm);
                while !matches!(ex.step(&watched, &prog).unwrap(), Step::Done(_)) {}
                assert_eq!(prog.done.load(Ordering::Relaxed), prog.total.load(Ordering::Relaxed));
            });
            let names = watched.threads.into_inner().unwrap();
            // 24 frames: batches after the next one exist unless a batch holds (nearly) all of them
            let ahead = names.contains("filmcraft-export-decode-ahead");
            assert_eq!(ahead, warm && batch * 2 < 24, "{}: {threads} cores, {batch} per step: decoded ahead on {names:?}", format.label());
            assert!(
                std::fs::read(&s.path).unwrap() == reference,
                "{}: decoding ahead ({threads} cores, {batch} per step) gives a different file",
                format.label()
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// encoders that take Y'CbCr (VideoEncoder::takes_yuv420): frames converted on the render threads
// ---------------------------------------------------------------------------------------------

/// An encoder for exports whose path names it: each packet is a digest of the Y'CbCr planes it was
/// given (converted on the render threads with `takes`, by itself from the RGBA without), so two
/// files are the same exactly when every frame's planes are.
struct PlanesProbe {
    takes: bool,
    rate: FrameRate,
    planes: (Vec<u8>, Vec<u8>, Vec<u8>),
}

fn digest(parts: [&[u8]; 3]) -> Vec<u8> {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut out = Vec::new();
    for p in parts {
        for b in p {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
        out.extend_from_slice(&h.to_be_bytes());
        out.extend_from_slice(&(p.len() as u64).to_be_bytes());
    }
    out
}

impl VideoEncoder for PlanesProbe {
    fn sample_entry(&self) -> filmcraft_isobmff::SampleEntry {
        filmcraft_isobmff::SampleEntry::avc(filmcraft_isobmff::AvcConfig::new(vec![vec![0x67, 0x64, 0, 0x1f]], vec![vec![0x68, 0xee]], 4), 320, 180)
    }
    fn timescale(&self) -> u32 {
        self.rate.num as u32
    }
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        assert!(!self.takes, "the RGBA path is not used once the encoder takes Y'CbCr");
        let (y, u, v) = &mut self.planes;
        rgba_to_yuv420_8(f.rgba, f.width as usize, f.height as usize, y, u, v);
        Ok(vec![EncodedPacket { data: digest([y, u, v]), key: true, duration: self.rate.den as u32, composition_offset: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }
    fn takes_yuv420(&self) -> bool {
        self.takes
    }
    fn encode_yuv420(&mut self, f: &EncoderFrame, y: &[u8], u: &[u8], v: &[u8]) -> Result<Vec<EncodedPacket>> {
        assert!(self.takes && f.rgba.is_empty());
        Ok(vec![EncodedPacket { data: digest([y, u, v]), key: true, duration: self.rate.den as u32, composition_offset: 0 }])
    }
}

fn planes_probe(format: Format, _w: u32, _h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    let takes = match s.path.as_str() {
        p if format == Format::H264 && p.contains("planes-probe-render") => true,
        p if format == Format::H264 && p.contains("planes-probe-encode") => false,
        _ => return None,
    };
    Some(Ok(Box::new(PlanesProbe { takes, rate, planes: Default::default() })))
}

/// An encoder that takes Y'CbCr gets, from the render threads, the planes it would have made from
/// the RGBA itself: the same file with every core count, step size and overlap.
#[test]
fn frames_converted_on_the_render_threads_are_the_ones_the_encoder_converted() {
    register_encoder(planes_probe);
    let settings = |name: &str| ExportSettings { format: Format::H264, path: tmp(&format!("{name}.mp4")), ..Default::default() };
    let (reference, _) = export_overlapped(3, 5, false, &settings("planes-probe-encode-ref"));
    for (threads, batch, overlap) in [(2, 1, true), (3, 5, true), (3, 5, false), (5, 7, true), (16, 24, true)] {
        let name = format!("planes-probe-render-{threads}-{batch}-{overlap}");
        let (file, _) = export_overlapped(threads, batch, overlap, &settings(&name));
        assert!(file == reference, "{threads} cores, {batch} per step, overlap {overlap}: the planes differ");
    }
}

// ------------------------------------------------------------------ max_threads

/// A provider that notes how many threads the pool it is asked on has, and which threads ask.
struct Noting<'a> {
    inner: &'a SourceMap,
    most: AtomicUsize,
    threads: std::sync::Mutex<std::collections::HashSet<std::thread::ThreadId>>,
}

impl<'a> Noting<'a> {
    fn new(inner: &'a SourceMap) -> Self {
        Self { inner, most: AtomicUsize::new(0), threads: Default::default() }
    }
}

impl SourceProvider for Noting<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        // an uncapped export also decodes ahead on a thread of its own, outside every pool
        if std::thread::current().name() == Some("filmcraft-export-decode-ahead") {
            return self.inner.source(item);
        }
        self.most.fetch_max(rayon::current_num_threads(), Ordering::SeqCst);
        self.threads.lock().unwrap().insert(std::thread::current().id());
        self.inner.source(item)
    }
}

/// Export the test project from a pool of `outer` threads with `max_threads` set, and report the
/// biggest pool a frame was asked on and how many different threads asked.
fn threads_used(outer: usize, max_threads: u32, name: &str) -> (usize, usize) {
    let (p, seq, m) = project();
    let noting = Noting::new(&m);
    let settings = ExportSettings { format: Format::Mjpeg, path: tmp(name), include_audio: false, max_threads, ..Default::default() };
    pool(outer).install(|| export(&p, seq, &settings, &noting, &Progress::default())).unwrap();
    (noting.most.load(Ordering::SeqCst), noting.threads.lock().unwrap().len())
}

#[test]
fn max_threads_caps_the_threads_an_export_runs_on() {
    // uncapped, it renders on the pool it is called in
    let (most, threads) = threads_used(8, 0, "cap-0.mov");
    assert_eq!(most, 8);
    assert!(threads > 3, "{threads} threads asked for frames: the uncapped export should have used several");
    // capped, on a pool of that size
    for cap in [1u32, 3] {
        let (most, threads) = threads_used(8, cap, &format!("cap-{cap}.mov"));
        assert_eq!(most, cap as usize, "cap {cap}");
        assert!(threads <= cap as usize, "cap {cap}: {threads} threads asked for frames");
    }
}

#[test]
fn max_threads_never_adds_threads() {
    // a cap at or above the pool the export is called in changes nothing
    assert_eq!(threads_used(4, 4, "cap-same.mov").0, 4);
    assert_eq!(threads_used(4, 100, "cap-large.mov").0, 4);
}

#[test]
fn max_threads_does_not_change_the_file() {
    for (format, ext) in [(Format::ProRes, "mov"), (Format::H264, "mp4"), (Format::Mjpeg, "mov")] {
        let settings = |name: &str, max_threads: u32| ExportSettings { format, path: tmp(&format!("{name}.{ext}")), max_threads, ..Default::default() };
        let reference = export_with_cores(5, &settings(&format!("{}-uncapped", format.id()), 0));
        for cap in [1u32, 3] {
            let capped = export_with_cores(5, &settings(&format!("{}-cap{cap}", format.id()), cap));
            assert!(reference == capped, "{}: a cap of {cap} thread(s) gives a different file", format.label());
        }
    }
}

// ------------------------------------------------------------------ background jobs (AV191)

#[test]
fn own_threads_are_a_pool_of_their_own() {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let (n, name) = on_own_threads(0, || (rayon::current_num_threads(), std::thread::current().name().map(str::to_owned)));
    assert_eq!(n, cores, "one thread per core unless asked");
    assert!(name.as_deref().is_some_and(|n| n.starts_with("filmcraft-export-")), "{name:?}");
    assert_eq!(on_own_threads(2, rayon::current_num_threads), 2.min(cores));
    assert_eq!(on_own_threads(u32::MAX, rayon::current_num_threads), cores, "never more threads than cores");
}

/// Two background jobs at once (an export and Render Previews) split the cores: each made a pool of
/// one thread per core, so together they ran twice as many threads as there are cores.
#[test]
fn background_jobs_share_one_pool() {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    // a pool per job would run every job on a thread never seen before
    let threads: std::collections::HashSet<_> = (0..=cores).map(|_| on_own_threads(0, || std::thread::current().id())).collect();
    assert!(threads.len() <= cores, "{} threads for {} jobs on {cores} cores", threads.len(), cores + 1);
    let together = std::thread::scope(|s| {
        let jobs: Vec<_> = (0..2).map(|_| s.spawn(|| on_own_threads(0, rayon::current_num_threads))).collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).collect::<Vec<_>>()
    });
    assert_eq!(together, vec![cores, cores], "both jobs on the same pool of one thread per core");
}

/// A shared pool that could not be made (no threads to be had) was remembered as none for good, so
/// every later background job rendered on the global pool beside the monitors.
#[test]
fn a_shared_pool_that_could_not_be_made_is_tried_again() {
    let slot = std::sync::Mutex::new(None);
    assert_eq!(crate::background::made_once(&slot, || None::<u32>), None);
    assert_eq!(crate::background::made_once(&slot, || Some(7)).as_deref(), Some(&7), "tried again");
    assert_eq!(crate::background::made_once(&slot, || Some(8)).as_deref(), Some(&7), "made once it worked");
}

/// Threads that ran the background hook, with their names (every test of this binary registers the
/// same hook: a second registration replaces the first).
static STARTED: std::sync::Mutex<Vec<(std::thread::ThreadId, String)>> = std::sync::Mutex::new(Vec::new());

fn note_background_start() {
    let t = std::thread::current();
    STARTED.lock().unwrap().push((t.id(), t.name().unwrap_or("").to_string()));
}

fn ran_the_hook(id: std::thread::ThreadId) -> bool {
    STARTED.lock().unwrap().iter().any(|(t, _)| *t == id)
}

#[test]
fn own_threads_run_the_background_hook_as_they_start() {
    // a capped job makes its pool now, after the hook is in; the shared pool may have been made by
    // another test before it
    if std::thread::available_parallelism().map_or(1, |n| n.get()) < 2 {
        return;
    }
    crate::register_background_thread_start(note_background_start);
    let workers: std::collections::HashSet<_> = on_own_threads(1, || (0..64).into_par_iter().map(|_| std::thread::current().id()).collect());
    assert!(!workers.is_empty() && workers.iter().all(|w| ran_the_hook(*w)), "every thread of the pool ran the hook");
    assert!(!ran_the_hook(std::thread::current().id()), "the calling thread keeps its priority");
}

/// Remembers every thread that asked for a source: its id and name.
struct Asking<'a> {
    inner: &'a SourceMap,
    threads: std::sync::Mutex<std::collections::HashMap<std::thread::ThreadId, String>>,
}

impl SourceProvider for Asking<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        let t = std::thread::current();
        self.threads.lock().unwrap().insert(t.id(), t.name().unwrap_or("").to_string());
        self.inner.source(item)
    }
}

/// An export run as a background job keeps AutoCut's render pool, decode-ahead thread and
/// encoding side: its frames render on the export's own pool, every thread of the job (the
/// background pool's, the render pool's, the decode-ahead thread) runs the background hook, and
/// the file is the one an export from a plain thread writes, whose threads do not run it.
#[test]
fn a_background_export_keeps_its_render_pool_and_lowers_all_its_threads() {
    crate::register_background_thread_start(note_background_start);
    let (p, seq, m) = project();
    let settings = |name: &str| ExportSettings { format: Format::H264, path: tmp(name), include_audio: true, ..Default::default() };
    let run = |background: bool, s: &ExportSettings| {
        let asking = Asking { inner: &m, threads: Default::default() };
        // from a thread of its own, as the engine runs a job
        std::thread::scope(|t| {
            t.spawn(|| {
                let export = || export(&p, seq, s, &asking, &Progress::default());
                if background { on_own_threads(0, export) } else { export() }
            })
            .join()
            .unwrap()
        })
        .unwrap();
        asking.threads.into_inner().unwrap()
    };
    let plain = settings("bg-plain.mp4");
    let asked = run(false, &plain);
    assert!(asked.values().any(|n| n.starts_with("filmcraft-export-render-")), "frames rendered on {asked:?}");
    assert!(asked.keys().all(|t| !ran_the_hook(*t)), "an export from a plain thread ran the hook on {asked:?}");
    let job = settings("bg-job.mp4");
    let asked = run(true, &job);
    assert!(asked.values().any(|n| n.starts_with("filmcraft-export-render-")), "frames rendered on {asked:?}");
    assert!(asked.keys().all(|t| ran_the_hook(*t)), "a thread of the job kept its priority: {asked:?}");
    assert!(std::fs::read(&job.path).unwrap() == std::fs::read(&plain.path).unwrap(), "the background pool changed the file");
}

/// A job capped below the cores keeps to its cap on its own pool (no render pool, no decode-ahead
/// thread), and gives the same file.
#[test]
fn a_capped_background_export_keeps_to_its_cap() {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    if cores < 3 {
        return;
    }
    let (p, seq, m) = project();
    let noting = Noting::new(&m);
    let settings = ExportSettings { format: Format::Mjpeg, path: tmp("bg-capped.mov"), include_audio: false, max_threads: 2, ..Default::default() };
    on_own_threads(settings.max_threads, || export(&p, seq, &settings, &noting, &Progress::default())).unwrap();
    assert_eq!(noting.most.load(Ordering::SeqCst), 2);
    assert!(noting.threads.lock().unwrap().len() <= 2, "{} threads asked for frames", noting.threads.lock().unwrap().len());
    let uncapped = ExportSettings { max_threads: 0, path: tmp("bg-uncapped.mov"), ..settings.clone() };
    on_own_threads(0, || export(&p, seq, &uncapped, &m, &Progress::default())).unwrap();
    assert!(std::fs::read(&settings.path).unwrap() == std::fs::read(&uncapped.path).unwrap(), "the cap changed the file");
}

#[test]
fn max_threads_is_a_setting_of_the_json_interface() {
    let s: ExportSettings = serde_json::from_str(r#"{"format":"mjpeg","maxThreads":2}"#).unwrap();
    assert_eq!(s.max_threads, 2);
    assert_eq!(ExportSettings::default().max_threads, 0, "all cores unless asked");
    assert_eq!(serde_json::to_value(&s).unwrap()["maxThreads"], serde_json::json!(2));
}

// ---------------------------------------------------------------------------------------------
// MP4 fast start: progress and Stop (job.rs `finish_faststart`, upstream craft-libs 96c232d46a)
// ---------------------------------------------------------------------------------------------

/// Memory that notes the job's progress at every write while the fast-start move runs (its status
/// says so), and presses Stop after `stop_after` of those writes.
struct MoveWatch<'a> {
    inner: std::io::Cursor<Vec<u8>>,
    progress: &'a Progress,
    seen: Vec<(u64, u64, String)>,
    stop_after: Option<usize>,
}

impl std::io::Write for MoveWatch<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let status = self.progress.status.lock().unwrap().clone();
        if status.starts_with("Fast start") {
            self.seen.push((self.progress.done.load(Ordering::Relaxed), self.progress.total.load(Ordering::Relaxed), status));
            if self.stop_after.is_some_and(|n| self.seen.len() >= n) {
                self.progress.cancel.store(true, Ordering::Relaxed);
            }
        }
        self.inner.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl std::io::Read for MoveWatch<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl std::io::Seek for MoveWatch<'_> {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(pos)
    }
}

/// An MP4 writer over `w` holding a little over 3 MiB of PCM, ready to finish.
fn big_mp4<W: std::io::Read + std::io::Write + std::io::Seek>(w: W) -> filmcraft_isobmff::Mp4Writer<W> {
    use filmcraft_isobmff::{Brand, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions};
    let mut m = Mp4Writer::new(w, WriterOptions::new(Brand::Mp4)).unwrap();
    let pcm = PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 2, sample_rate: 48_000.0 };
    let t = m.add_track(TrackConfig::new(SampleEntry::pcm(pcm), 48_000)).unwrap();
    for i in 0..50u32 {
        let data: Vec<u8> = (0..64 * 1024u32).map(|b| (b.wrapping_mul(7) ^ i) as u8).collect();
        m.write_sample(t, WriteSample { data: &data, duration: 0, composition_offset: 0, is_sync: true }).unwrap();
    }
    m
}

/// A Progress at the end of the frames of an export of `frames`.
fn at_the_end(frames: u64) -> Progress {
    let p = Progress::default();
    p.total.store(frames, Ordering::Relaxed);
    p.done.store(frames, Ordering::Relaxed);
    p
}

/// While the media moves, the job's bar crosses a share of its own (`total` grows by a twentieth of
/// the frames, `done` rises through it) and the status counts up to 100 %; afterwards the counts are
/// the frames again. The file is the one the muxer writes without a reporter.
#[test]
fn fast_start_reports_progress_and_writes_the_same_file() {
    let plain = big_mp4(std::io::Cursor::new(Vec::new())).finish_faststart().unwrap().into_inner();
    let settings = ExportSettings { format: Format::H264, path: tmp("faststart-progress.mp4"), ..Default::default() };
    let prog = at_the_end(2000);
    let w = MoveWatch { inner: std::io::Cursor::new(Vec::new()), progress: &prog, seen: Vec::new(), stop_after: None };
    let w = crate::job::finish_faststart(big_mp4(w), &settings, &prog).unwrap();
    assert!(w.inner.get_ref() == &plain, "the progress changes nothing in the file");
    let seen = &w.seen;
    assert!(seen.len() >= 4, "{seen:?}");
    assert!(seen.iter().all(|(_, total, _)| *total == 2100), "the share is a twentieth of the frames: {seen:?}");
    assert!(seen.windows(2).all(|w| w[1].0 >= w[0].0) && seen.iter().all(|(done, _, _)| (2000..=2100).contains(done)), "{seen:?}");
    assert!(seen.last().unwrap().0 > seen.first().unwrap().0, "{seen:?}");
    assert!(seen.iter().any(|(_, _, s)| s.contains("(0%)")) && seen.iter().any(|(_, _, s)| s.contains("(100%)")), "{seen:?}");
    assert_eq!((prog.done.load(Ordering::Relaxed), prog.total.load(Ordering::Relaxed)), (2000, 2000), "the frame counts again");
    assert!(!prog.cancel.load(Ordering::Relaxed));
}

/// Stop during the move: the export is cancelled before the rest of the media moves, the progress
/// is the frames' again; a part of a batch leaves the progress alone but stops all the same.
#[test]
fn fast_start_stops_with_the_job() {
    let settings = ExportSettings { format: Format::H264, path: tmp("faststart-stop.mp4"), ..Default::default() };
    let prog = at_the_end(48);
    let w = MoveWatch { inner: std::io::Cursor::new(Vec::new()), progress: &prog, seen: Vec::new(), stop_after: Some(2) };
    let r = crate::job::finish_faststart(big_mp4(w), &settings, &prog);
    assert!(matches!(r, Err(ExportError::Cancelled)), "{:?}", r.err());
    assert_eq!((prog.done.load(Ordering::Relaxed), prog.total.load(Ordering::Relaxed)), (48, 48));

    let batch = ExportSettings { part_of_batch: true, ..settings.clone() };
    let prog = at_the_end(48);
    prog.set_status("Rendering previews");
    let r = crate::job::finish_faststart(big_mp4(std::io::Cursor::new(Vec::new())), &batch, &prog).unwrap().into_inner();
    assert!(filmcraft_isobmff::open(r.as_slice()).is_ok());
    assert_eq!(*prog.status.lock().unwrap(), "Rendering previews", "the caller owns the status");
    assert_eq!((prog.done.load(Ordering::Relaxed), prog.total.load(Ordering::Relaxed)), (48, 48));
    prog.cancel.store(true, Ordering::Relaxed);
    let r = crate::job::finish_faststart(big_mp4(std::io::Cursor::new(Vec::new())), &batch, &prog);
    assert!(matches!(r, Err(ExportError::Cancelled)), "{:?}", r.err());
}

/// A stopped export leaves nothing half-written under its name: an MP4 stopped once its file was
/// begun is gone; a file the caller reserved is emptied; output for a sink never reached the disk.
#[test]
fn a_stopped_export_leaves_no_half_written_file() {
    let s = ExportSettings { format: Format::H264, path: tmp("stopped.mp4"), ..Default::default() };
    let _ = std::fs::remove_file(&s.path);
    let (p, seq, m) = project();
    pool(2).install(|| {
        let prog = Progress::default();
        let mut ex = Exporter::new(p, seq, &s, &prog).unwrap();
        ex.set_batch(4);
        // past the first interleave group (16 frames): the file is begun
        while prog.done.load(Ordering::Relaxed) < 20 {
            assert!(matches!(ex.step(&m, &prog).unwrap(), Step::Progress));
        }
        assert!(std::path::Path::new(&s.path).is_file(), "the file was begun");
        prog.cancel.store(true, Ordering::Relaxed);
        assert!(matches!(ex.step(&m, &prog), Err(ExportError::Cancelled)));
    });
    assert!(!std::path::Path::new(&s.path).exists(), "the half-written file is gone");

    let reserved = tmp("stopped-reserved.mp4");
    std::fs::write(&reserved, b"half a file").unwrap();
    let file = std::fs::OpenOptions::new().read(true).write(true).open(&reserved).unwrap();
    crate::job::discard_output(&ExportSettings { path: reserved.clone(), output_file: Some(Arc::new(file)), ..Default::default() });
    assert_eq!(std::fs::metadata(&reserved).unwrap().len(), 0, "the reservation stays, empty");

    let other = tmp("stopped-sink.mp4");
    std::fs::write(&other, b"not ours").unwrap();
    let sink = OutputSink(Arc::new(|_: &str, _: Vec<u8>| Ok::<(), std::io::Error>(())));
    crate::job::discard_output(&ExportSettings { path: other.clone(), sink: Some(sink), ..Default::default() });
    assert_eq!(std::fs::read(&other).unwrap(), b"not ours", "in-memory output touches no file");
}
