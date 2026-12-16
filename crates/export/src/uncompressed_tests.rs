//! Uncompressed QuickTime export (`Format::Uncompressed`, upstream FilmCraft #1827): the samples
//! the file holds are the picture's own, so its size is the layout's, our own decoder reads the
//! picture back as it was rendered, and ffmpeg (an external oracle, never linked) agrees on the
//! codec tag, the pixel format and the pixels.

use super::*;
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{FrameRequest, Generator, MediaSource};
use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, SequenceSettings, TrackKind};
use filmcraft_render::SourceMap;
use filmcraft_time::TICKS_PER_SECOND;

/// A 1 s, 24 fps, 320×180 sequence of bars on V1: a picture with colours side by side, so a wrong
/// layout, row stride or matrix shows.
fn bars() -> (Arc<Project>, ItemId, SourceMap) {
    let mut p = Project::new("unc");
    let g = GeneratorSource::new(Generator::BarsAndTone, 320, 180, FrameRate::FPS_24, Tick(2 * TICKS_PER_SECOND));
    let info = g.info().clone();
    let item = p.add_item(
        &info.name.clone(),
        Label::Iris,
        ItemKind::Media(MediaClip {
            media: MediaRef::Generator(g.generator.clone()),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            identity: None,
        }),
        None,
    );
    let seq = p.new_sequence("s", SequenceSettings { width: 320, height: 180, frame_rate: FrameRate::FPS_24, ..Default::default() }, 1, 1, None);
    let r = FrameRate::FPS_24;
    let v = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
    let mut m = SourceMap::default();
    m.0.insert(item, Arc::new(g));
    (Arc::new(p), seq, m)
}

