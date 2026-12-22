//! Settings ▸ Playback ▸ Hardware decoding through the decoder registry and the media stack:
//! Off gives the software decoder (and no hardware frames), Auto the hardware one where the
//! system has it. Its own test binary: the switch is process-wide.

mod common;

use common::*;
use filmcraft_media::FrameRequest;

/// The switch is process-wide: one test at a time.
static SWITCH: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// VP9 and AV1 through the media stack as a monitor asks for them: forwards, a step back, jumps
/// into the middle of a run, onto a key frame, just before one and to the end. Hardware (where the
/// system has it) and software give the same frames, from an MP4 and from a WebM.
#[test]
fn scrubbing_vp9_and_av1_gives_the_same_frames_either_way() {
    let _one = SWITCH.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ff = filmcraft_testkit::require_ffmpeg!();
    filmcraft_platform::register();
    for name in ["vp9_profile0.mp4", "vp9_profile2_hlg.mp4", "av1_main10.mp4"] {
        let Some(mp4) = named(&ff, name) else { continue };
        let hw = filmcraft_platform::hardware_decoder_for(&read_stream(&mp4).entry);
        let webm = fixture(&ff, &name.replace(".mp4", ".webm"), &["-i", mp4.to_str().unwrap(), "-c", "copy"]);
        for path in [Some(mp4), webm].into_iter().flatten() {
            let file = path.file_name().unwrap().to_string_lossy().into_owned();
            let bytes: std::sync::Arc<[u8]> = std::fs::read(&path).unwrap().into();
            let frames = |on: bool| -> Vec<filmcraft_frame::VideoFrame> {
                filmcraft_codecs::hw::set_hardware_decoding(on);
                let src = filmcraft_codecs::open_bytes(&file, bytes.clone()).unwrap();
                let rate = src.info().frame_rate();
                let order = (0..12).chain([11, 5, 40, 41, 24, 23, 25, 48, 47, 71, 0, 70, 30]);
                order.map(|i| (*src.video_frame(FrameRequest::full(rate.tick_of(i))).unwrap()).clone()).collect()
            };
            let software = frames(false);
            let before = filmcraft_codecs::hw::hw_stats();
            let hardware = frames(true);
            let after = filmcraft_codecs::hw::hw_stats();
            for (i, (a, b)) in hardware.iter().zip(&software).enumerate() {
                let same = match (&a.data, &b.data) {
                    (filmcraft_frame::PixelData::Yuv8 { planes: p, .. }, filmcraft_frame::PixelData::Yuv8 { planes: q, .. }) => p == q,
                    (filmcraft_frame::PixelData::Yuv16 { planes: p, .. }, filmcraft_frame::PixelData::Yuv16 { planes: q, .. }) => p == q,
                    _ => false,
                };
                assert!(same && a.color == b.color && a.pts == b.pts, "{file}: request {i}");
            }
            if hw {
                assert!(after.frames > before.frames, "{file}: decoded in hardware");
                assert_eq!(after.fallbacks, before.fallbacks, "{file}: no fallback");
            } else {
                eprintln!("SKIPPED (hardware half): no hardware decoder for {file}");
            }
        }
    }
}

#[test]
fn off_uses_the_software_decoder() {
    let _one = SWITCH.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "hevc_main.mp4") else { return };
    let s = read_stream(&path);
    let available = filmcraft_platform::register();
    assert_eq!(filmcraft_platform::register(), available, "registering twice is harmless");

    filmcraft_codecs::hw::set_hardware_decoding(false);
    let d = filmcraft_codecs::make_video_decoder(&s.entry).unwrap();
    assert_eq!(d.name(), "FilmCraft HEVC");
    let bytes: std::sync::Arc<[u8]> = std::fs::read(&path).unwrap().into();
    let (g0, h0) = (filmcraft_codecs::gop_stats(), filmcraft_codecs::hw::hw_stats());
    let src = filmcraft_codecs::open_bytes("hevc_main.mp4", bytes.clone()).unwrap();
    let rate = src.info().frame_rate();
    for i in 0..30 {
        src.video_frame(FrameRequest::full(rate.tick_of(i))).unwrap();
    }
    assert!(filmcraft_codecs::gop_stats().frames > g0.frames, "frames counted");
    assert_eq!(filmcraft_codecs::hw::hw_stats().frames, h0.frames, "Off: no hardware frames");

    filmcraft_codecs::hw::set_hardware_decoding(true);
    let d = filmcraft_codecs::make_video_decoder(&s.entry).unwrap();
    let hw = filmcraft_platform::hardware_decoder_for(&s.entry);
    if !hw {
        eprintln!("SKIPPED (Auto half): no hardware decoder ({available:?})");
        assert_eq!(d.name(), "FilmCraft HEVC");
        return;
    }
    // Linux has two backends (NVDEC in front of VA-API): `register` reports the front one, but
    // a stream NVDEC declines (an older GPU without HEVC) can still go to VA-API on a second GPU
    let backend = match available {
        filmcraft_platform::Availability::Available(name) => name,
        filmcraft_platform::Availability::Unavailable(why) => panic!("a hardware decoder, but register() said {why}"),
    };
    let decoders: &[&str] = if backend == "NVDEC" { &["NVDEC", "VA-API"] } else { &[backend] };
    assert!(decoders.iter().any(|b| d.name().starts_with(b)) && d.name().contains("HEVC"), "{} from {backend}", d.name());
    assert_eq!(filmcraft_codecs::hw::hw_backend(), Some(backend), "perf.stats reports the backend");
    assert!(filmcraft_platform::registered(), "register() put the factory in the registry");
    let h1 = filmcraft_codecs::hw::hw_stats();
    let src = filmcraft_codecs::open_bytes("hevc_main.mp4", bytes).unwrap();
    for i in 0..30 {
        src.video_frame(FrameRequest::full(rate.tick_of(i))).unwrap();
    }
    let h2 = filmcraft_codecs::hw::hw_stats();
    assert!(h2.frames > h1.frames && h2.sessions > h1.sessions, "Auto: hardware frames {h1:?} → {h2:?}");
}
