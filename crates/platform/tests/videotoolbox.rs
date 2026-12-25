//! VideoToolbox decoding against our software decoders (macOS): every picture of H.264 High,
//! HEVC Main and HEVC Main 10 fixtures with B-frames, and of VP9 and AV1 ones at 8 and 10 bits,
//! must be identical (bit-exact planes, colour, pixel aspect, pts and presentation order), also
//! after `reset` + reseek and a mid-stream `flush`; a forced mid-stream failure must continue in
//! software with the software decoder's exact output; damaged samples and parameter sets must
//! give errors or fall back, never crash or hang. Skips without ffmpeg (fixture generator) or
//! without a hardware decoder.
#![cfg(target_os = "macos")]

mod common;

use std::time::Duration;

use common::*;
use filmcraft_codecs::VideoDecoder;
use filmcraft_codecs::hw::{FrameStreamInfo, NalStreamInfo, StreamInfo};
use filmcraft_platform::HybridDecoder;
use filmcraft_platform::videotoolbox::VtDecoder;

/// The hardware decoder for a stream, or `None` (skip) when this machine has none for it.
fn hardware(s: &Stream) -> Option<Box<dyn VideoDecoder>> {
    match filmcraft_platform::videotoolbox_factory(&s.entry) {
        Some(Ok(d)) => {
            assert!(d.name().starts_with("VideoToolbox"), "{}", d.name());
            Some(d)
        }
        Some(Err(e)) => panic!("factory error: {e}"),
        None => {
            eprintln!("SKIPPED: no VideoToolbox hardware decoder for {}", s.entry.codec.name());
            None
        }
    }
}

fn software(s: &Stream) -> Box<dyn VideoDecoder> {
    filmcraft_codecs::software_video_decoder(&s.entry).unwrap()
}

#[test]
fn bit_exact_with_the_software_decoders() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, _) in FIXTURES {
        let Some(path) = named(&ff, name) else { continue };
        let s = read_stream(&path);
        let Some(mut hw) = hardware(&s) else { continue };
        let mut sw = software(&s);
        let a = decode_all(hw.as_mut(), &s.samples);
        let b = decode_all(sw.as_mut(), &s.samples);
        assert!(a.len() >= 60, "{name}: {} pictures", a.len());
        assert_same(name, &a, &b);
        assert!(hw.name().starts_with("VideoToolbox"), "{name}: stayed in hardware ({})", hw.name());

        // reset + reseek to each later sync sample, decode a stretch, flush mid-stream
        let syncs: Vec<usize> = (1..s.samples.len()).filter(|&i| s.sync[i]).collect();
        assert!(!syncs.is_empty(), "{name}: more than one GOP");
        for &k in syncs.iter().rev() {
            let end = (k + 17).min(s.samples.len());
            for d in [&mut hw, &mut sw] {
                d.reset();
            }
            let a = decode_all(hw.as_mut(), &s.samples[k..end]);
            let b = decode_all(sw.as_mut(), &s.samples[k..end]);
            assert!(!a.is_empty(), "{name}: pictures after seeking to {k}");
            assert_same(&format!("{name} from sample {k}"), &a, &b);
        }
        // back to the start after seeking around: the whole stream again
        hw.reset();
        sw.reset();
        assert_same(&format!("{name} after resets"), &decode_all(hw.as_mut(), &s.samples), &decode_all(sw.as_mut(), &s.samples));
        // random-access / disposable answers match the software decoder's
        for (smp, _) in &s.samples {
            assert_eq!(hw.is_random_access(smp), sw.is_random_access(smp), "{name}");
            assert_eq!(hw.is_disposable(smp), sw.is_disposable(smp), "{name}");
        }
    }
}

/// A VP9 / AV1 seek returns its keyframe without waiting for later samples: both codecs output
/// their shown pictures in presentation order, so the reorder buffer adds no depth of its own.
#[test]
fn a_keyframe_seek_returns_its_picture_without_later_samples() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for name in ["av1_main.mp4", "av1_main10.mp4", "vp9_profile0.mp4", "vp9_profile2_hlg.mp4"] {
        let Some(path) = named(&ff, name) else { continue };
        let s = read_stream(&path);
        let Some(mut hw) = hardware(&s) else { continue };
        let Some(k) = (1..s.samples.len()).find(|&i| s.sync[i]) else { continue };
        hw.reset();
        let mut fed = 0;
        let mut got = false;
        for (smp, pts) in &s.samples[k..] {
            fed += 1;
            if !hw.decode(smp, *pts).unwrap().is_empty() {
                got = true;
                break;
            }
        }
        assert!(got, "{name}: no picture after seeking to keyframe {k}");
        // a run cannot start in between: without its references a picture would be wrong
        let mut bare = VtDecoder::new(stream_info(&s.entry)).unwrap();
        for _ in 0..2 {
            assert!(bare.decode(&s.samples[k + 1].0, s.samples[k + 1].1).is_err(), "{name}: a run from sample {}", k + 1);
            bare.reset();
        }
        assert!(fed < 8, "{name}: a seek to keyframe {k} needed {fed} samples");
    }
}

