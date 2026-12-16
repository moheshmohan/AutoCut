//! Muxers: progressive MP4/MOV ([`Mp4Writer`], optional faststart) and fragmented MP4 ([`FragmentedWriter`]).

use crate::bytes::{BoxBuf, FourCc};
use crate::chapters::{Chapter, normalize_chapters, text_sample, text_sample_entry_payload, write_chpl};
use crate::codec::{CodecConfig, SampleEntry, TimecodeConfig};
use crate::demux::Edit;
use crate::error::{Error, Result};
use std::io::{Read, Seek, SeekFrom, Write};

/// Output flavour: determines brands and some sample-entry encodings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Brand {
    /// ISO MP4: `isom` major brand, compatible `isom iso2 avc1 mp41 mp42`.
    Mp4,
    /// QuickTime MOV: `qt  ` major brand.
    Mov,
}

/// Movie-level writer options.
#[derive(Clone, Debug)]
pub struct WriterOptions {
    pub brand: Brand,
    /// Movie timescale (`mvhd`); default 1000.
    pub movie_timescale: u32,
    /// Creation and modification time of the movie and its tracks (`mvhd`, `tkhd`, `mdhd`), in
    /// seconds since 1904-01-01 00:00 UTC: Unix time plus [`crate::SECONDS_FROM_1904_TO_1970`].
    /// `None` writes 0, for unknown. A time past 2040 takes the 64-bit (version 1) headers.
    pub creation_time: Option<u64>,
    /// Text metadata written to `moov/udta` (keys like `©nam`, `©ART`, `©cmt`, `©too`).
    pub metadata: Vec<(String, String)>,
    /// Chapter marks (starts in `movie_timescale`). [`Mp4Writer`] writes them both as a QuickTime
    /// chapter track (`tref/chap` → disabled text track) and as a Nero `udta/chpl` list;
    /// [`FragmentedWriter`] writes only `chpl`. See [`crate::chapters`] for the formats and limits.
    pub chapters: Vec<Chapter>,
    /// More compatible brands for the `ftyp` box, after the brand's own (for example `av01`, which
    /// AV1-ISOBMFF §2.1 asks of a file with AV1 tracks). A brand already listed is written once;
    /// at most [`MAX_EXTRA_BRANDS`] distinct ones are taken, more is an error.
    pub compatible_brands: Vec<FourCc>,
}

/// Longest track title written ([`TrackConfig::name`]), in bytes.
pub const MAX_TRACK_TITLE_BYTES: usize = 255;

/// Most extra compatible brands [`WriterOptions::compatible_brands`] takes: far more than a file
/// needs, and far fewer than the 64 KiB `ftyp` the demuxer reads.
pub const MAX_EXTRA_BRANDS: usize = 256;

impl WriterOptions {
    pub fn new(brand: Brand) -> Self {
        WriterOptions { brand, movie_timescale: 1000, creation_time: None, metadata: Vec::new(), chapters: Vec::new(), compatible_brands: Vec::new() }
    }
}

/// Per-track configuration.
#[derive(Clone, Debug)]
pub struct TrackConfig {
    pub entry: SampleEntry,
    /// Media timescale. For PCM it must equal the sample rate (one tick per audio frame).
    pub timescale: u32,
    /// ISO 639-2/T language (`und` by default).
    pub language: String,
    /// Explicit edit list (segment durations in the movie timescale). Takes precedence over `media_start`.
    pub edits: Vec<Edit>,
    /// Convenience: create one edit starting at this media time (e.g. AAC encoder delay / priming,
    /// or the first pts of a B-frame stream) spanning the rest of the media.
    pub media_start: Option<i64>,
    /// `hdlr` name; a sensible default is used when `None`.
    pub handler_name: Option<String>,
    /// Track title written to `trak/udta/name` (the stream `title` ffmpeg and OBS write), when
    /// set; read back as the demuxed track's `name`. Control characters are dropped, and the
    /// title is cut to [`MAX_TRACK_TITLE_BYTES`] on a char boundary, so the plain written form
    /// can't be misread as a length-prefixed one on the way back in.
    pub name: Option<String>,
    /// `uuid` boxes written at the end of the track's `trak` (user type, payload): Spherical
    /// Video V1 metadata ([`crate::spherical::SPHERICAL_V1_UUID`]).
    pub uuid_boxes: Vec<([u8; 16], Vec<u8>)>,
    /// Audio pre-roll: puts every sample in a `roll` sample group (`sgpd` + `sbgp`, ISO/IEC
    /// 14496-12 §10.1, AudioRollRecoveryEntry) with this roll distance, the number of samples a
    /// decoder must decode before (negative) a sample for its output to be correct; -1 for AAC.
    /// Apple's decoders take an AAC track's priming from the edit list only when the track has
    /// this group (without it they assume 2112 priming frames). Written by [`Mp4Writer`];
    /// [`FragmentedWriter`] ignores it.
    pub roll_distance: Option<i16>,
}

impl TrackConfig {
    pub fn new(entry: SampleEntry, timescale: u32) -> Self {
        TrackConfig {
            entry,
            timescale,
            language: "und".into(),
            edits: Vec::new(),
            media_start: None,
            handler_name: None,
            name: None,
            uuid_boxes: Vec::new(),
            roll_distance: None,
        }
    }
}

/// A sample handed to the muxers.
#[derive(Clone, Copy, Debug)]
pub struct WriteSample<'a> {
    pub data: &'a [u8],
    /// Duration in the media timescale. Ignored for PCM (each frame lasts one tick).
    pub duration: u32,
    /// pts − dts in the media timescale.
    pub composition_offset: i32,
    pub is_sync: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Handler {
    Video,
    Audio,
    Timecode,
    /// QuickTime text track carrying chapter titles.
    Text,
    Other,
}

fn handler_of(e: &SampleEntry) -> Handler {
    if matches!(e.codec, CodecConfig::Timecode(_)) {
        Handler::Timecode
    } else if e.video.is_some() {
        Handler::Video
    } else if e.audio.is_some() {
        Handler::Audio
    } else {
        Handler::Other
    }
}

/// Accumulated sample tables for one track.
#[derive(Clone, Debug, Default)]
struct Tables {
    stts: Vec<(u32, u32)>,
    ctts: Vec<(u32, i32)>,
    sizes: Vec<u32>,
    /// Constant sample size (PCM) — then `sizes` is unused.
    const_size: Option<u32>,
    sample_count: u64,
    /// 1-based sync sample numbers.
    sync: Vec<u32>,
    all_sync: bool,
    /// (offset relative to file start before shifting, sample count)
    chunks: Vec<(u64, u32)>,
    media_duration: u64,
    /// End of the last sample on the composition timeline (decode time + composition offset +
    /// duration, maximum over samples).
    comp_end: u64,
}

impl Tables {
    fn new() -> Self {
        Tables { all_sync: true, ..Default::default() }
    }
    fn push_run<T: PartialEq + Copy>(runs: &mut Vec<(u32, T)>, count: u32, v: T) {
        if let Some(last) = runs.last_mut()
            && last.1 == v
            && last.0.checked_add(count).is_some()
        {
            last.0 += count;
            return;
        }
        runs.push((count, v));
    }
}

struct WTrack {
    cfg: TrackConfig,
    id: u32,
    handler: Handler,
    pcm_frame_bytes: Option<u32>,
    t: Tables,
    /// Track id of a linked timecode track (`tref/tmcd`).
    tmcd_ref: Option<u32>,
    /// For timecode tracks: (video track index, start frame).
    tmcd_source: Option<(usize, u32)>,
    /// Track id of the chapter text track (`tref/chap`).
    chap_ref: Option<u32>,
}

fn pack_language(lang: &str) -> u16 {
    let b = lang.as_bytes();
    if b.len() == 3 && b.iter().all(|c| c.is_ascii_lowercase()) {
        (((b[0] - 0x60) as u16) << 10) | (((b[1] - 0x60) as u16) << 5) | ((b[2] - 0x60) as u16)
    } else {
        0x55C4 // "und"
    }
}

fn rescale(v: u64, from: u32, to: u32) -> u64 {
    if from == 0 {
        return 0;
    }
    (v as u128 * to as u128 / from as u128).min(u64::MAX as u128) as u64
}

