//! Decoding speed of this machine's hardware decoder against our software decoder, for the video
//! track of an MP4:
//!
//! ```text
//! cargo run --release -p filmcraft-platform --example hwdecode_bench -- clip.mp4 [runs]
//! ```
//!
//! Each run measures both, taking turns: the whole stream in order, single frames at random times
//! (each decoded from its sync sample, as a seek does) and sync samples alone (scrubbing over key
//! frames). It prints wall-clock time and this process's CPU time. macOS decodes in a process of
//! its own, whose CPU time is not in here: watch `VTDecoderXPCService` for it.

#[cfg(unix)]
fn main() {
    if let Err(e) = bench::run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

#[cfg(not(unix))]
fn main() {
    eprintln!("the process CPU clock is read on Unix only");
}

#[cfg(unix)]
mod bench {
    use std::time::Instant;

    use filmcraft_codecs::VideoDecoder;
    use filmcraft_isobmff::{SampleEntry, TrackKind};

    type Error = Box<dyn std::error::Error>;

    /// Random and key-frame seeks measured a run.
    const SEEKS: usize = 24;

    struct Clip {
        entry: SampleEntry,
        samples: Vec<(Vec<u8>, i64)>,
        syncs: Vec<usize>,
    }

    fn read(path: &str) -> Result<Clip, Error> {
        let bytes = std::fs::read(path)?;
        let file = filmcraft_isobmff::open(bytes.clone())?;
        let t = file.track_of_kind(TrackKind::Video).ok_or("no video track")?;
        let track = file.tracks.get(t).ok_or("no video track")?;
        let entry = track.entries.first().ok_or("no sample entry")?.clone();
        let samples: Result<Vec<_>, _> = track.samples.iter().enumerate().map(|(i, s)| file.read_sample(&bytes, t, i).map(|d| (d, s.pts))).collect();
        let syncs = track.samples.iter().enumerate().filter(|(_, s)| s.is_sync).map(|(i, _)| i).collect();
        Ok(Clip { entry, samples: samples?, syncs })
    }

    /// Wall-clock and process CPU seconds of `f`.
    fn timed<T>(f: impl FnOnce() -> Result<T, Error>) -> Result<(T, f64, f64), Error> {
        let cpu = || {
            let t = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
            t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
        };
        let (c, w) = (cpu(), Instant::now());
        let out = f()?;
        Ok((out, w.elapsed().as_secs_f64(), cpu() - c))
    }

    /// The picture of sample `i`, decoded from the sync sample before it.
    fn seek(d: &mut dyn VideoDecoder, clip: &Clip, i: usize) -> Result<(), Error> {
        let from = clip.syncs.iter().copied().take_while(|&s| s <= i).last().unwrap_or(0);
        let want = clip.samples.get(i).ok_or("no such sample")?.1;
        d.reset();
        for (data, pts) in clip.samples.iter().skip(from) {
            if d.decode(data, *pts)?.iter().any(|f| f.pts == want) {
                return Ok(());
            }
        }
        if d.flush().iter().any(|f| f.pts == want) { Ok(()) } else { Err(format!("sample {i}: no picture").into()) }
    }

    fn measure(d: &mut dyn VideoDecoder, clip: &Clip) -> Result<(), Error> {
        d.reset();
        let (n, wall, cpu) = timed(|| {
            let mut n = 0;
            for (data, pts) in &clip.samples {
                n += d.decode(data, *pts)?.len();
            }
            Ok(n + d.flush().len())
        })?;
        let per = 1e3 / n.max(1) as f64;
        // the same "random" samples for every decoder and run
        let mut x = 0x2545_F491u64;
        let targets: Vec<usize> = (0..SEEKS)
            .map(|_| {
                x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                (x >> 33) as usize % clip.samples.len().max(1)
            })
            .collect();
        let (_, seeks, seeks_cpu) = timed(|| targets.iter().try_for_each(|&i| seek(d, clip, i)))?;
        let keys: Vec<usize> = clip.syncs.iter().copied().cycle().take(SEEKS).collect();
        let (_, keyed, keyed_cpu) = timed(|| keys.iter().try_for_each(|&i| seek(d, clip, i)))?;
        let each = 1e3 / SEEKS as f64;
        println!(
            "{:<20} {n} frames: {:7.1} fps, {:6.2} ms and {:6.2} ms CPU a frame | random seek {:6.1} ms ({:6.1} CPU) | key frame {:5.1} ms ({:5.1} CPU)",
            d.name(),
            n as f64 / wall.max(1e-9),
            wall * per,
            cpu * per,
            seeks * each,
            seeks_cpu * each,
            keyed * each,
            keyed_cpu * each,
        );
        Ok(())
    }

    pub fn run() -> Result<(), Error> {
        let mut args = std::env::args().skip(1);
        let path = args.next().ok_or("usage: hwdecode_bench clip.mp4 [runs]")?;
        let runs: usize = args.next().map_or(Ok(3), |r| r.parse())?;
        let clip = read(&path)?;
        println!("{}: {} samples, {} sync", clip.entry.codec.name(), clip.samples.len(), clip.syncs.len());
        let mut sw = filmcraft_codecs::software_video_decoder(&clip.entry)?;
        filmcraft_platform::register();
        // the first one in a process also asks macOS for its decoders
        for which in ["first", "second"] {
            let (d, made, _) = timed(|| Ok(filmcraft_codecs::make_video_decoder(&clip.entry)?))?;
            println!("making the {which} {}: {:.1} ms", d.name(), made * 1e3);
        }
        let mut hw = filmcraft_codecs::make_video_decoder(&clip.entry)?;
        if hw.name() == sw.name() {
            return Err("no hardware decoder for this stream".into());
        }
        for _ in 0..runs {
            measure(sw.as_mut(), &clip)?;
            measure(hw.as_mut(), &clip)?;
        }
        Ok(())
    }
}