/// The OBUs of an AV1 sample, `(type, bytes with header and size field)`.
fn av1_obus(data: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(&h) = data.get(pos) {
        let mut p = pos + 1 + usize::from(h & 4 != 0);
        let end = if h & 2 != 0 {
            let (mut size, mut shift) = (0usize, 0u32);
            loop {
                let b = data[p];
                p += 1;
                size |= usize::from(b & 0x7f) << shift;
                shift += 7;
                if b & 0x80 == 0 {
                    break;
                }
            }
            p + size
        } else {
            data.len()
        };
        out.push(((h >> 3) & 0xf, &data[pos..end]));
        pos = end;
    }
    out
}

/// A run that starts at a key frame without a sequence header of its own decodes from `av1C`'s:
/// the header is stripped from every sample and put in the sample entry instead. (The test
/// follows the one in #2608 by monomadic.)
#[test]
fn av1_key_frame_without_a_sequence_header_decodes_from_av1c() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "av1_main.mp4") else { return };
    let s = read_stream(&path);
    if hardware(&s).is_none() {
        return;
    }
    // The stream's own header: an encoder's `av1C` may hold a provisional one (SVT-AV1's does).
    let header = av1_obus(&s.samples[0].0).into_iter().find(|o| o.0 == 1).expect("the first sample has a sequence header").1.to_vec();
    let mut entry = s.entry.clone();
    let filmcraft_isobmff::CodecConfig::Av1(c) = &mut entry.codec else { panic!("an av1C entry") };
    c.config_obus = header;
    let stripped: Vec<(Vec<u8>, i64)> =
        s.samples.iter().map(|(smp, pts)| (av1_obus(smp).into_iter().filter(|o| o.0 != 1).flat_map(|o| o.1.iter().copied()).collect(), *pts)).collect();
    // without the hybrid decoder, so a software fallback cannot hide a failure
    let mut hw = VtDecoder::new(stream_info(&entry)).unwrap();
    let mut sw = software(&s);
    assert_same("stripped av1_main.mp4", &decode_all(&mut hw, &stripped), &decode_all(sw.as_mut(), &s.samples));
    let k = (1..s.samples.len()).find(|&i| s.sync[i]).expect("more than one GOP");
    hw.reset();
    sw.reset();
    assert_same(&format!("stripped av1_main.mp4 from sample {k}"), &decode_all(&mut hw, &stripped[k..]), &decode_all(sw.as_mut(), &s.samples[k..]));
}

#[test]
fn mid_stream_failure_continues_in_software() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, _) in FIXTURES {
        let Some(path) = named(&ff, name) else { continue };
        let s = read_stream(&path);
        let info = stream_info(&s.entry);
        let Ok(_) = VtDecoder::new(info.clone()) else {
            eprintln!("SKIPPED: no VideoToolbox hardware decoder for {name}");
            continue;
        };
        let reference = decode_all(software(&s).as_mut(), &s.samples);
        // fail at the first sample, inside the first GOP, at a sync sample and just after one
        let k = (1..s.samples.len()).find(|&i| s.sync[i]).unwrap();
        for fail_at in [0, 5, k, k + 1, k + 9] {
            let mut vt = VtDecoder::new(info.clone()).unwrap();
            vt.fail_after(fail_at as u64);
            let mut d = HybridDecoder::new(Box::new(vt), s.entry.clone(), info.clone()).defer_vp9_baseline();
            let before = filmcraft_codecs::hw::hw_stats().fallbacks;
            let out = decode_all(&mut d, &s.samples);
            assert!(!d.is_hardware(), "{name}: switched to software");
            assert!(filmcraft_codecs::hw::hw_stats().fallbacks > before, "{name}: fallback counted");
            assert_same(&format!("{name} failing at sample {fail_at}"), &out, &reference);
            // the instance stays in software across seeks
            d.reset();
            assert_same(&format!("{name} after the fallback and a reset"), &decode_all(&mut d, &s.samples), &reference);
        }
    }
}