fn tmp(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("fc-export-unc-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name).to_string_lossy().to_string()
}

/// One case per pixel layout: the fourcc the sample entry carries, the codec name our decoder
/// reports for it and the pixel format ffprobe names.
const LAYOUTS: [(UncompressedPixelFormat, &str, &str, &str); 3] = [
    (UncompressedPixelFormat::Uyvy8, "2vuy", "Uncompressed YUV 4:2:2", "uyvy422"),
    (UncompressedPixelFormat::V210, "v210", "Uncompressed YUV 4:2:2 10-bit", "yuv422p10le"),
    (UncompressedPixelFormat::Rgb24, "raw ", "Uncompressed RGB", "rgb24"),
];

/// `ExportSettings` for one layout at `(w, h)`: 24 frames, no audio.
fn settings(layout: UncompressedPixelFormat, path: &str, size: (u32, u32)) -> ExportSettings {
    ExportSettings {
        format: Format::Uncompressed,
        uncompressed_pixel_format: layout,
        frame_size: Some(size),
        include_audio: false,
        path: path.into(),
        ..Default::default()
    }
}

/// The picture of frame 8 as a lossless PNG export renders it: what the movie must hold.
fn rendered(p: &Arc<Project>, seq: ItemId, m: &SourceMap, size: (u32, u32)) -> Vec<u8> {
    let path = tmp(&format!("ref_{}x{}.png", size.0, size.1));
    let s = ExportSettings { format: Format::PngSequence, frame_size: Some(size), include_audio: false, path: path.clone(), ..Default::default() };
    export(p, seq, &s, m, &Progress::default()).unwrap();
    let png = image::open(image_sequence_path(&path, 8, 24)).unwrap().to_rgba8();
    assert_eq!(png.dimensions(), size);
    png.into_raw()
}

/// The 8th frame of `bytes` (a movie) as our decoder reads it, with what it says of its colour.
fn decoded(name: &str, bytes: Arc<[u8]>) -> (filmcraft_media::MediaInfo, filmcraft_color::ColorInfo, Vec<u8>) {
    let src = filmcraft_codecs::open_bytes(name, bytes).unwrap();
    let info = src.info().clone();
    let f = src.video_frame(FrameRequest::full(FrameRate::FPS_24.tick_of(8))).unwrap();
    (info, f.color, f.to_rgba8())
}

/// Export each layout, read the file back with our own demuxer and decoder, and compare with the
/// picture rendered: RGB is the render byte for byte; 4:2:2 within the rounding of 8- or 10-bit
/// Y'CbCr, away from the edges between bars (where chroma is shared by two different pixels).
#[test]
fn uncompressed_quicktime_export_round_trips() {
    let (p, seq, m) = bars();
    for (w, h) in [(320u32, 180u32), (322, 180)] {
        let want = rendered(&p, seq, &m, (w, h));
        for (layout, tag, codec, _) in LAYOUTS {
            let name = format!("unc_{tag}_{w}.mov").replace(' ', "");
            let path = tmp(&name);
            let r = export(&p, seq, &settings(layout, &path, (w, h)), &m, &Progress::default()).unwrap();
            assert_eq!(r.frames, 24);
            // one sample a frame, exactly the layout's bytes: v210 pads every row to a multiple of
            // 48 pixels (320 pixels are 336 wide, 896 bytes), the others are tight
            let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
            let file = filmcraft_isobmff::open(bytes.clone()).unwrap();
            let track = file.tracks.iter().find(|t| t.kind == filmcraft_isobmff::TrackKind::Video).unwrap();
            assert_eq!(&track.entries[0].format.0, tag.as_bytes());
            let video = track.entries[0].video.as_ref().unwrap();
            assert_eq!((video.width, video.height, video.depth), (w as u16, h as u16, 24));
            assert_eq!(track.samples.len(), 24, "{layout:?}");
            assert!(track.samples.iter().all(|s| s.size as usize == layout.frame_bytes(w, h)), "{layout:?}");
            assert!(r.bytes >= (layout.frame_bytes(w, h) * 24) as u64, "{layout:?}: {} bytes", r.bytes);
            let (info, color, px) = decoded(&name, bytes);
            assert_eq!(info.video.as_ref().unwrap().codec, codec);
            if layout == UncompressedPixelFormat::Rgb24 {
                // the render's bytes as they are: no Y'CbCr matrix, no studio swing
                assert_eq!(video.color, Some(filmcraft_isobmff::ColorInfo::Nclx { primaries: 1, transfer: 13, matrix: 0, full_range: true }));
                assert_eq!(info.video.as_ref().unwrap().color.range, filmcraft_color::Range::Full);
                assert_eq!(px, want, "{layout:?} at {w}x{h}: RGB is the render byte for byte");
                continue;
            }
            // the `colr` box says BT.709; at 180 lines the decoder would otherwise guess BT.601
            assert_eq!(video.color, Some(filmcraft_isobmff::ColorInfo::Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false }));
            assert_eq!((color.matrix, color.range), (filmcraft_color::Matrix::Bt709, filmcraft_color::Range::Limited), "{layout:?}");
            assert_eq!(px.len(), want.len());
            let (wu, mut worst) = (w as usize, 0);
            let (got, want4) = (px.as_chunks::<4>().0, want.as_chunks::<4>().0);
            for (i, (a, b)) in got.iter().zip(want4).enumerate() {
                let x = i % wu;
                let same = |dx: isize| want4.get((i as isize + dx) as usize).is_none_or(|n| n[..3] == b[..3]);
                if (x > 0 && !same(-1)) || (x + 1 < wu && !same(1)) {
                    continue;
                }
                worst = (0..3).map(|c| (i32::from(a[c]) - i32::from(b[c])).abs()).max().unwrap().max(worst);
            }
            assert!(worst <= 3, "{layout:?} at {w}x{h}: decoded {worst} levels from the render");
        }
    }
}

/// Export size is exact for uncompressed video, not an estimate of a bitrate: the settings
/// estimate, the report and the samples agree on the same bytes.
#[test]
fn uncompressed_size_is_the_pictures_own() {
    let (p, seq, m) = bars();
    let layout = UncompressedPixelFormat::V210;
    let path = tmp("unc_size.mov");
    let r = export(&p, seq, &settings(layout, &path, (320, 180)), &m, &Progress::default()).unwrap();
    let samples = layout.frame_bytes(320, 180) as u64 * 24;
    assert!(r.bytes > samples && r.bytes < samples + 4096, "{} bytes for {samples} of samples", r.bytes);
    let est = settings(layout, &path, (320, 180)).estimate_bytes(320, 180, FrameRate::FPS_24, 48_000, FrameRate::FPS_24.tick_of(24));
    assert_eq!(est, samples);
}