const MATRIX: [i32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

fn write_ftyp(b: &mut BoxBuf, brand: Brand, extra: &[FourCc]) -> Result<()> {
    let (major, base): (&[u8; 4], &[[u8; 4]]) = match brand {
        Brand::Mp4 => (b"isom", &[*b"isom", *b"iso2", *b"avc1", *b"mp41", *b"mp42"]),
        Brand::Mov => (b"qt  ", &[*b"qt  "]),
    };
    let mut brands: Vec<[u8; 4]> = base.to_vec();
    for c in extra {
        if !brands.contains(&c.0) {
            if brands.len() >= base.len() + MAX_EXTRA_BRANDS {
                return Err(Error::Mux(format!("more than {MAX_EXTRA_BRANDS} extra compatible brands")));
            }
            brands.push(c.0);
        }
    }
    let m = b.start(b"ftyp");
    b.bytes(major);
    b.u32(0x200);
    for c in &brands {
        b.bytes(c);
    }
    b.end(m);
    Ok(())
}

fn movie_duration(tracks: &[WTrack], movie_ts: u32) -> u64 {
    tracks.iter().map(|t| presentation_duration(t, movie_ts)).max().unwrap_or(0)
}

fn effective_edits(t: &WTrack, movie_ts: u32) -> Vec<Edit> {
    if !t.cfg.edits.is_empty() {
        return t.cfg.edits.clone();
    }
    if let Some(start) = t.cfg.media_start {
        // presentation runs from `start` to the end of the last sample in composition order (with
        // B-frame reordering that is past the end of the decode timeline)
        let rest = t.t.comp_end.max(t.t.media_duration).saturating_sub(start.max(0) as u64);
        return vec![Edit { segment_duration: rescale(rest, t.cfg.timescale, movie_ts), media_time: start, media_rate: 0x10000 }];
    }
    Vec::new()
}

fn presentation_duration(t: &WTrack, movie_ts: u32) -> u64 {
    let e = effective_edits(t, movie_ts);
    if e.is_empty() { rescale(t.t.media_duration, t.cfg.timescale, movie_ts) } else { e.iter().map(|e| e.segment_duration).sum() }
}

/// Whether a header box needs version 1, whose times and duration have 64 bits.
fn needs_v1(created: u64, duration: u64) -> bool {
    created.max(duration) > u32::MAX as u64
}

/// The creation and modification times that start `mvhd`, `tkhd` and `mdhd`, both `created`.
fn write_times(b: &mut BoxBuf, v1: bool, created: u64) {
    for _ in 0..2 {
        if v1 {
            b.u64(created);
        } else {
            b.u32(created as u32);
        }
    }
}

fn write_mvhd(b: &mut BoxBuf, timescale: u32, created: u64, duration: u64, next_id: u32) {
    let v1 = needs_v1(created, duration);
    let m = b.start_full(b"mvhd", v1 as u8, 0);
    write_times(b, v1, created);
    if v1 {
        b.u32(timescale);
        b.u64(duration);
    } else {
        b.u32(timescale);
        b.u32(duration as u32);
    }
    b.u32(0x10000);
    b.u16(0x100);
    b.zeros(10);
    for v in MATRIX {
        b.i32(v);
    }
    b.zeros(24);
    b.u32(next_id);
    b.end(m);
}

fn write_trak(b: &mut BoxBuf, t: &WTrack, movie_ts: u32, created: u64, qt: bool, shift: u64, force_co64: bool) -> Result<()> {
    let trak = b.start(b"trak");
    let dur = presentation_duration(t, movie_ts);
    let v1 = needs_v1(created, dur);
    // a chapter track is in the movie but disabled: players list it as chapters, never show it
    let m = b.start_full(b"tkhd", v1 as u8, if t.handler == Handler::Text { 2 } else { 3 });
    write_times(b, v1, created);
    if v1 {
        b.u32(t.id);
        b.u32(0);
        b.u64(dur);
    } else {
        b.u32(t.id);
        b.u32(0);
        b.u32(dur as u32);
    }
    b.zeros(8);
    b.i16(0);
    b.u16(0);
    b.i16(if t.handler == Handler::Audio { 0x100 } else { 0 });
    b.u16(0);
    for v in MATRIX {
        b.i32(v);
    }
    let (w, h) = match &t.cfg.entry.video {
        Some(v) => {
            let w = match v.pixel_aspect {
                Some((hs, vs)) if hs > 0 && vs > 0 => (v.width as u64 * hs as u64 / vs as u64) as u32,
                _ => v.width as u32,
            };
            (w, v.height as u32)
        }
        None => (0, 0),
    };
    b.u32(w << 16);
    b.u32(h << 16);
    b.end(m);
    let edits = effective_edits(t, movie_ts);
    if !edits.is_empty() {
        let e = b.start(b"edts");
        let v1 = edits.iter().any(|e| e.segment_duration > u32::MAX as u64 || e.media_time > i32::MAX as i64 || e.media_time < i32::MIN as i64);
        let l = b.start_full(b"elst", v1 as u8, 0);
        b.u32(edits.len() as u32);
        for ed in &edits {
            if v1 {
                b.u64(ed.segment_duration);
                b.i64(ed.media_time);
            } else {
                b.u32(ed.segment_duration as u32);
                b.i32(ed.media_time as i32);
            }
            b.i32(ed.media_rate);
        }
        b.end(l);
        b.end(e);
    }
    if t.tmcd_ref.is_some() || t.chap_ref.is_some() {
        let r = b.start(b"tref");
        for (kind, id) in [(b"tmcd", t.tmcd_ref), (b"chap", t.chap_ref)] {
            if let Some(id) = id {
                let m = b.start(kind);
                b.u32(id);
                b.end(m);
            }
        }
        b.end(r);
    }
    let mdia = b.start(b"mdia");
    let mv1 = needs_v1(created, t.t.media_duration);
    let m = b.start_full(b"mdhd", mv1 as u8, 0);
    write_times(b, mv1, created);
    if mv1 {
        b.u32(t.cfg.timescale);
        b.u64(t.t.media_duration);
    } else {
        b.u32(t.cfg.timescale);
        b.u32(t.t.media_duration as u32);
    }
    b.u16(pack_language(&t.cfg.language));
    b.u16(0);
    b.end(m);
    let (htype, default_name) = match t.handler {
        Handler::Video => (b"vide", "VideoHandler"),
        Handler::Audio => (b"soun", "SoundHandler"),
        Handler::Timecode => (b"tmcd", "TimeCodeHandler"),
        Handler::Text => (b"text", "Chapters"),
        Handler::Other => (b"meta", "MetaHandler"),
    };
    let name = t.cfg.handler_name.clone().unwrap_or_else(|| default_name.into());
    let m = b.start_full(b"hdlr", 0, 0);
    b.bytes(if qt { b"mhlr" } else { &[0, 0, 0, 0] });
    b.bytes(htype);
    b.zeros(12);
    if qt {
        let n = name.len().min(255);
        b.u8(n as u8);
        b.bytes(&name.as_bytes()[..n]);
    } else {
        b.bytes(name.as_bytes());
        b.u8(0);
    }
    b.end(m);
    let minf = b.start(b"minf");
    match t.handler {
        Handler::Video => {
            let m = b.start_full(b"vmhd", 0, 1);
            b.zeros(8);
            b.end(m);
        }
        Handler::Audio => {
            let m = b.start_full(b"smhd", 0, 0);
            b.zeros(4);
            b.end(m);
        }
        Handler::Timecode => {
            let g = b.start(b"gmhd");
            let m = b.start_full(b"gmin", 0, 0);
            b.u16(0x40);
            b.u16(0x8000);
            b.u16(0x8000);
            b.u16(0x8000);
            b.i16(0);
            b.u16(0);
            b.end(m);
            let tm = b.start(b"tmcd");
            let m = b.start_full(b"tcmi", 0, 0);
            b.u16(0);
            b.u16(0);
            b.u16(12);
            b.u16(0);
            b.bytes(&[0xFF; 6]);
            b.zeros(6);
            b.u8(0);
            b.end(m);
            b.end(tm);
            b.end(g);
        }
        Handler::Text => {
            // QTFF "Base media information header" with a text media information atom (a matrix)
            let g = b.start(b"gmhd");
            let m = b.start_full(b"gmin", 0, 0);
            b.u16(0x40);
            b.u16(0x8000);
            b.u16(0x8000);
            b.u16(0x8000);
            b.i16(0);
            b.u16(0);
            b.end(m);
            let tx = b.start(b"text");
            for v in MATRIX {
                b.i32(v);
            }
            b.end(tx);
            b.end(g);
        }
        Handler::Other => {
            let m = b.start_full(b"nmhd", 0, 0);
            b.end(m);
        }
    }
    if qt {
        // QuickTime data handler reference.
        let m = b.start_full(b"hdlr", 0, 0);
        b.bytes(b"dhlr");
        b.bytes(b"url ");
        b.zeros(12);
        b.u8(0);
        b.end(m);
    }
    let d = b.start(b"dinf");
    let r = b.start_full(b"dref", 0, 0);
    b.u32(1);
    let u = b.start_full(b"url ", 0, 1);
    b.end(u);
    b.end(r);
    b.end(d);
    let stbl = b.start(b"stbl");
    let m = b.start_full(b"stsd", 0, 0);
    b.u32(1);
    t.cfg.entry.write(b, qt)?;
    b.end(m);
    let tb = &t.t;
    let m = b.start_full(b"stts", 0, 0);
    b.u32(tb.stts.len() as u32);
    for &(c, d) in &tb.stts {
        b.u32(c);
        b.u32(d);
    }
    b.end(m);
    if tb.ctts.iter().any(|&(_, o)| o != 0) {
        let neg = tb.ctts.iter().any(|&(_, o)| o < 0);
        let m = b.start_full(b"ctts", neg as u8, 0);
        b.u32(tb.ctts.len() as u32);
        for &(c, o) in &tb.ctts {
            b.u32(c);
            b.i32(o);
        }
        b.end(m);
    }
    if !tb.all_sync {
        let m = b.start_full(b"stss", 0, 0);
        b.u32(tb.sync.len() as u32);
        for &s in &tb.sync {
            b.u32(s);
        }
        b.end(m);
    }
    let m = b.start_full(b"stsc", 0, 0);
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for (i, &(_, n)) in tb.chunks.iter().enumerate() {
        if runs.last().is_none_or(|r| r.1 != n) {
            runs.push((i as u32 + 1, n));
        }
    }
    b.u32(runs.len() as u32);
    for (first, n) in runs {
        b.u32(first);
        b.u32(n);
        b.u32(1);
    }
    b.end(m);
    let m = b.start_full(b"stsz", 0, 0);
    match tb.const_size {
        Some(s) => {
            b.u32(s);
            b.u32(tb.sample_count.min(u32::MAX as u64) as u32);
        }
        None => {
            let first = tb.sizes.first().copied().unwrap_or(0);
            // A uniform size of 0 would mean "table follows" (ISO/IEC 14496-12 §8.7.3), so
            // all-empty samples must still be written as a table.
            if first != 0 && !tb.sizes.is_empty() && tb.sizes.iter().all(|&s| s == first) {
                b.u32(first);
                b.u32(tb.sizes.len() as u32);
            } else {
                b.u32(0);
                b.u32(tb.sizes.len() as u32);
                for &s in &tb.sizes {
                    b.u32(s);
                }
            }
        }
    }
    b.end(m);
    let co64 = force_co64 || tb.chunks.iter().any(|&(o, _)| o.saturating_add(shift) > u32::MAX as u64);
    let m = b.start_full(if co64 { b"co64" } else { b"stco" }, 0, 0);
    b.u32(tb.chunks.len() as u32);
    for &(o, _) in &tb.chunks {
        let at = o.checked_add(shift).ok_or_else(past_the_last_position)?;
        if co64 {
            b.u64(at);
        } else {
            b.u32(at as u32);
        }
    }
    b.end(m);
    if let Some(distance) = t.cfg.roll_distance
        && tb.sample_count > 0
    {
        // one description, which every sample maps to
        let m = b.start_full(b"sgpd", 1, 0);
        b.bytes(b"roll");
        b.u32(2);
        b.u32(1);
        b.i16(distance);
        b.end(m);
        let m = b.start_full(b"sbgp", 0, 0);
        b.bytes(b"roll");
        b.u32(1);
        b.u32(tb.sample_count.min(u64::from(u32::MAX)) as u32);
        b.u32(1);
        b.end(m);
    }
    b.end(stbl);
    b.end(minf);
    b.end(mdia);
    if let Some(name) = &t.cfg.name {
        // Control characters (an embedded NUL above all) can't round-trip through the
        // NUL-terminated reading, so they are dropped rather than cutting the title. The bounded
        // prefix is built directly, so a huge title never allocates past the limit.
        let mut cleaned = String::with_capacity(name.len().min(MAX_TRACK_TITLE_BYTES));
        for c in name.chars().filter(|c| !c.is_control()) {
            if cleaned.len() + c.len_utf8() > MAX_TRACK_TITLE_BYTES {
                break;
            }
            cleaned.push(c);
        }
        if !cleaned.is_empty() {
            let u = b.start(b"udta");
            b.leaf(b"name", cleaned.as_bytes());
            b.end(u);
        }
    }
    for (user_type, payload) in &t.cfg.uuid_boxes {
        let u = b.start(b"uuid");
        b.bytes(user_type);
        b.bytes(payload);
        b.end(u);
    }
    b.end(trak);
    Ok(())
}

fn write_udta(b: &mut BoxBuf, md: &[(String, String)], chapters: &[Chapter], movie_ts: u32) {
    let items: Vec<([u8; 4], &str)> = md
        .iter()
        .filter_map(|(k, v)| {
            let mut chars = k.chars();
            if chars.next()? != '©' {
                return None;
            }
            let rest: Vec<u8> = chars.map(|c| c as u32 as u8).collect();
            (rest.len() == 3).then(|| ([0xA9, rest[0], rest[1], rest[2]], v.as_str()))
        })
        .collect();
    if items.is_empty() && chapters.is_empty() {
        return;
    }
    let u = b.start(b"udta");
    for (k, v) in items {
        let m = b.start(&k);
        b.u16(v.len() as u16);
        b.u16(0x55C4);
        b.bytes(v.as_bytes());
        b.end(m);
    }
    if !chapters.is_empty() {
        write_chpl(b, chapters, movie_ts);
    }
    b.end(u);
}

fn validate_track(cfg: &TrackConfig) -> Result<Option<u32>> {
    if cfg.timescale == 0 {
        return Err(Error::Mux("timescale must be non-zero".into()));
    }
    // refused before any sample is written, not only when the `moov` is
    if cfg.entry.video.as_ref().and_then(|v| v.log_transfer_function.as_deref()).is_some_and(|s| !crate::codec::valid_log_identifier(s)) {
        return Err(Error::Mux("invalid log transfer-function identifier".into()));
    }
    if let CodecConfig::Pcm(p) = &cfg.entry.codec {
        if p.bits == 0 || p.channels == 0 {
            return Err(Error::Mux("PCM needs bits and channels".into()));
        }
        if (p.sample_rate - cfg.timescale as f64).abs() > 0.5 {
            return Err(Error::Mux("PCM track timescale must equal the sample rate".into()));
        }
        return Ok(Some(p.bytes_per_frame()));
    }
    Ok(None)
}

/// `stsz` counts samples (PCM: frames) in 32 bits.
fn too_many_samples() -> Error {
    Error::Mux("more than 2^32 - 1 samples in one track".into())
}

fn past_the_last_position() -> Error {
    Error::Mux("the file would end past the last position".into())
}

/// The position after `bytes` more. A writer that takes bytes past the last position a file can
/// have is an error here, not an overflow.
fn advance(pos: u64, bytes: usize) -> Result<u64> {
    u64::try_from(bytes).ok().and_then(|n| pos.checked_add(n)).ok_or_else(past_the_last_position)
}

/// Progressive MP4/MOV writer: `ftyp`, then one `mdat` streamed to `W`, then `moov` at [`finish`](Self::finish)
/// (or moved in front of `mdat` by [`finish_faststart`](Self::finish_faststart)).
pub struct Mp4Writer<W: Write + Seek> {
    w: W,
    /// Boxed: the writer is held by value in its callers' state (an export, a render), which
    /// options growing a field at a time should not make larger. Its chapters are normalized
    /// against the movie duration at finish.
    opts: Box<WriterOptions>,
    tracks: Vec<WTrack>,
    /// The writer's position when the file was begun: chunk offsets count from here, the first
    /// byte of the file, wherever in the writer that is.
    start: u64,
    /// Offset of the placeholder box (8 bytes) preceding the mdat header.
    pad_pos: u64,
    mdat_pos: u64,
    pos: u64,
    last_track: Option<usize>,
}

impl<W: Write + Seek> Mp4Writer<W> {
    /// Start a file at the writer's current position: writes `ftyp`, a placeholder box and the
    /// `mdat` header. Chunk offsets count from that position, so a file begun mid-writer (after
    /// other data in the same stream) is a valid file from there.
    pub fn new(mut w: W, opts: WriterOptions) -> Result<Self> {
        let start = w.stream_position()?;
        let mut b = BoxBuf::new();
        write_ftyp(&mut b, opts.brand, &opts.compatible_brands)?;
        let pad = b.len();
        b.leaf(if opts.brand == Brand::Mov { b"wide" } else { b"free" }, &[]);
        let mdat = b.len();
        b.leaf(b"mdat", &[]);
        // a writer positioned at the very end of what a position can count has no room for the
        // header; the positions below are sums that would overflow
        let pos = advance(start, b.len())?;
        let (pad_pos, mdat_pos) = (advance(start, pad)?, advance(start, mdat)?);
        w.write_all(&b.buf)?;
        Ok(Mp4Writer { w, opts: Box::new(opts), tracks: Vec::new(), start, pad_pos, mdat_pos, pos, last_track: None })
    }

    /// Add a track; returns its index (track ids are index + 1).
    pub fn add_track(&mut self, cfg: TrackConfig) -> Result<usize> {
        let pcm = validate_track(&cfg)?;
        let handler = handler_of(&cfg.entry);
        let mut t = Tables::new();
        t.const_size = pcm;
        self.tracks.push(WTrack { id: self.tracks.len() as u32 + 1, handler, pcm_frame_bytes: pcm, t, cfg, tmcd_ref: None, tmcd_source: None, chap_ref: None });
        Ok(self.tracks.len() - 1)
    }

    /// Replace a track's sample entry before the file is finished (the `moov` is written last), for
    /// codecs whose configuration is only complete at the end, like the FLAC STREAMINFO in `dfLa`.
    pub fn set_sample_entry(&mut self, track: usize, entry: SampleEntry) -> Result<()> {
        let t = self.tracks.get_mut(track).ok_or_else(|| Error::Invalid(format!("no track {track}")))?;
        t.cfg.entry = entry;
        Ok(())
    }

    /// Add a QuickTime timecode track referenced by `video_track`. Its single sample (the start
    /// frame number) is written at finish, spanning the video track's duration.
    pub fn add_timecode_track(&mut self, video_track: usize, tc: TimecodeConfig, start_frame: u32) -> Result<usize> {
        if video_track >= self.tracks.len() {
            return Err(Error::NoSuchTrack(video_track));
        }
        if tc.timescale == 0 || tc.frame_duration == 0 || tc.frames_per_second == 0 {
            return Err(Error::Mux("timecode needs timescale, frame duration and fps".into()));
        }
        let entry = SampleEntry {
            format: crate::bytes::FourCc(*b"tmcd"),
            data_reference_index: 1,
            codec: CodecConfig::Timecode(tc.clone()),
            video: None,
            audio: None,
            bitrate: None,
        };
        let idx = self.add_track(TrackConfig::new(entry, tc.timescale))?;
        self.tracks[idx].tmcd_source = Some((video_track, start_frame));
        let id = self.tracks[idx].id;
        self.tracks[video_track].tmcd_ref = Some(id);
        Ok(idx)
    }

    /// Append one sample to track `track` (decode order). For PCM tracks `data` may hold any whole
    /// number of audio frames.
    pub fn write_sample(&mut self, track: usize, s: WriteSample) -> Result<()> {
        let tr = self.tracks.get(track).ok_or(Error::NoSuchTrack(track))?;
        if tr.tmcd_source.is_some() || tr.handler == Handler::Text {
            return Err(Error::Mux("timecode and chapter track samples are written automatically".into()));
        }
        let (count, dur) = match tr.pcm_frame_bytes {
            Some(fb) => {
                if !s.data.len().is_multiple_of(fb as usize) {
                    return Err(Error::Mux("PCM data is not a whole number of frames".into()));
                }
                (s.data.len() as u64 / u64::from(fb), 1u32)
            }
            None => {
                if s.data.len() > u32::MAX as usize {
                    return Err(Error::Mux("sample larger than 4 GiB".into()));
                }
                (1, s.duration)
            }
        };
        if count == 0 {
            return Ok(());
        }
        // `stsz` and `stss` number samples (PCM: frames) in 32 bits
        if tr.t.sample_count.saturating_add(count) > u64::from(u32::MAX) {
            return Err(too_many_samples());
        }
        let count = u32::try_from(count).map_err(|_| too_many_samples())?;
        // checked before anything is written: a sample the file cannot hold leaves it as it was
        let end = advance(self.pos, s.data.len())?;
        self.w.write_all(s.data)?;
        let offset = self.pos - self.start;
        self.pos = end;
        let contiguous = self.last_track == Some(track);
        self.last_track = Some(track);
        let tr = &mut self.tracks[track];
        let t = &mut tr.t;
        Tables::push_run(&mut t.stts, count, dur);
        Tables::push_run(&mut t.ctts, count, if tr.pcm_frame_bytes.is_some() { 0 } else { s.composition_offset });
        if tr.pcm_frame_bytes.is_none() {
            t.sizes.push(s.data.len() as u32);
            if s.is_sync {
                // below u32::MAX: checked above
                t.sync.push(u32::try_from(t.sample_count + 1).map_err(|_| too_many_samples())?);
            } else {
                t.all_sync = false;
            }
        }
        t.sample_count += count as u64;
        let ct = if tr.pcm_frame_bytes.is_some() { 0 } else { s.composition_offset as i64 };
        t.comp_end = t.comp_end.max((t.media_duration as i64 + ct + count as i64 * dur as i64).max(0) as u64);
        t.media_duration += count as u64 * dur as u64;
        match t.chunks.last_mut() {
            Some(c) if contiguous => c.1 += count,
            _ => t.chunks.push((offset, count)),
        }
        Ok(())
    }

    fn finish_mdat(&mut self) -> Result<()> {
        // Timecode samples.
        for i in 0..self.tracks.len() {
            let Some((vi, start)) = self.tracks[i].tmcd_source else { continue };
            let v = &self.tracks[vi];
            let vd = v.t.media_duration;
            let vts = v.cfg.timescale;
            let tts = self.tracks[i].cfg.timescale;
            let tc_dur = match &self.tracks[i].cfg.entry.codec {
                CodecConfig::Timecode(tc) => tc.frame_duration,
                _ => 1,
            };
            let d = rescale(vd, vts, tts).max(tc_dur as u64).min(u32::MAX as u64) as u32;
            let end = advance(self.pos, 4)?;
            self.w.write_all(&start.to_be_bytes())?;
            let off = self.pos - self.start;
            self.pos = end;
            self.last_track = None;
            let t = &mut self.tracks[i].t;
            t.stts.push((1, d));
            t.sizes.push(4);
            t.sync.push(1);
            t.sample_count = 1;
            t.media_duration = d as u64;
            t.chunks.push((off, 1));
        }
        self.write_chapter_track()?;
        let size = self.pos - self.mdat_pos;
        if size <= u32::MAX as u64 {
            self.w.seek(SeekFrom::Start(self.mdat_pos))?;
            self.w.write_all(&(size as u32).to_be_bytes())?;
        } else {
            // Merge the placeholder into a 16-byte large-size mdat header.
            let mut h = [0u8; 16];
            h[..4].copy_from_slice(&1u32.to_be_bytes());
            h[4..8].copy_from_slice(b"mdat");
            h[8..].copy_from_slice(&(self.pos - self.pad_pos).to_be_bytes());
            self.w.seek(SeekFrom::Start(self.pad_pos))?;
            self.w.write_all(&h)?;
        }
        self.w.seek(SeekFrom::Start(self.pos))?;
        Ok(())
    }

    /// Add the QuickTime chapter track and its samples (one per chapter, each lasting until the next
    /// chapter or the end of the movie), referenced by `tref/chap` from the first video or audio
    /// track. A first chapter after the start is placed with an empty edit.
    fn write_chapter_track(&mut self) -> Result<()> {
        let ts = self.opts.movie_timescale.max(1);
        let duration = movie_duration(&self.tracks, ts);
        self.opts.chapters = normalize_chapters(&self.opts.chapters, Some(duration));
        let Some(first) = self.opts.chapters.first().map(|c| c.start) else { return Ok(()) };
        let Some(host) = self.tracks.iter().position(|t| matches!(t.handler, Handler::Video | Handler::Audio)) else {
            // nothing to hang a QuickTime chapter track on; `chpl` still carries the chapters
            return Ok(());
        };
        let id = u32::try_from(self.tracks.len()).ok().and_then(|n| n.checked_add(1)).ok_or_else(|| Error::Mux("too many tracks".into()))?;
        let entry = SampleEntry {
            format: crate::bytes::FourCc(*b"text"),
            data_reference_index: 1,
            codec: CodecConfig::Unknown { fourcc: crate::bytes::FourCc(*b"text"), raw: text_sample_entry_payload() },
            video: None,
            audio: None,
            bitrate: None,
        };
        let mut cfg = TrackConfig::new(entry, ts);
        if first > 0 {
            cfg.edits = vec![
                Edit { segment_duration: first, media_time: -1, media_rate: 0x10000 },
                Edit { segment_duration: duration.saturating_sub(first), media_time: 0, media_rate: 0x10000 },
            ];
        }
        // the tables and the samples are built before anything is written: a failure leaves no
        // half track behind
        let mut t = Tables::new();
        let mut data = Vec::new();
        let chapters = &self.opts.chapters;
        for (i, c) in chapters.iter().enumerate() {
            let end = chapters.get(i + 1).map_or(duration, |n| n.start);
            let d = u32::try_from(end.saturating_sub(c.start)).map_err(|_| Error::Mux("chapter longer than 2^32 movie ticks".into()))?;
            let sample = text_sample(&c.title);
            Tables::push_run(&mut t.stts, 1, d);
            Tables::push_run(&mut t.ctts, 1, 0);
            t.sizes.push(u32::try_from(sample.len()).map_err(|_| Error::Mux("chapter title too long".into()))?);
            t.sample_count += 1;
            t.sync.push(u32::try_from(t.sample_count).map_err(|_| Error::Mux("too many chapters".into()))?);
            t.media_duration = t.media_duration.saturating_add(u64::from(d));
            data.extend_from_slice(&sample);
        }
        t.comp_end = t.media_duration;
        let count = u32::try_from(chapters.len()).map_err(|_| Error::Mux("too many chapters".into()))?;
        let off = self.pos - self.start;
        let end = advance(self.pos, data.len())?;
        self.w.write_all(&data)?;
        self.pos = end;
        t.chunks.push((off, count));
        self.last_track = None;
        self.tracks.push(WTrack { cfg, id, handler: Handler::Text, pcm_frame_bytes: None, t, tmcd_ref: None, tmcd_source: None, chap_ref: None });
        if let Some(h) = self.tracks.get_mut(host) {
            h.chap_ref = Some(id);
        }
        Ok(())
    }

    fn build_moov(&self, shift: u64, force_co64: bool) -> Result<Vec<u8>> {
        let qt = self.opts.brand == Brand::Mov;
        let ts = self.opts.movie_timescale.max(1);
        let mut b = BoxBuf::new();
        let m = b.start(b"moov");
        let created = self.opts.creation_time.unwrap_or(0);
        write_mvhd(&mut b, ts, created, movie_duration(&self.tracks, ts), self.tracks.len() as u32 + 1);
        for t in &self.tracks {
            write_trak(&mut b, t, ts, created, qt, shift, force_co64)?;
        }
        write_udta(&mut b, &self.opts.metadata, &self.opts.chapters, ts);
        b.end(m);
        Ok(b.buf)
    }

    /// Finish the file with `moov` after `mdat`. Returns the underlying writer.
    pub fn finish(mut self) -> Result<W> {
        self.finish_mdat()?;
        let moov = self.build_moov(0, false)?;
        advance(self.pos, moov.len())?;
        self.w.write_all(&moov)?;
        self.w.flush()?;
        Ok(self.w)
    }
}

impl<W: Read + Write + Seek> Mp4Writer<W> {
    /// Finish with `moov` in front of `mdat` ("fast start"): media data is shifted forward in place.
    pub fn finish_faststart(self) -> Result<W> {
        self.finish_faststart_with_progress(|_, _| true)
    }

    /// [`finish_faststart`](Self::finish_faststart) that says how far the move of the media in
    /// front of the `moov` has come, and can be stopped: `progress(moved, total)` in bytes, before
    /// the first chunk (1 MiB) moves, after each one, and once more with `moved == total` when all
    /// of it has moved (that answer is not asked: nothing is left to stop). Answering `false`
    /// before the end stops with [`Error::Stopped`]; the bytes from the start of the file on are
    /// then no longer a file, and the caller discards them. `total` can be 0. Whatever `progress`
    /// does, a move it does not stop writes the same bytes as [`finish_faststart`](Self::finish_faststart).
    pub fn finish_faststart_with_progress(mut self, mut progress: impl FnMut(u64, u64) -> bool) -> Result<W> {
        self.finish_mdat()?;
        let mut moov = self.build_moov(0, false)?;
        let mut force = false;
        loop {
            let shift = moov.len() as u64;
            let next = self.build_moov(shift, force)?;
            if next.len() == moov.len() {
                moov = next;
                break;
            }
            // Offsets crossed the 32-bit boundary: switch to co64 (size only grows, so this converges).
            force = true;
            moov = next;
        }
        let shift = moov.len() as u64;
        let start = self.pad_pos;
        let end = self.pos;
        let moved_end = advance(end, moov.len())?;
        let total = end.saturating_sub(start);
        let mut buf = vec![0u8; 1 << 20];
        let mut cur = end;
        while cur > start {
            if !progress(end - cur, total) {
                return Err(Error::Stopped);
            }
            let n = (cur - start).min(buf.len() as u64) as usize;
            cur -= n as u64;
            self.w.seek(SeekFrom::Start(cur))?;
            self.w.read_exact(&mut buf[..n])?;
            self.w.seek(SeekFrom::Start(cur.saturating_add(shift)))?;
            self.w.write_all(&buf[..n])?;
        }
        // all of it moved: what is left (the `moov`) is not worth stopping for
        let _ = progress(total, total);
        self.w.seek(SeekFrom::Start(start))?;
        self.w.write_all(&moov)?;
        self.w.seek(SeekFrom::Start(moved_end))?;
        self.w.flush()?;
        Ok(self.w)
    }
}

/// Buffered fragment sample: (data, duration, composition offset, sync).
type PendingSample = (Vec<u8>, u32, i32, bool);

/// Fragmented MP4 writer: an init segment (`ftyp` + `moov` with `mvex`) followed by
/// `moof`+`mdat` fragments. Samples are buffered until [`flush_fragment`](Self::flush_fragment).
pub struct FragmentedWriter<W: Write> {
    w: W,
    opts: WriterOptions,
    tracks: Vec<WTrack>,
    pending: Vec<Vec<PendingSample>>,
    next_dts: Vec<u64>,
    seq: u32,
    init_written: bool,
}

impl<W: Write> FragmentedWriter<W> {
    pub fn new(w: W, opts: WriterOptions) -> Self {
        FragmentedWriter { w, opts, tracks: Vec::new(), pending: Vec::new(), next_dts: Vec::new(), seq: 0, init_written: false }
    }

    /// Add a track (before the first fragment). PCM is not supported in fragments.
    pub fn add_track(&mut self, cfg: TrackConfig) -> Result<usize> {
        if self.init_written {
            return Err(Error::Mux("tracks must be added before the first fragment".into()));
        }
        if validate_track(&cfg)?.is_some() {
            return Err(Error::Mux("PCM is not supported by the fragmented writer".into()));
        }
        let handler = handler_of(&cfg.entry);
        self.tracks.push(WTrack {
            id: self.tracks.len() as u32 + 1,
            handler,
            pcm_frame_bytes: None,
            t: Tables::new(),
            cfg,
            tmcd_ref: None,
            tmcd_source: None,
            chap_ref: None,
        });
        self.pending.push(Vec::new());
        self.next_dts.push(0);
        Ok(self.tracks.len() - 1)
    }

    fn write_init(&mut self) -> Result<()> {
        let qt = self.opts.brand == Brand::Mov;
        let ts = self.opts.movie_timescale.max(1);
        let mut b = BoxBuf::new();
        write_ftyp(&mut b, self.opts.brand, &self.opts.compatible_brands)?;
        let m = b.start(b"moov");
        let created = self.opts.creation_time.unwrap_or(0);
        write_mvhd(&mut b, ts, created, 0, self.tracks.len() as u32 + 1);
        for t in &self.tracks {
            write_trak(&mut b, t, ts, created, qt, 0, false)?;
        }
        let mv = b.start(b"mvex");
        for t in &self.tracks {
            let x = b.start_full(b"trex", 0, 0);
            b.u32(t.id);
            b.u32(1);
            b.u32(0);
            b.u32(0);
            b.u32(0);
            b.end(x);
        }
        b.end(mv);
        write_udta(&mut b, &self.opts.metadata, &normalize_chapters(&self.opts.chapters, None), ts);
        b.end(m);
        self.w.write_all(&b.buf)?;
        self.init_written = true;
        Ok(())
    }

    /// Buffer a sample for the next fragment.
    pub fn write_sample(&mut self, track: usize, s: WriteSample) -> Result<()> {
        let p = self.pending.get_mut(track).ok_or(Error::NoSuchTrack(track))?;
        if s.data.len() > u32::MAX as usize {
            return Err(Error::Mux("sample larger than 4 GiB".into()));
        }
        p.push((s.data.to_vec(), s.duration, s.composition_offset, s.is_sync));
        Ok(())
    }

    fn build_moof(&self, data_offsets: &[i32]) -> Vec<u8> {
        let mut b = BoxBuf::new();
        let m = b.start(b"moof");
        let h = b.start_full(b"mfhd", 0, 0);
        b.u32(self.seq);
        b.end(h);
        for (i, t) in self.tracks.iter().enumerate() {
            let p = &self.pending[i];
            if p.is_empty() {
                continue;
            }
            let tf = b.start(b"traf");
            let h = b.start_full(b"tfhd", 0, 0x20000);
            b.u32(t.id);
            b.end(h);
            let h = b.start_full(b"tfdt", 1, 0);
            b.u64(self.next_dts[i]);
            b.end(h);
            let neg = p.iter().any(|s| s.2 < 0);
            let h = b.start_full(b"trun", neg as u8, 0x1 | 0x100 | 0x200 | 0x400 | 0x800);
            b.u32(p.len() as u32);
            b.i32(data_offsets[i]);
            for (d, dur, cto, sync) in p {
                b.u32(*dur);
                b.u32(d.len() as u32);
                b.u32(if *sync { 0x0200_0000 } else { 0x0101_0000 });
                b.i32(*cto);
            }
            b.end(h);
            b.end(tf);
        }
        b.end(m);
        b.buf
    }

    /// Write all buffered samples as one `moof` + `mdat` fragment (no-op if nothing is buffered).
    pub fn flush_fragment(&mut self) -> Result<()> {
        if !self.init_written {
            self.write_init()?;
        }
        if self.pending.iter().all(|p| p.is_empty()) {
            return Ok(());
        }
        self.seq += 1;
        let probe = self.build_moof(&vec![0; self.tracks.len()]);
        let data_len: u64 = self.pending.iter().flatten().map(|s| s.0.len() as u64).sum();
        let large = data_len + 8 > u32::MAX as u64;
        let hdr = if large { 16 } else { 8 };
        let mut offs = Vec::with_capacity(self.tracks.len());
        let mut acc = probe.len() as u64 + hdr;
        for p in &self.pending {
            offs.push(i32::try_from(acc).map_err(|_| Error::Mux("fragment too large".into()))?);
            acc += p.iter().map(|s| s.0.len() as u64).sum::<u64>();
        }
        let moof = self.build_moof(&offs);
        self.w.write_all(&moof)?;
        if large {
            self.w.write_all(&1u32.to_be_bytes())?;
            self.w.write_all(b"mdat")?;
            self.w.write_all(&(data_len + 16).to_be_bytes())?;
        } else {
            self.w.write_all(&((data_len + 8) as u32).to_be_bytes())?;
            self.w.write_all(b"mdat")?;
        }
        for (i, p) in self.pending.iter_mut().enumerate() {
            for (d, dur, _, _) in p.drain(..) {
                self.w.write_all(&d)?;
                self.next_dts[i] += dur as u64;
            }
        }
        Ok(())
    }

    /// Flush remaining samples and return the writer.
    pub fn finish(mut self) -> Result<W> {
        self.flush_fragment()?;
        self.w.flush()?;
        Ok(self.w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{AvcConfig, PcmConfig};
    use std::io::Cursor;

    fn avc_entry() -> SampleEntry {
        SampleEntry::avc(AvcConfig::new(vec![vec![0x67, 0x42, 0, 0x1E]], vec![vec![0x68, 0xCE]], 4), 64, 48)
    }

    /// The creation time a header box (`mvhd`, `tkhd`, `mdhd`) of `out` holds, and its version.
    fn header_time(out: &[u8], kind: &[u8; 4]) -> (u8, u64) {
        let at = out.windows(4).position(|w| w == kind).expect("header box") + 4;
        let v = out[at];
        let t = if v == 1 {
            u64::from_be_bytes(out[at + 4..at + 12].try_into().unwrap())
        } else {
            u64::from(u32::from_be_bytes(out[at + 4..at + 8].try_into().unwrap()))
        };
        (v, t)
    }

    /// Both writers store the creation time in the movie and every track (it used to be 0), past
    /// 2040 in the 64-bit header fields, and the fields after it still read back (craft-libs
    /// 82521b9c1).
    #[test]
    fn the_creation_time_reads_back_from_the_movie_and_its_tracks() {
        for created in [None, Some(1), Some(u64::from(u32::MAX)), Some(u64::from(u32::MAX) + 1)] {
            let mut opts = WriterOptions::new(Brand::Mp4);
            opts.creation_time = created;
            let config = TrackConfig::new(avc_entry(), 12800);
            let sample = WriteSample { data: &[1], duration: 512, composition_offset: 0, is_sync: true };
            let mut whole = Mp4Writer::new(Cursor::new(Vec::new()), opts.clone()).unwrap();
            whole.add_track(config.clone()).unwrap();
            whole.write_sample(0, sample).unwrap();
            let mut fragmented = FragmentedWriter::new(Vec::new(), opts);
            fragmented.add_track(config).unwrap();
            fragmented.write_sample(0, sample).unwrap();
            for out in [whole.finish().unwrap().into_inner(), fragmented.finish().unwrap()] {
                let f = crate::open(out.as_slice()).unwrap();
                assert_eq!(f.creation_time, created);
                let v1 = u8::from(created.is_some_and(|c| c > u64::from(u32::MAX)));
                for kind in [b"tkhd", b"mdhd"] {
                    assert_eq!(header_time(&out, kind), (v1, created.unwrap_or(0)), "{}", String::from_utf8_lossy(kind));
                }
                let t = &f.tracks[0];
                assert_eq!((f.timescale, t.id, t.timescale, t.duration, t.width), (1000, 1, 12800, 512, 64));
            }
        }
    }

    #[test]
    fn language_pack() {
        assert_eq!(pack_language("und"), 0x55C4);
        assert_eq!(pack_language("eng"), 0x15C7);
        assert_eq!(pack_language("EN"), 0x55C4);
    }

    #[test]
    fn simple_roundtrip_and_faststart() {
        for fast in [false, true] {
            let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
            let v = w.add_track(TrackConfig::new(avc_entry(), 12800)).unwrap();
            let pcm = PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 2, sample_rate: 48000.0 };
            let a = w.add_track(TrackConfig::new(SampleEntry::pcm(pcm), 48000)).unwrap();
            for i in 0..10u8 {
                let data = vec![i; 100 + i as usize];
                w.write_sample(v, WriteSample { data: &data, duration: 512, composition_offset: if i % 2 == 0 { 1024 } else { 0 }, is_sync: i % 5 == 0 })
                    .unwrap();
                w.write_sample(a, WriteSample { data: &[i; 400], duration: 0, composition_offset: 0, is_sync: true }).unwrap();
            }
            let out = if fast { w.finish_faststart() } else { w.finish() }.unwrap().into_inner();
            let f = crate::open(out.as_slice()).unwrap();
            assert_eq!(f.tracks.len(), 2);
            let t = &f.tracks[0];
            assert_eq!(t.samples.len(), 10);
            for (i, s) in t.samples.iter().enumerate() {
                assert_eq!(s.size as usize, 100 + i);
                assert_eq!(s.dts, 512 * i as i64);
                assert_eq!(s.is_sync, i % 5 == 0);
                assert_eq!(f.read_sample(out.as_slice(), 0, i).unwrap(), vec![i as u8; 100 + i]);
            }
            let at = &f.tracks[1];
            assert!(at.pcm_chunked);
            assert_eq!(at.samples.len(), 10);
            assert_eq!(at.samples[3].size, 400);
            assert_eq!(at.samples[3].duration, 100);
            assert_eq!(f.read_sample(out.as_slice(), 1, 3).unwrap(), vec![3u8; 400]);
            if fast {
                assert!(f.moov_offset < t.samples[0].offset);
            }
        }
    }

    /// A file with `mdat` bytes of media written by `Mp4Writer`, finished fast start through
    /// `finish`.
    fn faststart_file(mdat: usize, finish: impl FnOnce(Mp4Writer<Cursor<Vec<u8>>>) -> Result<Cursor<Vec<u8>>>) -> Result<Vec<u8>> {
        let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
        let v = w.add_track(TrackConfig::new(avc_entry(), 12800)).unwrap();
        let frame = 64 * 1024;
        for i in 0..mdat.div_ceil(frame) {
            let data: Vec<u8> = (0..frame).map(|b| (b * 7 + i * 13) as u8).collect();
            w.write_sample(v, WriteSample { data: &data, duration: 512, composition_offset: 0, is_sync: i % 10 == 0 }).unwrap();
        }
        finish(w).map(Cursor::into_inner)
    }

    /// The fast-start move reports its progress in bytes (0 first, the whole of it last, rising in
    /// steps of at most 1 MiB), writes the same file as without a reporter, and stops when the
    /// reporter says so (upstream craft-libs 96c232d46a).
    #[test]
    fn faststart_reports_progress_and_can_be_stopped() {
        let size = 3 * (1 << 20) + 12_345;
        let plain = faststart_file(size, |w| w.finish_faststart()).unwrap();
        let mut seen: Vec<(u64, u64)> = Vec::new();
        let reported = faststart_file(size, |w| {
            w.finish_faststart_with_progress(|moved, total| {
                seen.push((moved, total));
                true
            })
        })
        .unwrap();
        assert!(reported == plain, "the progress does not change the file");
        let total = seen[0].1;
        assert!(total >= size as u64, "{seen:?}");
        assert_eq!(seen.first(), Some(&(0, total)));
        assert_eq!(seen.last(), Some(&(total, total)));
        assert!(seen.iter().all(|s| s.1 == total));
        assert!(seen.windows(2).all(|w| w[1].0 > w[0].0 && w[1].0 - w[0].0 <= 1 << 20), "{seen:?}");
        assert_eq!(seen.len() as u64, total.div_ceil(1 << 20) + 1);
        let f = crate::open(reported.as_slice()).unwrap();
        assert!(f.moov_offset < f.tracks[0].samples[0].offset);

        // stopped part of the way: an error that says so, and nothing more is moved
        let mut calls = 0;
        let r = faststart_file(size, |w| {
            w.finish_faststart_with_progress(|_, _| {
                calls += 1;
                calls < 3
            })
        });
        assert!(matches!(r, Err(Error::Stopped)), "{:?}", r.as_ref().map(Vec::len));
        assert_eq!(calls, 3);
        // stopped before anything moved
        assert!(matches!(faststart_file(size, |w| w.finish_faststart_with_progress(|_, _| false)), Err(Error::Stopped)));
        // the answer to the last report does not matter: the move is done
        let last = faststart_file(size, |w| w.finish_faststart_with_progress(|moved, total| moved < total)).unwrap();
        assert!(last == plain);
    }

    #[test]
    fn fragmented_roundtrip() {
        let mut w = FragmentedWriter::new(Vec::new(), WriterOptions::new(Brand::Mp4));
        let v = w.add_track(TrackConfig::new(avc_entry(), 1000)).unwrap();
        for i in 0..6u8 {
            w.write_sample(v, WriteSample { data: &[i; 10], duration: 40, composition_offset: -(i as i32 % 2), is_sync: i % 3 == 0 }).unwrap();
            if i % 3 == 2 {
                w.flush_fragment().unwrap();
            }
        }
        let out = w.finish().unwrap();
        let f = crate::open(out.as_slice()).unwrap();
        assert!(f.fragmented);
        assert_eq!(f.fragment_count, 2);
        let t = &f.tracks[0];
        assert_eq!(t.samples.len(), 6);
        for (i, s) in t.samples.iter().enumerate() {
            assert_eq!(s.dts, 40 * i as i64);
            assert_eq!(s.pts, s.dts - (i as i64 % 2));
            assert_eq!(s.is_sync, i % 3 == 0);
            assert_eq!(f.read_sample(out.as_slice(), 0, i).unwrap(), vec![i as u8; 10]);
        }
        assert_eq!(t.sync_sample_before(5), 3);
    }

    /// `roll_distance` puts every sample in one `roll` group; without it, or without samples,
    /// the track has no sample group.
    #[test]
    fn roll_distance_is_a_sample_group_over_every_sample() {
        let file = |roll: Option<i16>, samples: u32| {
            let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
            let mut cfg = TrackConfig::new(SampleEntry::aac(vec![0x11, 0x90], 2, 48_000), 48_000);
            cfg.roll_distance = roll;
            let t = w.add_track(cfg).unwrap();
            for _ in 0..samples {
                w.write_sample(t, WriteSample { data: &[0; 8], duration: 1024, composition_offset: 0, is_sync: true }).unwrap();
            }
            w.finish().unwrap().into_inner()
        };
        let out = file(Some(-1), 5);
        let f = crate::open(out.as_slice()).unwrap();
        let groups = &f.tracks[0].sample_groups;
        assert_eq!(groups.len(), 1);
        assert_eq!((groups[0].grouping_type, groups[0].runs.as_slice()), (crate::FourCc(*b"roll"), [(5, 1)].as_slice()));
        assert_eq!(groups[0].descriptions, [(-1i16).to_be_bytes().to_vec()]);
        assert_eq!(f.tracks[0].samples.len(), 5);
        for out in [file(None, 5), file(Some(-1), 0)] {
            assert!(crate::open(out.as_slice()).unwrap().tracks[0].sample_groups.is_empty());
        }
    }

    fn chaptered(brand: Brand, chapters: Vec<Chapter>, fast: bool) -> Vec<u8> {
        let mut opts = WriterOptions::new(brand);
        opts.chapters = chapters;
        let mut w = Mp4Writer::new(Cursor::new(Vec::new()), opts).unwrap();
        let v = w.add_track(TrackConfig::new(avc_entry(), 12800)).unwrap();
        // 100 frames of 512 / 12800 s = 4 s
        for i in 0..100u32 {
            w.write_sample(v, WriteSample { data: &[1, 2, 3], duration: 512, composition_offset: 0, is_sync: i % 25 == 0 }).unwrap();
        }
        if fast { w.finish_faststart() } else { w.finish() }.unwrap().into_inner()
    }

    fn ch(start: u64, title: &str) -> Chapter {
        Chapter { start, title: title.into() }
    }

    #[test]
    fn chapters_are_written_as_quicktime_track_and_chpl() {
        for brand in [Brand::Mp4, Brand::Mov] {
            for fast in [false, true] {
                let out = chaptered(brand, vec![ch(2500, "Zwei"), ch(0, "Eins"), ch(1000, "日本語")], fast);
                let f = crate::open(out.as_slice()).unwrap();
                let want = vec![ch(0, "Eins"), ch(1000, "日本語"), ch(2500, "Zwei")];
                assert_eq!(f.chpl_chapters, want, "{brand:?} chpl");
                assert_eq!(f.read_chapters(out.as_slice()).unwrap(), want, "{brand:?} chapter track");
                // the text track: disabled, referenced by the video track's tref/chap, lasting the movie
                assert_eq!(f.tracks.len(), 2);
                let t = &f.tracks[1];
                assert_eq!(t.handler, b"text");
                assert!(!t.enabled);
                assert_eq!(f.tracks[0].references, vec![(crate::FourCc(*b"chap"), vec![t.id])]);
                let durs: Vec<u32> = t.samples.iter().map(|s| s.duration).collect();
                assert_eq!(durs, vec![1000, 1500, 1500]);
                assert_eq!(f.duration, 4000);
                // the video still reads back
                assert_eq!(f.tracks[0].samples.len(), 100);
                assert_eq!(f.read_sample(out.as_slice(), 0, 99).unwrap(), vec![1, 2, 3]);
            }
        }
    }

    /// A file without chapters is written exactly as before: no text track, no `chpl`, no `tref`.
    #[test]
    fn no_chapters_no_chapter_boxes() {
        let out = chaptered(Brand::Mp4, Vec::new(), false);
        assert!(!out.windows(4).any(|w| w == b"chpl" || w == b"tref" || w == b"text"));
        let f = crate::open(out.as_slice()).unwrap();
        assert_eq!(f.tracks.len(), 1);
        assert!(f.chpl_chapters.is_empty() && f.read_chapters(out.as_slice()).unwrap().is_empty());
    }

    #[test]
    fn a_late_first_chapter_is_placed_by_an_empty_edit() {
        let out = chaptered(Brand::Mp4, vec![ch(1500, "Later"), ch(3000, "End")], false);
        let f = crate::open(out.as_slice()).unwrap();
        let t = &f.tracks[1];
        assert_eq!(t.edits.len(), 2);
        assert_eq!(t.edits[0].media_time, -1);
        assert_eq!(t.edits[0].segment_duration, 1500);
        assert_eq!(f.read_chapters(out.as_slice()).unwrap(), vec![ch(1500, "Later"), ch(3000, "End")]);
        assert_eq!(f.chpl_chapters, vec![ch(1500, "Later"), ch(3000, "End")]);
        // the movie is as long as before
        assert_eq!(f.duration, 4000);
    }

    /// The media time (chapter track timescale) of `movie` ticks.
    fn chapter_media_time(f: &crate::Mp4File, movie: u64) -> i64 {
        (u128::from(movie) * u128::from(f.tracks[1].timescale) / u128::from(f.timescale)) as i64
    }

    #[test]
    fn chapters_are_clipped_to_the_chapter_tracks_edit() {
        let out = chaptered(Brand::Mp4, vec![ch(0, "A"), ch(1000, "B"), ch(2000, "C"), ch(3000, "D")], false);
        let mut f = crate::open(out.as_slice()).unwrap();
        // the edit starts inside B and ends inside C: A and D are outside, B begins at zero
        let from = chapter_media_time(&f, 1500);
        f.tracks[1].edits = vec![crate::Edit { segment_duration: 1000, media_time: from, media_rate: 0x0001_0000 }];
        f.tracks[1].edit_offset = -from;
        assert_eq!(f.read_chapters(out.as_slice()).unwrap(), vec![ch(0, "B"), ch(500, "C")]);
    }

    #[test]
    fn chapters_come_from_an_enabled_track_only() {
        let out = chaptered(Brand::Mp4, vec![ch(0, "Track"), ch(1000, "Two")], false);
        let mut f = crate::open(out.as_slice()).unwrap();
        f.chpl_chapters = vec![ch(0, "Nero")];
        assert_eq!(f.read_chapters(out.as_slice()).unwrap()[0].title, "Track");
        for t in f.tracks.iter_mut().filter(|t| t.references.iter().any(|(k, _)| k == b"chap")) {
            t.enabled = false;
        }
        assert_eq!(f.read_chapters(out.as_slice()).unwrap(), vec![ch(0, "Nero")]);
        // a reference to a track that is not there falls back to chpl too
        let mut g = crate::open(out.as_slice()).unwrap();
        g.chpl_chapters = vec![ch(0, "Nero")];
        g.tracks[0].references = vec![(crate::FourCc(*b"chap"), vec![99])];
        assert_eq!(g.read_chapters(out.as_slice()).unwrap(), vec![ch(0, "Nero")]);
    }

    #[test]
    fn a_hostile_chapter_sample_is_cut_and_read_only_in_part() {
        let mut out = chaptered(Brand::Mp4, vec![ch(0, "A"), ch(1000, "B")], false);
        let mut f = crate::open(out.as_slice()).unwrap();
        let offset = out.len() as u64;
        out.extend_from_slice(&3000u16.to_be_bytes());
        out.extend_from_slice(&[b'x'; 3000]);
        // a long title is cut, and a declared size past the end of the file reads only what is needed
        f.tracks[1].samples[0].offset = offset;
        f.tracks[1].samples[0].size = 3002;
        f.tracks[1].samples[1].offset = offset;
        f.tracks[1].samples[1].size = u32::MAX;
        out.extend_from_slice(&[0; 4098]);
        let v = f.read_chapters(out.as_slice()).unwrap();
        assert_eq!(v.len(), 2);
        assert!(v.iter().all(|c| c.title.len() == crate::MAX_CHAPTER_TITLE_BYTES), "{:?}", v[0].title.len());
        // a sample past the end of the file is an error, not a panic
        f.tracks[1].samples[0].offset = u64::MAX - 1;
        assert!(f.read_chapters(out.as_slice()).is_err());
    }

    /// A title longer than the part of the sample that is read keeps its first bytes, in either encoding.
    #[test]
    fn a_title_longer_than_the_sample_read_keeps_its_start() {
        let declared = |title: &[u8]| {
            let mut sample = (title.len() as u16).to_be_bytes().to_vec();
            sample.extend_from_slice(title);
            sample
        };
        let utf16 = |bom: [u8; 2], unit: fn(u16) -> [u8; 2]| {
            let mut t = bom.to_vec();
            t.extend(std::iter::repeat_n(unit(0x00E9), 3000).flatten());
            t
        };
        let cases = [
            (declared(&vec![b'x'; 4097]), "x".repeat(crate::MAX_CHAPTER_TITLE_BYTES)),
            // 255 bytes of two-byte characters is cut back to a whole character
            (declared("é".repeat(10_000).as_bytes()), "é".repeat(127)),
            (declared(&utf16([0xFE, 0xFF], u16::to_be_bytes)), "é".repeat(127)),
            (declared(&utf16([0xFF, 0xFE], u16::to_le_bytes)), "é".repeat(127)),
        ];
        for (sample, want) in cases {
            let mut out = chaptered(Brand::Mp4, vec![ch(0, "A"), ch(1000, "B")], false);
            let mut f = crate::open(out.as_slice()).unwrap();
            f.tracks[1].samples[0].offset = out.len() as u64;
            f.tracks[1].samples[0].size = sample.len() as u32;
            out.extend_from_slice(&sample);
            assert_eq!(f.read_chapters(out.as_slice()).unwrap()[0].title, want);
        }
    }

    /// A sample whose whole length was read but declares more than it holds is still no title.
    #[test]
    fn a_short_sample_declaring_a_longer_title_has_no_title() {
        let mut out = chaptered(Brand::Mp4, vec![ch(0, "A"), ch(1000, "B")], false);
        let mut f = crate::open(out.as_slice()).unwrap();
        f.tracks[1].samples[0].offset = out.len() as u64;
        f.tracks[1].samples[0].size = 3;
        out.extend_from_slice(&[0, 9, b'a']);
        assert_eq!(f.read_chapters(out.as_slice()).unwrap()[0].title, "");
    }

    #[test]
    fn hostile_chapters_do_not_break_the_file() {
        let long = "x".repeat(10_000);
        let chapters = vec![ch(0, ""), ch(0, "dup"), ch(4000, "at the end"), ch(u64::MAX, "far"), ch(10, &long), ch(20, "a\0b\nc")];
        let out = chaptered(Brand::Mov, chapters, true);
        let f = crate::open(out.as_slice()).unwrap();
        let got = f.read_chapters(out.as_slice()).unwrap();
        assert_eq!(got.iter().map(|c| c.start).collect::<Vec<_>>(), vec![0, 10, 20]);
        assert_eq!(got[0].title, "");
        assert_eq!(got[1].title.len(), crate::MAX_CHAPTER_TITLE_BYTES);
        assert_eq!(got[2].title, "a b c");
        assert_eq!(f.chpl_chapters, got);
        // all chapters past the end: no chapter track, no chpl
        let out = chaptered(Brand::Mp4, vec![ch(9000, "gone")], false);
        let f = crate::open(out.as_slice()).unwrap();
        assert_eq!(f.tracks.len(), 1);
        assert!(f.chpl_chapters.is_empty() && f.read_chapters(out.as_slice()).unwrap().is_empty());
        // over the cap
        let many: Vec<Chapter> = (0..1000).map(|i| ch(i * 3, "c")).collect();
        let out = chaptered(Brand::Mp4, many, false);
        let f = crate::open(out.as_slice()).unwrap();
        assert_eq!(f.read_chapters(out.as_slice()).unwrap().len(), crate::MAX_CHAPTERS);
        assert_eq!(f.chpl_chapters.len(), crate::MAX_CHAPTERS);
    }

    /// Chapters with no video or audio track to reference them are still listed in `chpl`.
    #[test]
    fn chapters_without_a_host_track_are_chpl_only() {
        let mut opts = WriterOptions::new(Brand::Mov);
        opts.chapters = vec![ch(0, "a")];
        let mut w = Mp4Writer::new(Cursor::new(Vec::new()), opts).unwrap();
        let entry = SampleEntry {
            format: crate::FourCc(*b"meta"),
            data_reference_index: 1,
            codec: CodecConfig::Unknown { fourcc: crate::FourCc(*b"meta"), raw: vec![0, 0, 0, 0, 0, 0, 0, 1] },
            video: None,
            audio: None,
            bitrate: None,
        };
        let t = w.add_track(TrackConfig::new(entry, 1000)).unwrap();
        w.write_sample(t, WriteSample { data: &[1], duration: 40, composition_offset: 0, is_sync: true }).unwrap();
        let out = w.finish().unwrap().into_inner();
        let f = crate::open(out.as_slice()).unwrap();
        assert_eq!(f.tracks.len(), 1);
        assert_eq!(f.read_chapters(out.as_slice()).unwrap(), vec![ch(0, "a")]);
    }

    #[test]
    fn chapter_track_samples_cannot_be_written_by_hand() {
        let mut opts = WriterOptions::new(Brand::Mp4);
        opts.chapters = vec![ch(0, "a")];
        let mut w = Mp4Writer::new(Cursor::new(Vec::new()), opts).unwrap();
        let v = w.add_track(TrackConfig::new(avc_entry(), 1000)).unwrap();
        w.write_sample(v, WriteSample { data: &[1], duration: 40, composition_offset: 0, is_sync: true }).unwrap();
        assert!(w.write_sample(5, WriteSample { data: &[1], duration: 40, composition_offset: 0, is_sync: true }).is_err());
        let out = w.finish().unwrap().into_inner();
        assert_eq!(crate::open(out.as_slice()).unwrap().chpl_chapters, vec![ch(0, "a")]);
    }

    #[test]
    fn fragmented_files_carry_chpl() {
        let mut opts = WriterOptions::new(Brand::Mp4);
        opts.chapters = vec![ch(40, "b"), ch(0, "a")];
        let mut w = FragmentedWriter::new(Vec::new(), opts);
        let v = w.add_track(TrackConfig::new(avc_entry(), 1000)).unwrap();
        w.write_sample(v, WriteSample { data: &[1], duration: 80, composition_offset: 0, is_sync: true }).unwrap();
        let out = w.finish().unwrap();
        assert_eq!(crate::open(out.as_slice()).unwrap().chpl_chapters, vec![ch(0, "a"), ch(40, "b")]);
    }

    /// Truncated and bit-flipped chaptered files never panic the reader, and what it reads stays
    /// within the limits.
    #[test]
    fn damaged_chaptered_files_never_panic() {
        let out = chaptered(Brand::Mov, vec![ch(0, "One"), ch(1000, "Two"), ch(2500, "Three")], true);
        let check = |data: &[u8]| {
            if let Ok(f) = crate::open(data) {
                assert!(f.chpl_chapters.len() <= crate::MAX_CHAPTERS);
                if let Ok(v) = f.read_chapters(data) {
                    assert!(v.len() <= crate::MAX_CHAPTERS);
                    assert!(v.iter().all(|c| c.title.len() <= crate::MAX_CHAPTER_TITLE_BYTES));
                }
            }
        };
        for cut in 0..out.len() {
            check(&out[..cut]);
        }
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..2000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let mut m = out.clone();
            let at = (seed % m.len() as u64) as usize;
            m[at] ^= 1 << (seed >> 61);
            check(&m);
        }
    }

    /// An Apple Log ProRes track keeps its `logs` identifier through a MOV, and a track whose
    /// identifier the reader would not accept is refused when it is added, before any sample.
    #[test]
    fn a_log_transfer_function_survives_the_muxer() {
        let mut entry = SampleEntry::prores(crate::FourCc(*b"apch"), 64, 64);
        entry.video.as_mut().unwrap().log_transfer_function = Some("com.apple.rec2020.apple-log".into());
        let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
        let v = w.add_track(TrackConfig::new(entry.clone(), 25)).unwrap();
        w.write_sample(v, WriteSample { data: &[1; 16], duration: 1, composition_offset: 0, is_sync: true }).unwrap();
        let out = w.finish().unwrap().into_inner();
        let f = crate::open(out.as_slice()).unwrap();
        assert_eq!(f.tracks[0].video().unwrap().log_transfer_function.as_deref(), Some("com.apple.rec2020.apple-log"));
        let mut bad = entry;
        bad.video.as_mut().unwrap().log_transfer_function = Some(String::new());
        let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
        assert!(matches!(w.add_track(TrackConfig::new(bad, 25)), Err(Error::Mux(_))));
    }

    /// The compatible brands of a file's `ftyp`.
    fn brands_of(out: &[u8]) -> Vec<[u8; 4]> {
        let size = u32::from_be_bytes(out[0..4].try_into().unwrap()) as usize;
        assert_eq!(&out[4..8], b"ftyp");
        let (brands, rest) = out[16..size].as_chunks::<4>();
        assert!(rest.is_empty());
        brands.to_vec()
    }

    #[test]
    fn ftyp_appends_custom_compatible_brands_without_duplicates() {
        let mut opts = WriterOptions::new(Brand::Mp4);
        opts.compatible_brands = vec![crate::FourCc(*b"av01"), crate::FourCc(*b"isom"), crate::FourCc(*b"av01")];
        let mut w = Mp4Writer::new(Cursor::new(Vec::new()), opts.clone()).unwrap();
        let v = w.add_track(TrackConfig::new(avc_entry(), 1000)).unwrap();
        w.write_sample(v, WriteSample { data: &[1; 4], duration: 40, composition_offset: 0, is_sync: true }).unwrap();
        let out = w.finish().unwrap().into_inner();
        assert_eq!(brands_of(&out), [*b"isom", *b"iso2", *b"avc1", *b"mp41", *b"mp42", *b"av01"]);
        // the reader sees them, and the media still reads
        let f = crate::open(out.as_slice()).unwrap();
        assert_eq!(f.compatible_brands.last(), Some(&crate::FourCc(*b"av01")));
        assert_eq!(f.read_sample(out.as_slice(), 0, 0).unwrap(), [1; 4]);
        // the fragmented writer's init segment too
        let mut w = FragmentedWriter::new(Vec::new(), opts);
        let v = w.add_track(TrackConfig::new(avc_entry(), 1000)).unwrap();
        w.write_sample(v, WriteSample { data: &[1; 4], duration: 40, composition_offset: 0, is_sync: true }).unwrap();
        assert_eq!(brands_of(&w.finish().unwrap()).last(), Some(b"av01"));
        // without extra brands the box is as before
        let w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
        assert_eq!(brands_of(&w.finish().unwrap().into_inner()), [*b"qt  "]);
    }

    /// Too many distinct extra brands are refused before anything is written; repeats do not count.
    #[test]
    fn too_many_compatible_brands_are_refused() {
        let many = |n: u32| (0..n).map(|i| crate::FourCc(i.to_be_bytes())).collect::<Vec<_>>();
        let mut opts = WriterOptions::new(Brand::Mp4);
        opts.compatible_brands = many(MAX_EXTRA_BRANDS as u32);
        assert!(Mp4Writer::new(Cursor::new(Vec::new()), opts.clone()).is_ok());
        opts.compatible_brands.extend(many(MAX_EXTRA_BRANDS as u32));
        assert!(Mp4Writer::new(Cursor::new(Vec::new()), opts.clone()).is_ok(), "repeats are written once");
        opts.compatible_brands.push(crate::FourCc(*b"zzzz"));
        let mut sink = Cursor::new(Vec::new());
        assert!(matches!(Mp4Writer::new(&mut sink, opts.clone()), Err(Error::Mux(_))));
        assert!(sink.get_ref().is_empty());
        let mut w = FragmentedWriter::new(Vec::new(), opts);
        w.add_track(TrackConfig::new(avc_entry(), 1000)).unwrap();
        assert!(matches!(w.finish(), Err(Error::Mux(_))));
    }

    /// The 2^32nd sample of a track is refused before it is written: `stsz` and `stss` count in
    /// 32 bits (a sync sample past it used to overflow its number).
    #[test]
    fn a_track_holds_at_most_u32_max_samples() {
        let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
        let v = w.add_track(TrackConfig::new(avc_entry(), 12800)).unwrap();
        let sample = |data| WriteSample { data, duration: 512, composition_offset: 0, is_sync: true };
        w.tracks[v].t.sample_count = u64::from(u32::MAX) - 1;
        w.write_sample(v, sample(&[1, 2, 3])).unwrap();
        assert_eq!(w.tracks[v].t.sync.last(), Some(&u32::MAX));
        let pos = w.pos;
        let e = w.write_sample(v, sample(&[4, 5, 6])).unwrap_err().to_string();
        assert!(e.contains("2^32 - 1 samples"), "{e}");
        assert_eq!((w.pos, w.tracks[v].t.sample_count), (pos, u64::from(u32::MAX)), "a refused sample leaves the file as it was");
        // PCM counts frames: a chunk of more frames than are left is refused whole
        let pcm = PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 1, sample_rate: 48000.0 };
        let a = w.add_track(TrackConfig::new(SampleEntry::pcm(pcm), 48000)).unwrap();
        w.tracks[a].t.sample_count = u64::from(u32::MAX) - 1;
        let e = w.write_sample(a, WriteSample { data: &[0; 4], duration: 1, composition_offset: 0, is_sync: true }).unwrap_err().to_string();
        assert!(e.contains("2^32 - 1 samples"), "{e}");
        w.write_sample(a, WriteSample { data: &[0; 2], duration: 1, composition_offset: 0, is_sync: true }).unwrap();
    }

    /// A writer positioned where the header's end would pass `u64::MAX` is refused, not overflowed.
    #[test]
    fn a_writer_at_the_end_of_the_position_range_is_refused() {
        for back in [0, 1, 10, 27] {
            let mut bytes = [0u8; 8];
            let mut sink = Cursor::new(&mut bytes[..]);
            sink.set_position(u64::MAX - back);
            assert!(matches!(Mp4Writer::new(sink, WriterOptions::new(Brand::Mp4)), Err(Error::Mux(_))), "{back} before the end");
        }
    }

    /// A writer that keeps taking bytes where positions end makes writing fail, not overflow, and
    /// the refused sample is not written.
    #[test]
    fn samples_past_the_last_position_are_refused() {
        struct Endless(u64);
        impl Write for Endless {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.0 = self.0.wrapping_add(data.len() as u64);
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl Seek for Endless {
            fn seek(&mut self, _: SeekFrom) -> std::io::Result<u64> {
                Ok(self.0)
            }
        }
        let mut w = Mp4Writer::new(Endless(u64::MAX - 100), WriterOptions::new(Brand::Mp4)).unwrap();
        let v = w.add_track(TrackConfig::new(avc_entry(), 1000)).unwrap();
        let sample = WriteSample { data: &[0; 40], duration: 40, composition_offset: 0, is_sync: true };
        w.write_sample(v, sample).unwrap();
        let before = w.w.0;
        assert!(matches!(w.write_sample(v, sample), Err(Error::Mux(_))));
        assert_eq!(w.w.0, before, "nothing of the refused sample was written");
        // finishing past the end is refused too (the moov does not fit)
        assert!(matches!(w.finish(), Err(Error::Mux(_))));
    }

    /// A file begun in the middle of a writer is a file from there: its chunk offsets count from
    /// its own first byte, with `moov` at the end or in front, a timecode track and chapters.
    #[test]
    fn a_file_begun_mid_writer_has_offsets_from_its_start() {
        let file = |prefix: usize, faststart: bool| {
            let mut sink = Cursor::new(vec![0xAA; prefix]);
            sink.set_position(prefix as u64);
            let mut opts = WriterOptions::new(Brand::Mov);
            opts.chapters = vec![Chapter { start: 0, title: "one".into() }];
            let mut w = Mp4Writer::new(sink, opts).unwrap();
            let v = w.add_track(TrackConfig::new(avc_entry(), 1000)).unwrap();
            let tc = TimecodeConfig { timescale: 1000, frame_duration: 40, frames_per_second: 25, ..Default::default() };
            w.add_timecode_track(v, tc, 7).unwrap();
            for i in 0..4u8 {
                w.write_sample(v, WriteSample { data: &[i + 1; 10], duration: 40, composition_offset: 0, is_sync: true }).unwrap();
            }
            let out = if faststart { w.finish_faststart() } else { w.finish() }.unwrap();
            assert_eq!(out.position(), out.get_ref().len() as u64);
            out.into_inner()
        };
        for faststart in [false, true] {
            let (plain, offset) = (file(0, faststart), file(100, faststart));
            assert!(offset[..100].iter().all(|&b| b == 0xAA));
            assert!(offset[100..] == plain, "faststart {faststart}");
            let f = crate::open(plain.as_slice()).unwrap();
            assert_eq!(f.tracks.len(), 3);
            for i in 0..4 {
                assert_eq!(f.read_sample(plain.as_slice(), 0, i).unwrap(), vec![i as u8 + 1; 10]);
            }
            assert_eq!(f.read_sample(plain.as_slice(), 1, 0).unwrap(), 7u32.to_be_bytes());
            assert_eq!(f.read_chapters(plain.as_slice()).unwrap(), vec![Chapter { start: 0, title: "one".into() }]);
        }
    }
}