/// A stream the factory turns down is reported with why: field-coded H.264, which this decoder
/// leaves to the software decoder on every Mac. With the process's bounded list of causes full
/// (other tests of this binary), the event is counted as omitted.
#[test]
fn a_declined_stream_is_reported_with_its_reason() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    // a picture size no other fixture of this binary has
    let (w, h) = (336, 192);
    let src = format!("testsrc2=s={w}x{h}:r=24:d=1");
    let args = ["-f", "lavfi", "-i", &src, "-c:v", "libx264", "-x264-params", "interlaced=1:keyint=12", "-pix_fmt", "yuv420p"];
    let Some(path) = fixture(&ff, "vt_h264_interlaced.mp4", &args) else { return };
    let s = read_stream(&path);
    let reported = || {
        let d = filmcraft_codecs::hw::hw_declines();
        let mine = d.causes.iter().filter(|c| !c.mid_stream && c.backend == "VideoToolbox" && c.codec == s.entry.codec.name() && (c.width, c.height) == (w, h));
        (mine.map(|c| (c.count, c.reason.clone())).collect::<Vec<_>>(), d.omitted)
    };
    let (listed, omitted) = reported();
    let declined = filmcraft_codecs::hw::hw_stats().declined;
    assert!(filmcraft_platform::videotoolbox_factory(&s.entry).is_none(), "left to the software decoder");
    assert!(filmcraft_codecs::hw::hw_stats().declined > declined, "counted as before");
    let (listed_after, omitted_after) = reported();
    let count = |l: &[(u64, String)]| l.iter().map(|c| c.0).sum::<u64>();
    assert!(count(&listed_after) > count(&listed) || omitted_after > omitted, "reported with its reason, or as omitted: {listed_after:?}");
    assert!(listed_after.iter().all(|c| c.1.contains("field-coded")), "the decoder's own reason: {listed_after:?}");
}

/// Run `f` on a thread; fail if it panics or takes longer than `limit`.
fn bounded(what: &str, limit: Duration, f: impl FnOnce() + Send + 'static) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = tx.send(r.is_ok());
    });
    match rx.recv_timeout(limit) {
        Ok(true) => {}
        Ok(false) => panic!("{what}: panicked"),
        Err(_) => panic!("{what}: hung"),
    }
}

#[test]
fn damaged_samples_and_parameter_sets_never_crash_or_hang() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, _) in FIXTURES {
        let Some(path) = named(&ff, name) else { continue };
        let s = read_stream(&path);
        if hardware(&s).is_none() {
            continue;
        }
        // damaged samples (bit flips, truncation, corrupt length prefixes) through the hybrid
        for seed in 1..=6u64 {
            let samples = s.samples.clone();
            let entry = s.entry.clone();
            bounded(&format!("{name} seed {seed}"), Duration::from_secs(60), move || {
                let mut seed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                let mut d = filmcraft_platform::videotoolbox_factory(&entry).unwrap().unwrap();
                for (i, (smp, pts)) in samples.iter().enumerate().take(40) {
                    let mut m = smp.clone();
                    match xorshift(&mut seed) % 4 {
                        0 => {
                            for _ in 0..1 + xorshift(&mut seed) % 8 {
                                let at = (xorshift(&mut seed) as usize) % m.len().max(1);
                                if let Some(b) = m.get_mut(at) {
                                    *b ^= 1 << (xorshift(&mut seed) % 8);
                                }
                            }
                        }
                        1 => m.truncate((xorshift(&mut seed) as usize) % m.len().max(1)),
                        2 if m.len() > 4 => m[..4].copy_from_slice(&(xorshift(&mut seed) as u32).to_be_bytes()),
                        _ => {}
                    }
                    let _ = d.decode(&m, *pts);
                    if i % 13 == 12 {
                        d.reset();
                    }
                }
                let _ = d.flush();
            });
        }
        // damaged parameter sets: the factory declines or the decoder errors / falls back
        let (rec, hevc) = match &s.entry.codec {
            filmcraft_isobmff::CodecConfig::Avc(a) => (a.to_bytes(), false),
            filmcraft_isobmff::CodecConfig::Hevc(c) => (c.to_bytes(), true),
            // AV1's configuration OBUs are not an `avcC`: corrupt them in a copy of the entry.
            filmcraft_isobmff::CodecConfig::Av1(c) => (c.config_obus.clone(), false),
            _ => continue,
        };
        let av1 = matches!(s.entry.codec, filmcraft_isobmff::CodecConfig::Av1(_));
        let entry = s.entry.clone();
        let mut seed = 0x1234_5678u64;
        for round in 0..24 {
            let mut r = rec.clone();
            if round % 3 == 2 {
                r.truncate(r.len() * (round + 1) / 30);
            } else {
                for _ in 0..1 + round % 4 {
                    let at = 6 + (xorshift(&mut seed) as usize) % r.len().saturating_sub(6).max(1);
                    if let Some(b) = r.get_mut(at) {
                        *b ^= 1 << (xorshift(&mut seed) % 8);
                    }
                }
            }
            let samples: Vec<_> = s.samples.iter().take(12).cloned().collect();
            let entry = entry.clone();
            bounded(&format!("{name} record round {round}"), Duration::from_secs(60), move || {
                let info = if av1 {
                    let mut entry = entry;
                    let filmcraft_isobmff::CodecConfig::Av1(c) = &mut entry.codec else { return };
                    c.config_obus = r.clone();
                    match FrameStreamInfo::from_entry(&entry) {
                        Some(Ok(i)) => StreamInfo::Frame(i),
                        _ => return,
                    }
                } else if hevc {
                    let Ok(i) = NalStreamInfo::from_hvcc(&r) else { return };
                    StreamInfo::Nal(i)
                } else {
                    let Ok(i) = NalStreamInfo::from_avcc(&r) else { return };
                    StreamInfo::Nal(i)
                };
                let Ok(mut vt) = VtDecoder::new(info) else { return };
                for (smp, pts) in &samples {
                    if vt.decode(smp, *pts).is_err() {
                        break;
                    }
                }
                let _ = vt.flush();
            });
        }
    }
}