/// Encode a red row and a blue row through the uncompressed v210 encoder.
fn encode_v210_rows(w: u32) -> Vec<u8> {
    let h = 2;
    let mut rgba = [255, 0, 0, 255].repeat(w as usize);
    rgba.extend([0, 0, 255, 255].repeat(w as usize));
    let s = settings(UncompressedPixelFormat::V210, "", (w, h));
    let mut encoder = super::uncompressed_factory(s.format, w, h, FrameRate::FPS_24, &s).unwrap().unwrap();
    let frame = EncoderFrame { width: w, height: h, rgba: &rgba, hdr: None, index: 0 };
    encoder.encode(&frame).unwrap().remove(0).data
}

/// Each v210 row is packed from its own picture row (a first upstream version repeated row 0
/// all the way down).
#[test]
fn every_v210_row_is_packed_from_its_own_source_row() {
    let out = encode_v210_rows(48);
    let first_word = |row: usize| u32::from_le_bytes(out[row * 128..row * 128 + 4].try_into().unwrap());
    // the first word carries Cb0, Y0 and Cr0 of the row's colour
    assert_eq!(first_word(0), 409 | (250 << 10) | (960 << 20), "red row");
    assert_eq!(first_word(1), 960 | (127 << 10) | (471 << 20), "blue row");
}

/// The padding past a v210 row's width is zero, never the next row's samples.
#[test]
fn v210_padding_does_not_borrow_from_the_next_row() {
    let out = encode_v210_rows(320);
    // the group at pixel 318 carries the row's last two pixels; all that follow are padding
    assert!(out[53 * 16..54 * 16].iter().any(|&b| b != 0));
    assert!(out[54 * 16..896].iter().all(|&b| b == 0));
    assert!(out[896..896 + 16].iter().any(|&b| b != 0));
}

/// The packers take planes and pictures of any length without a panic: what is missing is black
/// (or zero in v210), and the output is always the layout's size.
#[test]
fn packers_take_short_input() {
    let mut out = Vec::new();
    for (w, h) in [(0usize, 0usize), (1, 1), (7, 3), (320, 2)] {
        for rgba in [vec![], vec![255; 4], vec![200; w * h * 4]] {
            rgba_to_uyvy8(&rgba, w, h, &mut out);
            assert_eq!(out.len(), UncompressedPixelFormat::Uyvy8.frame_bytes(w as u32, h as u32));
            rgba_to_rgb24(&rgba, w, h, &mut out);
            assert_eq!(out.len(), UncompressedPixelFormat::Rgb24.frame_bytes(w as u32, h as u32));
        }
        for plane in [vec![], vec![1023u16; 3], vec![512; w * h]] {
            yuv422_10_to_v210(&plane, &plane, &plane, w, h, &mut out);
            assert_eq!(out.len(), UncompressedPixelFormat::V210.frame_bytes(w as u32, h as u32));
        }
    }
    // an empty row is black, not garbage
    rgba_to_uyvy8(&[], 2, 1, &mut out);
    assert_eq!(out, [128, 16, 128, 16]);
}

/// A picture of another size than the sample entry's, or a short one, is an encode error rather
/// than a file whose samples do not match its header (or a panic).
#[test]
fn a_picture_that_does_not_match_the_movie_is_refused() {
    let s = settings(UncompressedPixelFormat::Uyvy8, "", (4, 2));
    let mut encoder = super::uncompressed_factory(s.format, 4, 2, FrameRate::FPS_24, &s).unwrap().unwrap();
    let rgba = vec![0u8; 4 * 2 * 4];
    assert!(encoder.encode(&EncoderFrame { width: 2, height: 2, rgba: &rgba, hdr: None, index: 0 }).is_err());
    assert!(encoder.encode(&EncoderFrame { width: 4, height: 2, rgba: &rgba[..8], hdr: None, index: 0 }).is_err());
    assert_eq!(encoder.encode(&EncoderFrame { width: 4, height: 2, rgba: &rgba, hdr: None, index: 0 }).unwrap()[0].data.len(), 16);
    // and a frame no sample entry can describe is refused before anything is written
    assert!(super::uncompressed_factory(s.format, 70_000, 2, FrameRate::FPS_24, &s).unwrap().is_err());
}