/// HEVC 4:2:2 at 8 and 10 bits: our software decoder's pictures are ffmpeg's decode, and when
/// VideoToolbox takes the stream its pictures are the software decoder's (so the two are
/// interchangeable), and a hardware failure mid-stream continues in software with the software
/// decoder's exact output. (Before, the software decoder refused 4:2:2 and a failing hardware
/// decoder had no fallback.)
#[test]
fn hevc_422_matches_ffmpeg_in_software_and_hardware() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, pix, bps) in [("hevc_422_10.mp4", "yuv422p10le", 2usize), ("hevc_422_8.mp4", "yuv422p", 1)] {
        let args = [
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=640x360:r=24:d=1,noise=alls=12:allf=t",
            "-c:v",
            "libx265",
            "-preset",
            "fast",
            "-tag:v",
            "hvc1",
            "-x265-params",
            "log-level=error:bframes=3:keyint=12:min-keyint=12:scenecut=0",
            "-pix_fmt",
            pix,
        ];
        let Some(path) = fixture(&ff, name, &args) else { continue };
        let s = read_stream(&path);
        let o = std::process::Command::new(&ff).args(["-v", "error", "-i", path.to_str().unwrap(), "-f", "rawvideo", "-pix_fmt", pix, "-"]).output().unwrap();
        let (w, h) = (640usize, 360usize);
        let (y, c) = (w * h, (w / 2) * h);
        let fsize = (y + 2 * c) * bps;
        let check = |who: &str, out: &[filmcraft_codecs::DecodedFrame]| {
            assert_eq!(out.len(), o.stdout.len() / fsize, "{name} ({who}): frame count");
            for (i, f) in out.iter().enumerate() {
                let raw = &o.stdout[i * fsize..(i + 1) * fsize];
                let raw: Vec<u16> = if bps == 2 {
                    raw.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes([b[0], b[1]])).collect()
                } else {
                    raw.iter().map(|&v| u16::from(v)).collect()
                };
                let (planes, chroma, bits): ([Vec<u16>; 3], _, _) = match &f.frame.data {
                    filmcraft_frame::PixelData::Yuv16 { planes, chroma, bits, .. } => (planes.clone().map(|p| p.to_vec()), *chroma, *bits),
                    filmcraft_frame::PixelData::Yuv8 { planes, chroma, .. } => (planes.clone().map(|p| p.iter().map(|&v| u16::from(v)).collect()), *chroma, 8),
                    _ => panic!("{name} ({who}): planar YUV expected"),
                };
                assert_eq!((chroma, bits), (filmcraft_frame::Chroma::C422, if bps == 2 { 10 } else { 8 }), "{name} ({who})");
                assert!(
                    planes[0][..] == raw[..y] && planes[1][..] == raw[y..y + c] && planes[2][..] == raw[y + c..],
                    "{name} ({who}): frame {i} differs from ffmpeg"
                );
            }
        };
        let mut sw = software(&s);
        assert_eq!(sw.name(), "FilmCraft HEVC");
        let reference = decode_all(sw.as_mut(), &s.samples);
        check("software", &reference);
        let Some(mut hw) = hardware(&s) else { continue };
        let out = decode_all(hw.as_mut(), &s.samples);
        check("VideoToolbox", &out);
        assert_same(&format!("{name}: VideoToolbox and software"), &out, &reference);
        let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
        for fail_at in [0, 5, 13] {
            let mut vt = VtDecoder::new(info.clone()).unwrap();
            vt.fail_after(fail_at);
            let mut d = HybridDecoder::new(Box::new(vt), s.entry.clone(), info.clone());
            let out = decode_all(&mut d, &s.samples);
            assert!(!d.is_hardware(), "{name}: switched to software");
            assert_same(&format!("{name} failing at sample {fail_at}"), &out, &reference);
        }
    }
}

/// A generated VP9 / AV1 file: `filter` as the source, `args` for the encoder.
fn frame_file(ff: &std::path::Path, name: &str, filter: &str, args: &[&str]) -> Option<Stream> {
    let all: Vec<&str> = ["-f", "lavfi", "-i", filter].into_iter().chain(args.iter().copied()).collect();
    fixture(ff, name, &all).map(|p| read_stream(&p))
}

const VP9_ARGS: &[&str] =
    &["-c:v", "libvpx-vp9", "-cpu-used", "4", "-auto-alt-ref", "1", "-lag-in-frames", "16", "-g", "24", "-keyint_min", "24", "-pix_fmt", "yuv420p"];

/// Hardware and software give the same pictures for `s`: the whole stream, and again from each
/// later sync sample. `hw` is a bare VideoToolbox decoder: no software fallback hides a failure.
fn bare_parity(name: &str, s: &Stream, hw: &mut VtDecoder) {
    let mut sw = software(s);
    let all = decode_all(sw.as_mut(), &s.samples);
    assert!(all.len() >= 20, "{name}: {} pictures", all.len());
    assert_same(name, &decode_all(hw, &s.samples), &all);
    assert!(hw.flush_error().is_none(), "{name}: a clean flush");
    for k in (1..s.samples.len()).filter(|&i| s.sync[i]) {
        hw.reset();
        sw.reset();
        let end = (k + 9).min(s.samples.len());
        assert_same(&format!("{name} from sample {k}"), &decode_all(hw, &s.samples[k..end]), &decode_all(sw.as_mut(), &s.samples[k..end]));
    }
}

/// Sizes that are no multiple of a block, small pictures, full range and AV1 film grain: the
/// hardware's pictures are the software decoder's, bit for bit.
#[test]
fn vp9_and_av1_corner_cases_match_the_software_decoders() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let av1 = |params: &'static str, pix: &'static str| ["-c:v", "libsvtav1", "-preset", "8", "-g", "24", "-svtav1-params", params, "-pix_fmt", pix];
    let vp9_full: Vec<&str> = VP9_ARGS.iter().copied().chain(["-color_range", "pc"]).collect();
    let src = |size: &str, more: &str| format!("testsrc2=s={size}:r=24:d=2,noise=alls=12:allf=t{more}");
    let full = ",scale=in_range=tv:out_range=pc,setparams=range=pc";
    let cases: [(&str, String, Vec<&str>); 9] = [
        ("vp9_odd_size.mp4", src("323x181", ""), VP9_ARGS.to_vec()),
        ("vp9_small.mp4", src("64x66", ""), VP9_ARGS.to_vec()),
        ("vp9_full_range.mp4", src("320x180", full), vp9_full),
        ("av1_odd_size.mp4", src("323x181", ""), av1("tune=0", "yuv420p").to_vec()),
        ("av1_small.mp4", src("66x66", ""), av1("tune=0", "yuv420p").to_vec()),
        ("av1_full_range.mp4", src("320x180", full), av1("tune=0", "yuv420p").into_iter().chain(["-color_range", "pc"]).collect()),
        ("av1_superres.mp4", src("640x360", ""), av1("superres-mode=1:superres-denom=12:superres-kf-denom=12", "yuv420p").to_vec()),
        ("av1_film_grain.mp4", src("640x360", ""), av1("film-grain=25:film-grain-denoise=0", "yuv420p").to_vec()),
        ("av1_film_grain10.mp4", src("640x360", ",format=yuv420p10le"), av1("film-grain=25:film-grain-denoise=0", "yuv420p10le").to_vec()),
    ];
    for (name, filter, args) in &cases {
        let Some(s) = frame_file(&ff, name, filter, args) else { continue };
        if name.contains("grain") {
            // film_grain_params_present is the sequence header's last bit, before the trailing one
            let seq = av1_obus(&s.samples[0].0).into_iter().find(|o| o.0 == 1).expect("a sequence header").1;
            let bits = seq.iter().fold(0u128, |a, &b| a << 8 | u128::from(b));
            assert_eq!(bits >> (bits.trailing_zeros() + 1) & 1, 1, "{name}: film grain in the stream");
        }
        match VtDecoder::new(stream_info(&s.entry)) {
            Ok(mut hw) => bare_parity(name, &s, &mut hw),
            Err(e) => eprintln!("SKIPPED: {name}: {e}"),
        }
    }
}