/// ffmpeg reads the file we wrote: the codec tag and pixel format it reports, and the pixels it
/// decodes, at a width no multiple of 48 (so `v210` rows are padded, 896 bytes for 320 pixels) and
/// at one that is.
#[test]
fn uncompressed_quicktime_export_ffmpeg_oracle() {
    let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("uncompressed quicktime") else { return };
    let Some(ffprobe) = filmcraft_testkit::ffprobe_or_skip("uncompressed quicktime") else { return };
    let (p, seq, m) = bars();
    for (layout, tag, _, pix) in LAYOUTS {
        for (w, h) in [(320u32, 180u32), (384, 180)] {
            let name = format!("unc_oracle_{}_{w}x{h}.mov", tag.trim());
            let path = tmp(&name);
            export(&p, seq, &settings(layout, &path, (w, h)), &m, &Progress::default()).unwrap();
            let out = std::process::Command::new(&ffprobe)
                .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_tag_string,pix_fmt,width,height", "-of", "csv=p=0", &path])
                .output()
                .unwrap();
            let line = String::from_utf8_lossy(&out.stdout);
            let fields: Vec<&str> = line.trim().split(',').collect();
            let (ws, hs) = (w.to_string(), h.to_string());
            assert_eq!(fields.first().map(|f| f.trim()), Some(tag.trim()), "{layout:?} at {w}x{h}: ffprobe says {fields:?}");
            assert!(fields.contains(&pix), "{layout:?} at {w}x{h}: ffprobe says {fields:?}, not {pix}");
            assert!(fields.contains(&ws.as_str()) && fields.contains(&hs.as_str()), "{layout:?} at {w}x{h}: ffprobe says {fields:?}");
            // the pixels ffmpeg decodes are the pixels we decode: nothing is compressed, so the
            // only difference is how each rounds through the RGB matrices and upsamples chroma
            // (a wrong layout or row stride would be off by tens)
            let raw = std::process::Command::new(&ffmpeg)
                .args(["-v", "error", "-i", &path, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
                .output()
                .unwrap();
            assert!(raw.status.success(), "{layout:?}: ffmpeg could not decode it");
            let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
            let src = filmcraft_codecs::open_bytes(&name, bytes).unwrap();
            let ours = src.video_frame(FrameRequest::full(Tick::ZERO)).unwrap().to_rgba8();
            assert_eq!(raw.stdout.len(), ours.len(), "{layout:?} at {w}x{h}");
            let (wu, mut worst) = (w as usize, 0i32);
            let (theirs, ours4) = (raw.stdout.as_chunks::<4>().0, ours.as_chunks::<4>().0);
            for (i, (a, b)) in theirs.iter().zip(ours4).enumerate() {
                // chroma at the edges between bars is upsampled differently by each decoder
                let x = i % wu;
                let edge = |dx: isize| ours4.get((i as isize + dx) as usize).is_some_and(|n| n[..3] != b[..3]);
                if layout != UncompressedPixelFormat::Rgb24 && ((x > 0 && edge(-1)) || (x + 1 < wu && edge(1))) {
                    continue;
                }
                worst = (0..3).map(|c| (i32::from(a[c]) - i32::from(b[c])).abs()).max().unwrap().max(worst);
            }
            println!("{tag} at {w}x{h}: {pix}, worst pixel difference {worst}");
            // RGB is the same bytes; the Y'CbCr of saturated bars rounds through each decoder's own
            // fixed-point matrix and back to 8 bits, up to 3 levels apart
            let allowed = if layout == UncompressedPixelFormat::Rgb24 { 0 } else { 3 };
            assert!(worst <= allowed, "{layout:?} at {w}x{h}: ffmpeg and FilmCraft differ by {worst}");
        }
    }
}