/// A WebM without `CodecPrivate` (and some MP4 writers) describe every VP9 stream as profile 0 at 8
/// bits. The key frame knows better: the hardware takes a 10-bit HLG stream so described, and its
/// pictures carry the depth of the stream.
#[test]
fn a_vp9_key_frame_overrules_a_wrong_container_record() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "vp9_profile2_hlg.mp4") else { return };
    let mut s = read_stream(&path);
    if hardware(&s).is_none() {
        return;
    }
    let filmcraft_isobmff::CodecConfig::Vp9(c) = &mut s.entry.codec else { panic!("a vpcC entry") };
    c.profile = 0;
    c.bit_depth = 8;
    let info = stream_info(&s.entry);
    let mut hw = HybridDecoder::new(Box::new(VtDecoder::new(info.clone()).unwrap()), s.entry.clone(), info).defer_vp9_baseline();
    let out = decode_all(&mut hw, &s.samples);
    assert!(hw.is_hardware(), "still in hardware");
    assert_same("a 10-bit stream in an 8-bit entry", &out, &decode_all(software(&s).as_mut(), &s.samples));
    assert!(out.iter().all(|f| matches!(&f.frame.data, filmcraft_frame::PixelData::Yuv16 { bits: 10, .. })), "10-bit pictures");
}

/// The frames of a VP9 superframe (Annex B), or the whole sample when it is a single frame.
fn vp9_frames(sample: &[u8]) -> Vec<Vec<u8>> {
    let Some(&m) = sample.last() else { return Vec::new() };
    let (n, bytes) = (usize::from(m & 7) + 1, usize::from((m >> 3) & 3) + 1);
    let index = 2 + n * bytes;
    if m & 0xe0 != 0xc0 || sample.len() < index || sample[sample.len() - index] != m {
        return vec![sample.to_vec()];
    }
    let sizes = &sample[sample.len() - index + 1..sample.len() - 1];
    let mut at = 0;
    sizes
        .chunks(bytes)
        .map(|b| {
            let len = b.iter().rev().fold(0usize, |a, &v| a << 8 | usize::from(v));
            at += len;
            sample[at - len..at].to_vec()
        })
        .collect()
}

/// A sample that holds only a hidden reference frame gives no picture and no error, and the
/// pictures that refer to it are right: the fixtures' hidden frames, taken out of the samples they
/// share with a shown one into samples of their own (as some writers store them).
#[test]
fn samples_that_only_hold_a_hidden_frame_decode_in_hardware() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for name in ["vp9_profile0.mp4", "vp9_profile2_hlg.mp4", "av1_main.mp4", "av1_main10.mp4"] {
        let Some(path) = named(&ff, name) else { continue };
        let s = read_stream(&path);
        let info = stream_info(&s.entry);
        let StreamInfo::Frame(frames) = &info else { panic!("{name}: a VP9 / AV1 stream") };
        // each part of a sample up to and including its next shown frame gets the sample's pts; a
        // hidden one in front gets a pts just before it (times doubled to make room)
        let mut split: Vec<(Vec<u8>, i64)> = Vec::new();
        for (smp, pts) in &s.samples {
            let parts: Vec<Vec<u8>> = if name.starts_with("vp9") {
                vp9_frames(smp)
            } else {
                // OBU_FRAME (6) ends a part; what precedes it (delimiter, headers) belongs to it
                let mut parts = vec![Vec::new()];
                for (t, bytes) in av1_obus(smp) {
                    parts.last_mut().unwrap().extend_from_slice(bytes);
                    if matches!(t, 3 | 6) {
                        parts.push(Vec::new());
                    }
                }
                parts.retain(|p| !p.is_empty());
                parts
            };
            let n = parts.len() as i64;
            split.extend(parts.into_iter().enumerate().map(|(i, p)| (p, pts * 16 - (n - 1 - i as i64))));
        }
        let hidden = split.iter().filter(|(p, _)| frames.shown_pictures(p) == 0).count();
        assert!(hidden > 0, "{name}: hidden frames in samples of their own");
        assert!(split.iter().all(|(p, _)| frames.shown_pictures(p) <= 1));
        let whole: Vec<_> = s.samples.iter().map(|(d, p)| (d.clone(), p * 16)).collect();
        let reference = decode_all(software(&s).as_mut(), &whole);
        assert_same(&format!("{name}, split, in software"), &decode_all(software(&s).as_mut(), &split), &reference);
        let mut hw = match VtDecoder::new(info.clone()) {
            Ok(vt) => HybridDecoder::new(Box::new(vt), s.entry.clone(), info).defer_vp9_baseline(),
            Err(e) => {
                eprintln!("SKIPPED: {name}: {e}");
                continue;
            }
        };
        let out = decode_all(&mut hw, &split);
        assert_same(&format!("{name}, split ({hidden} hidden)"), &out, &reference);
        assert!(hw.is_hardware(), "{name}: {hidden} hidden samples stay in hardware");
    }
}

/// A frame's bits, first one first.
struct Bits(Vec<bool>);

impl Bits {
    fn of(bytes: &[u8]) -> Self {
        Self(bytes.iter().flat_map(|b| (0..8).rev().map(move |k| b >> k & 1 == 1)).collect())
    }
    /// The number in the `n` bits at `*at`, which moves past them.
    fn take(&self, at: &mut usize, n: usize) -> u32 {
        *at += n;
        self.0[*at - n..*at].iter().fold(0, |a, &b| a << 1 | u32::from(b))
    }
    fn put(&mut self, v: u32, n: usize) {
        self.0.extend((0..n).rev().map(|k| v >> k & 1 == 1));
    }
    fn bytes(mut self) -> Vec<u8> {
        while !self.0.len().is_multiple_of(8) {
            self.0.push(false);
        }
        self.0.chunks(8).map(|c| c.iter().fold(0, |a, &b| a << 1 | u8::from(b))).collect()
    }
}

/// A shown profile 0 inter frame with another size of its own (6.2, `frame_size_with_refs`): the
/// "as the first reference" bit replaced by the size, everything after it kept. Its picture is
/// noise, but the same noise for every decoder that follows the specification.
fn vp9_resized(frame: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    let b = Bits::of(frame);
    let at = &mut 0;
    // marker 2, profile 0, not an existing frame, an inter frame, shown
    if b.take(at, 7) != 0b1000011 {
        return None;
    }
    let resilient = b.take(at, 1) == 1;
    // reset_frame_context, refresh_frame_flags, three references with their sign bias
    b.take(at, if resilient { 0 } else { 2 } + 8 + 3 * 4);
    let size_at = *at;
    if b.take(at, 1) != 1 {
        return None;
    }
    let rest_at = *at;
    // render_and_frame_size_different, allow_high_precision_mv
    if b.take(at, 1) == 1 {
        return None;
    }
    b.take(at, 1);
    if b.take(at, 1) == 0 {
        b.take(at, 2);
    }
    b.take(at, if resilient { 0 } else { 2 } + 2);
    // loop filter
    b.take(at, 9);
    if b.take(at, 1) == 1 && b.take(at, 1) == 1 {
        for bits in [7, 7, 7, 7, 7, 7] {
            if b.take(at, 1) == 1 {
                b.take(at, bits);
            }
        }
    }
    // quantiser
    b.take(at, 8);
    for _ in 0..3 {
        if b.take(at, 1) == 1 {
            b.take(at, 5);
        }
    }
    // no segmentation; tiles (sizes of 5 to 15 superblocks across code their columns alike)
    if b.take(at, 1) == 1 {
        return None;
    }
    b.take(at, 1);
    if b.take(at, 1) == 1 {
        b.take(at, 1);
    }
    b.take(at, 16);
    let mut out = Bits(b.0[..size_at].to_vec());
    out.put(0, 3);
    out.put(w - 1, 16);
    out.put(h - 1, 16);
    out.0.extend(&b.0[rest_at..*at]);
    let mut bytes = out.bytes();
    bytes.extend_from_slice(&frame[at.div_ceil(8)..]);
    Some(bytes)
}

/// VP9 may change its picture size without a key frame (browsers record so when the source or the
/// load changes), which the session was not made for: the pictures that come out are the software
/// decoder's, in their own size.
#[test]
fn a_vp9_size_change_without_a_key_frame_gives_the_software_pictures() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let args = ["-c:v", "libvpx-vp9", "-cpu-used", "4", "-auto-alt-ref", "0", "-lag-in-frames", "0", "-g", "999", "-pix_fmt", "yuv420p"];
    let Some(mut s) = frame_file(&ff, "vp9_one_key_frame.mp4", "testsrc2=s=640x360:r=24:d=1,noise=alls=12:allf=t", &args) else { return };
    let StreamInfo::Frame(info) = stream_info(&s.entry) else { panic!("a VP9 stream") };
    s.samples.truncate(11);
    let last = s.samples.last_mut().unwrap();
    last.0 = vp9_resized(&last.0, 576, 324).expect("a header this test can rewrite");
    assert_eq!(s.samples.iter().filter(|(d, _)| info.is_random_access(d)).count(), 1, "one key frame");
    let reference = decode_all(software(&s).as_mut(), &s.samples);
    let sizes: Vec<_> = reference.iter().map(|f| (f.frame.width, f.frame.height)).collect();
    assert_eq!((sizes.len(), sizes[9], sizes[10]), (11, (640, 360), (576, 324)));
    let Some(mut hw) = hardware(&s) else { return };
    assert_same("a VP9 stream that changes size", &decode_all(hw.as_mut(), &s.samples), &reference);
    assert!(!hw.name().starts_with("VideoToolbox"), "the software decoder took over");
}

/// AV1 frames smaller than the sequence header says (an encoder's resize mode): the same.
#[test]
fn av1_frames_of_other_sizes_give_the_software_pictures() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let args = ["-c:v", "libsvtav1", "-preset", "8", "-g", "24", "-svtav1-params", "resize-mode=2", "-pix_fmt", "yuv420p"];
    let Some(s) = frame_file(&ff, "av1_resized.mp4", "testsrc2=s=640x360:r=24:d=2,noise=alls=12:allf=t", &args) else { return };
    let reference = decode_all(software(&s).as_mut(), &s.samples);
    let sizes: std::collections::BTreeSet<_> = reference.iter().map(|f| (f.frame.width, f.frame.height)).collect();
    if sizes.len() < 2 {
        eprintln!("SKIPPED: this ffmpeg made a stream of one size ({sizes:?})");
        return;
    }
    let Some(mut hw) = hardware(&s) else { return };
    assert_same("an AV1 stream of several sizes", &decode_all(hw.as_mut(), &s.samples), &reference);
}

/// What the hardware does not take is left to our decoder before a session is asked for: tiny
/// pictures and streams in layers.
#[test]
fn streams_the_hardware_does_not_take_are_declined_up_front() {
    let vp9 = |w, h| {
        filmcraft_isobmff::SampleEntry::video(
            filmcraft_isobmff::FourCc(*b"vp09"),
            filmcraft_isobmff::CodecConfig::Vp9(filmcraft_isobmff::VpcConfig::default()),
            w,
            h,
        )
    };
    for (w, h) in [(62, 640), (640, 62), (0, 0), (16384, 640)] {
        let info = stream_info(&vp9(w, h));
        assert!(VtDecoder::new(info).err().is_some_and(|e| e.contains("picture size")), "{w}x{h}");
        assert!(filmcraft_platform::videotoolbox_factory(&vp9(w, h)).is_none(), "{w}x{h}");
    }
    let StreamInfo::Frame(mut info) = stream_info(&vp9(640, 360)) else { panic!("a VP9 stream") };
    info.layered = true;
    assert!(VtDecoder::new(StreamInfo::Frame(info)).err().is_some_and(|e| e.contains("layers")));
}

/// One damaged sample in the middle of a VP9 / AV1 stream: every picture of the runs before and
/// after it is the software decoder's, whichever decoder it ended up in.
#[test]
fn damage_in_one_run_leaves_the_others_alone() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for name in ["vp9_profile0.mp4", "vp9_profile2_hlg.mp4", "av1_main.mp4", "av1_main10.mp4"] {
        let Some(path) = named(&ff, name) else { continue };
        let s = read_stream(&path);
        let syncs: Vec<usize> = (0..s.samples.len()).filter(|&i| s.sync[i]).collect();
        let [_, from, to, ..] = syncs[..] else { panic!("{name}: three runs") };
        let reference = decode_all(software(&s).as_mut(), &s.samples);
        for (what, bad) in [("cut", from + 5), ("empty", from + 6), ("noise", from + 7), ("cut", to - 1)] {
            let mut samples = s.samples.clone();
            let d = &mut samples[bad].0;
            match what {
                "cut" => d.truncate(d.len() / 2),
                "empty" => d.clear(),
                _ => {
                    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
                    let from = d.len() / 3;
                    d[from..].iter_mut().for_each(|b| *b = xorshift(&mut seed) as u8);
                }
            }
            let Some(mut hw) = hardware(&s) else { return };
            let mut out = Vec::new();
            for (smp, pts) in &samples {
                out.extend(hw.decode(smp, *pts).unwrap_or_default());
            }
            out.extend(hw.flush());
            let (start, end) = (s.samples[from].1, s.samples[to].1);
            for (part, keep) in [("before", 0..start), ("after", end..i64::MAX)] {
                let pick = |v: &[filmcraft_codecs::DecodedFrame]| -> Vec<filmcraft_codecs::DecodedFrame> {
                    v.iter()
                        .filter(|f| keep.contains(&f.pts))
                        .map(|f| filmcraft_codecs::DecodedFrame { pts: f.pts, frame: f.frame.clone(), draft: f.draft })
                        .collect()
                };
                assert_same(&format!("{name}: {what} sample {bad}, the runs {part} it ({})", hw.name()), &pick(&out), &pick(&reference));
            }
            assert!(out.windows(2).all(|w| w[0].pts < w[1].pts), "{name}: {what} sample {bad}: in order, none twice");
        }
    }
}
