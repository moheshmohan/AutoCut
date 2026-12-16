//! Demuxer: parses box structure lazily (headers + `moov`/`moof` only) and builds per-track sample tables.

use crate::bytes::{Cur, FourCc, boxes, find, parse_box_header};
use crate::codec::{CodecConfig, SampleEntry, parse_sample_entry};
use crate::error::{Error, Result, invalid};
use crate::source::ByteSource;
use std::collections::HashMap;

/// Hard cap on the sample count of the whole file, all tracks and fragments (after PCM chunk merging).
const MAX_SAMPLES: usize = 1 << 26;

/// Seconds from 1904-01-01, where the creation times of ISO BMFF and QuickTime files count from, to
/// 1970-01-01, where Unix time does.
pub const SECONDS_FROM_1904_TO_1970: u64 = 2_082_844_800;
/// Bytes of file each sample needs beyond the first `MIN_SAMPLE_ALLOWANCE` samples. A [`Sample`]
/// takes 40 bytes of memory and a constant-size `stsz` or a `trun` without per-sample fields
/// describes one in a byte or none, so without this a file could make the sample tables about
/// 40 times its own size. A table-backed sample has a 4-byte `stsz` or `trun` entry.
const FILE_BYTES_PER_SAMPLE: u64 = 4;
/// Samples any file may hold, however short: 40 MiB of sample tables.
const MIN_SAMPLE_ALLOWANCE: usize = 1 << 20;
/// Hard cap on the size of an in-memory `moov`/`moof` box.
const MAX_HEADER_BOX: u64 = 1 << 30;
/// Largest sample built from a PCM chunk; larger chunks are split. Writers that put a whole
/// recording in one chunk would otherwise give samples past `u32::MAX` bytes.
const PCM_MAX_SAMPLE_BYTES: u64 = 1 << 24;

/// Frames in one piece of a split PCM chunk: whole units, at most `PCM_MAX_SAMPLE_BYTES`.
fn pcm_piece_frames(unit: u64, unit_bytes: u64) -> u64 {
    (PCM_MAX_SAMPLE_BYTES / unit_bytes.max(1)).max(1).saturating_mul(unit)
}

/// What is left of the file-wide limits while tracks and fragments are parsed.
struct SampleBudget {
    /// Samples (what the file's length allows, at most `MAX_SAMPLES`, minus those already built).
    samples: usize,
    /// Bytes of file for samples whose count no table entry backs (constant-size `stsz`, `trun`
    /// without per-sample fields). Each such sample claims at least one byte, so a file can't
    /// describe more of them than it has bytes, however many tracks or fragments repeat the claim.
    implied_bytes: u64,
}

impl SampleBudget {
    fn new(file_len: u64) -> Self {
        let by_len = usize::try_from(file_len / FILE_BYTES_PER_SAMPLE).unwrap_or(usize::MAX);
        Self { samples: by_len.clamp(MIN_SAMPLE_ALLOWANCE, MAX_SAMPLES), implied_bytes: file_len }
    }

    fn take(&mut self, n: usize) -> Result<()> {
        self.samples = self.samples.checked_sub(n).ok_or(Error::TooLarge("sample count"))?;
        Ok(())
    }
}

/// One sample (access unit) of a track, in the track's media timescale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Sample {
    /// Absolute byte offset in the file.
    pub offset: u64,
    pub size: u32,
    /// Decode timestamp (raw media time, edit lists not applied).
    pub dts: i64,
    /// Presentation timestamp = dts + composition offset (raw media time).
    pub pts: i64,
    pub duration: u32,
    pub is_sync: bool,
    /// 1-based index into [`Track::entries`].
    pub description_index: u32,
}

/// One edit list entry (`elst`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edit {
    /// Duration of this edit in the movie timescale.
    pub segment_duration: u64,
    /// Start time within the media (track timescale); `-1` marks an empty edit.
    pub media_time: i64,
    /// Media rate as 16.16 fixed point (0x0001_0000 = normal speed, 0 = dwell).
    pub media_rate: i32,
}

/// Broad classification of a track by its handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
    Timecode,
    Subtitle,
    Other,
}

/// A sample-to-group mapping (`sbgp`) with the matching descriptions (`sgpd`) kept raw.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SampleGroup {
    pub grouping_type: FourCc,
    /// (sample_count, group_description_index) runs.
    pub runs: Vec<(u32, u32)>,
    /// Raw description entries from `sgpd`.
    pub descriptions: Vec<Vec<u8>>,
}

/// A demuxed track.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub id: u32,
    pub kind: TrackKind,
    pub handler: FourCc,
    pub handler_name: String,
    /// Track title from `trak/udta/name` (the stream `title` ffmpeg and OBS write, or a 3GP
    /// `tnam` / `titl`), when the file carries one: distinct from the handler name, which is
    /// usually a stock string like `SoundHandler` on every track.
    pub name: Option<String>,
    /// Media timescale (`mdhd`).
    pub timescale: u32,
    /// Media duration in the media timescale (`mdhd`; for fragmented files, at least that of the
    /// samples, and for one cut short, up to where the samples it holds stop being shown).
    pub duration: u64,
    /// Track duration in the movie timescale (`tkhd`).
    pub tkhd_duration: u64,
    /// ISO 639-2/T language code (e.g. `und`, `eng`).
    pub language: String,
    /// `tkhd` presentation size (16.16 fixed point converted to integer pixels, rounded down).
    pub width: u32,
    pub height: u32,
    pub enabled: bool,
    pub alternate_group: u16,
    /// `tkhd` volume (8.8 fixed point).
    pub volume: i16,
    /// `tkhd` transformation matrix.
    pub matrix: [i32; 9],
    pub entries: Vec<SampleEntry>,
    pub samples: Vec<Sample>,
    pub edits: Vec<Edit>,
    /// Offset to add to raw pts to get presentation time (track timescale), derived from the
    /// leading empty edits and the first non-empty edit's `media_time`.
    pub edit_offset: i64,
    /// Track references (`tref`): (type, track ids).
    pub references: Vec<(FourCc, Vec<u32>)>,
    /// Raw `sdtp` bytes (one per sample) if present.
    pub sdtp: Vec<u8>,
    pub sample_groups: Vec<SampleGroup>,
    /// True if uncompressed audio samples were merged into one [`Sample`] per chunk.
    pub pcm_chunked: bool,
    /// The Spherical Video V1 `uuid` box of the track, read.
    pub spherical_v1: Option<crate::spherical::SphericalV1>,
    sync_index: Vec<u32>,
    pts_order: Vec<u32>,
}

impl Track {
    /// The first sample entry's codec configuration.
    pub fn codec(&self) -> Option<&CodecConfig> {
        self.entries.first().map(|e| &e.codec)
    }
    pub fn video(&self) -> Option<&crate::codec::VideoParams> {
        self.entries.first().and_then(|e| e.video.as_ref())
    }
    /// Clockwise quarter turns (0–3) the `tkhd` matrix applies for display, or None when it is not
    /// a pure 0/90/180/270° rotation (mirrored, scaled or sheared — left to the caller).
    ///
    /// ISO/IEC 14496-12 §8.3.2: a sample point (p, q) is displayed at p′ = a·p + c·q + x,
    /// q′ = b·p + d·q + y for the matrix {a, b, u, c, d, v, x, y, w}, with y pointing down. So
    /// {0, 1, −1, 0} sends the top row to the right-hand column (90° clockwise — iPhone portrait
    /// video), {−1, 0, 0, −1} is 180° and {0, −1, 1, 0} is 270°. Only the signs matter: a·d − b·c
    /// carries the scale, which the presentation size already reflects.
    pub fn display_rotation(&self) -> Option<u8> {
        let [a, b, _, c, d, _, _, _, _] = self.matrix;
        match (a.signum(), b.signum(), c.signum(), d.signum()) {
            (1, 0, 0, 1) => Some(0),
            (0, 1, -1, 0) => Some(1),
            (-1, 0, 0, -1) => Some(2),
            (0, -1, 1, 0) => Some(3),
            _ => None,
        }
    }
    pub fn audio(&self) -> Option<&crate::codec::AudioParams> {
        self.entries.first().and_then(|e| e.audio.as_ref())
    }
    /// Presentation (edit-adjusted) pts of sample `i`.
    pub fn presentation_pts(&self, i: usize) -> Option<i64> {
        self.samples.get(i).map(|s| s.pts.saturating_add(self.edit_offset))
    }
    /// Index of the sample being presented at raw media time `pts` (the last sample, in
    /// presentation order, whose pts is ≤ `pts`; the first sample if `pts` precedes all).
    pub fn sample_at_pts(&self, pts: i64) -> Option<usize> {
        if self.pts_order.is_empty() {
            return None;
        }
        let k = self.pts_order.partition_point(|&i| self.samples[i as usize].pts <= pts);
        Some(self.pts_order[k.saturating_sub(1)] as usize)
    }
    /// Like [`sample_at_pts`](Self::sample_at_pts) but for edit-adjusted presentation time.
    pub fn sample_at_presentation_time(&self, t: i64) -> Option<usize> {
        self.sample_at_pts(t.saturating_sub(self.edit_offset))
    }
    /// The closest sync sample at or before `index` (decode order); 0 if there is none.
    pub fn sync_sample_before(&self, index: usize) -> usize {
        let k = self.sync_index.partition_point(|&i| i as usize <= index);
        if k == 0 { 0 } else { self.sync_index[k - 1] as usize }
    }
    /// Indices of all sync samples.
    pub fn sync_samples(&self) -> &[u32] {
        &self.sync_index
    }

    fn finish_indexes(&mut self) {
        self.sync_index = self.samples.iter().enumerate().filter(|(_, s)| s.is_sync).map(|(i, _)| i as u32).collect();
        let mut order: Vec<u32> = (0..self.samples.len() as u32).collect();
        order.sort_by_key(|&i| (self.samples[i as usize].pts, i));
        self.pts_order = order;
    }
}

/// Text metadata from `udta` (QuickTime `©xxx` atoms and iTunes-style `meta/ilst`, incl. `keys`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Metadata {
    pub entries: Vec<(String, String)>,
}

impl Metadata {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
    /// Title from `©nam` or the `com.apple.quicktime.title` key.
    pub fn title(&self) -> Option<&str> {
        self.get("©nam").or_else(|| self.get("com.apple.quicktime.title")).or_else(|| self.get("title"))
    }
}

/// A parsed MP4/MOV file (headers and sample tables; media data stays in the source).
#[derive(Clone, Debug, PartialEq)]
pub struct Mp4File {
    pub major_brand: FourCc,
    pub minor_version: u32,
    pub compatible_brands: Vec<FourCc>,
    /// QuickTime file (major brand `qt  ` or no `ftyp`).
    pub is_quicktime: bool,
    /// Movie timescale (`mvhd`).
    pub timescale: u32,
    /// Movie duration in the movie timescale (`mvhd`; for fragmented files, at least the longest
    /// track, and for one cut short, the longest track).
    pub duration: u64,
    pub tracks: Vec<Track>,
    pub metadata: Metadata,
    /// `mvhd` creation time: seconds since 1904-01-01 UTC ([`SECONDS_FROM_1904_TO_1970`] earlier
    /// than Unix time; `None` when the file says 0). Some cameras store local time here.
    pub creation_time: Option<u64>,
    /// File uses movie fragments (`mvex` present).
    pub fragmented: bool,
    /// Byte offset of the `moov` box.
    pub moov_offset: u64,
    /// Number of `moof` boxes read. A last `moof` that the file ends inside is not read.
    pub fragment_count: usize,
    /// Nero chapter list (`udta/chpl`), starts in the movie timescale. QuickTime chapter tracks
    /// live in media data: read them with [`Mp4File::read_chapters`].
    pub chpl_chapters: Vec<crate::chapters::Chapter>,
}

impl Mp4File {
    /// Read the bytes of sample `index` of track `track` (index into [`tracks`](Self::tracks)).
    pub fn read_sample<S: ByteSource + ?Sized>(&self, src: &S, track: usize, index: usize) -> Result<Vec<u8>> {
        let t = self.tracks.get(track).ok_or(Error::NoSuchTrack(track))?;
        let s = t.samples.get(index).ok_or(Error::NoSuchSample(index))?;
        read_range(src, s.offset, s.size as u64)
    }
    pub fn sample_at_pts(&self, track: usize, pts: i64) -> Option<usize> {
        self.tracks.get(track)?.sample_at_pts(pts)
    }
    pub fn sync_sample_before(&self, track: usize, index: usize) -> Option<usize> {
        Some(self.tracks.get(track)?.sync_sample_before(index))
    }
    /// First track of the given kind.
    pub fn track_of_kind(&self, kind: TrackKind) -> Option<usize> {
        self.tracks.iter().position(|t| t.kind == kind)
    }
    /// The chapter list: the QuickTime chapter track (the text track an enabled track's `tref/chap`
    /// points at; titles read from `src`, starts in the movie timescale, edit-adjusted) when there is
    /// one, else the Nero `chpl` list. Empty when the file has neither.
    ///
    /// Chapters outside the track's first non-empty edit are left out, and one spanning that edit's
    /// start begins where the edit does; later edits are ignored. At most
    /// [`MAX_CHAPTERS`](crate::MAX_CHAPTERS) chapter samples are read, each only as far as its title
    /// needs, and titles are cut to [`MAX_CHAPTER_TITLE_BYTES`](crate::MAX_CHAPTER_TITLE_BYTES).
    pub fn read_chapters<S: ByteSource + ?Sized>(&self, src: &S) -> Result<Vec<crate::chapters::Chapter>> {
        use crate::chapters::{Chapter, MAX_CHAPTER_TITLE_BYTES, MAX_CHAPTERS, parse_text_sample, parse_text_sample_prefix, truncate_utf8};
        let chap_id =
            self.tracks.iter().filter(|t| t.enabled).flat_map(|t| &t.references).find(|(k, _)| k == b"chap").and_then(|(_, ids)| ids.first().copied());
        let Some(t) = chap_id.and_then(|id| self.tracks.iter().find(|t| t.id == id)) else { return Ok(self.chpl_chapters.clone()) };
        let edit = t.edits.iter().find(|e| e.media_time != -1);
        let media_start = edit.map_or(i64::MIN, |e| e.media_time);
        let media_end = edit
            .filter(|e| e.segment_duration > 0)
            .map_or(i64::MAX, |e| media_start.saturating_add(rescale(i128::from(e.segment_duration), self.timescale, t.timescale)));
        let mut out = Vec::new();
        for s in &t.samples {
            if out.len() >= MAX_CHAPTERS {
                break;
            }
            if s.pts >= media_end || (s.pts.saturating_add(i64::from(s.duration)) <= media_start && s.pts < media_start) {
                continue;
            }
            let data = read_range(src, s.offset, u64::from(s.size).min(MAX_CHAPTER_SAMPLE_BYTES))?;
            let title = if u64::from(s.size) > MAX_CHAPTER_SAMPLE_BYTES { parse_text_sample_prefix(&data) } else { parse_text_sample(&data) };
            let title = title.unwrap_or_default();
            let title = truncate_utf8(&title, MAX_CHAPTER_TITLE_BYTES).to_string();
            let pts = u64::try_from(s.pts.max(media_start).saturating_add(t.edit_offset).max(0)).unwrap_or(0);
            let start =
                if t.timescale == 0 { 0 } else { u64::try_from(u128::from(pts) * u128::from(self.timescale) / u128::from(t.timescale)).unwrap_or(u64::MAX) };
            out.push(Chapter { start, title });
        }
        Ok(out)
    }
}

/// Most of a chapter sample read for its title: its 16-bit length and far more title than is kept.
/// A longer title is decoded from what this holds of it.
const MAX_CHAPTER_SAMPLE_BYTES: u64 = 4098;

fn read_range<S: ByteSource + ?Sized>(src: &S, offset: u64, size: u64) -> Result<Vec<u8>> {
    let end = offset.checked_add(size).ok_or(Error::Truncated("sample"))?;
    if end > src.len() {
        return Err(Error::Truncated("sample data"));
    }
    let mut v = vec![0u8; size as usize];
    src.read_at(offset, &mut v)?;
    Ok(v)
}

/// Parse an MP4/MOV file. Only box headers, `ftyp`, `moov` and `moof` boxes, and a four-byte
/// trailer after the last box, are read. Four zero bytes there are the QuickTime terminator; any
/// other trailer shorter than a box header is a header the file was cut inside, so the file counts
/// as cut short.
///
/// A fragmented file cut short (a crashed recording, a browser's `MediaRecorder`, a camera that
/// lost power) opens with the samples it holds: a `moof` the file ends inside is left out, each
/// track ends at the last sample of the last `moof` whose bytes are in the file, and the file
/// lasts as long as those samples are shown, not as long as `moov` declares.
pub fn open<S: ByteSource>(src: S) -> Result<Mp4File> {
    let len = src.len();
    let mut offset = 0u64;
    let mut ftyp: Option<Vec<u8>> = None;
    let mut moov: Option<(u64, Vec<u8>)> = None;
    let mut moofs: Vec<(u64, Vec<u8>)> = Vec::new();
    // The file ends inside a box or a box header, or lacks media data of its last fragment.
    let mut cut_short = false;
    while offset + 8 <= len {
        let n = (len - offset).min(32) as usize;
        let mut hb = [0u8; 32];
        src.read_at(offset, &mut hb[..n])?;
        let h = match parse_box_header(&hb[..n]) {
            Ok(h) => h,
            // The file ends inside the header (a 64-bit size or a `uuid` type): it was cut here.
            Err(Error::Truncated(_)) => {
                cut_short = true;
                break;
            }
            Err(e) => return Err(e),
        };
        let size = h.size.unwrap_or(len - offset);
        let end = offset.saturating_add(size).min(len);
        let cut = end - offset < size;
        cut_short |= cut;
        let body_len = end.saturating_sub(offset + h.header_len);
        let read_body = |max: u64| -> Result<Vec<u8>> {
            if body_len > max {
                return Err(Error::TooLarge("header box"));
            }
            read_range(&src, offset + h.header_len, body_len)
        };
        match &h.kind.0 {
            b"ftyp" if ftyp.is_none() => ftyp = Some(read_body(1 << 16)?),
            b"moov" if moov.is_none() => moov = Some((offset, read_body(MAX_HEADER_BOX)?)),
            // A `moof` the file ends inside is left out: the media data its runs point to follows
            // it, so none of its samples is in the file.
            b"moof" if !cut => moofs.push((offset, read_body(MAX_HEADER_BOX)?)),
            _ => {}
        }
        if h.size.is_none() {
            break;
        }
        // A box that claims to run past the end of the file ends the scan (an offset saturated
        // at the top of the range would overflow the loop's `offset + 8`).
        offset = end;
    }
    // Fewer bytes after the last box than a box header holds: the file ends inside that header,
    // unless they are the QuickTime terminator.
    if !cut_short && offset < len && len - offset < 8 {
        // A complete QuickTime terminator is four zero bytes. Other short trailers are partial headers.
        let mut terminator = [0; 4];
        cut_short = len - offset != 4 || src.read_at(offset, &mut terminator).is_err() || terminator != [0; 4];
    }
    let (moov_offset, moov) = moov.ok_or(Error::NoMoov)?;
    let mut file = Mp4File {
        major_brand: FourCc::default(),
        minor_version: 0,
        compatible_brands: Vec::new(),
        is_quicktime: true,
        timescale: 0,
        duration: 0,
        tracks: Vec::new(),
        metadata: Metadata::default(),
        creation_time: None,
        fragmented: false,
        moov_offset,
        fragment_count: moofs.len(),
        chpl_chapters: Vec::new(),
    };
    if let Some(f) = &ftyp {
        let mut c = Cur::new(f, "ftyp");
        file.major_brand = c.fourcc()?;
        file.minor_version = c.u32().unwrap_or(0);
        while c.remaining() >= 4 {
            file.compatible_brands.push(c.fourcc()?);
        }
        file.is_quicktime = file.major_brand == b"qt  ";
    }
    let mut trex: HashMap<u32, Trex> = HashMap::new();
    let mut trak_payloads = Vec::new();
    // read after the loop: its starts are in the movie timescale, which `mvhd` may give later
    let mut chpl = None;
    for b in boxes(&moov) {
        let b = b?;
        match &b.kind.0 {
            b"cmov" => return Err(Error::Unsupported("compressed movie header (cmov)".into())),
            b"mvhd" => {
                let mut c = Cur::new(b.payload, "mvhd");
                let (v, _) = c.full_header()?;
                let created = if v == 1 {
                    let created = c.u64()?;
                    c.skip(8)?;
                    file.timescale = c.u32()?;
                    file.duration = c.u64()?;
                    created
                } else {
                    let created = u64::from(c.u32()?);
                    c.skip(4)?;
                    file.timescale = c.u32()?;
                    file.duration = c.u32()? as u64;
                    created
                };
                file.creation_time = (created != 0).then_some(created);
            }
            b"trak" => trak_payloads.push(b.payload),
            b"mvex" => {
                file.fragmented = true;
                for m in boxes(b.payload).map_while(|b| b.ok()) {
                    if m.kind == b"trex" {
                        let mut c = Cur::new(m.payload, "trex");
                        c.full_header()?;
                        let id = c.u32()?;
                        trex.insert(id, Trex { description_index: c.u32()?, duration: c.u32()?, size: c.u32()?, flags: c.u32()? });
                    }
                }
            }
            b"udta" => {
                parse_udta(b.payload, &mut file.metadata);
                chpl = chpl.or_else(|| find(b.payload, b"chpl"));
            }
            b"meta" => parse_meta(b.payload, &mut file.metadata),
            _ => {}
        }
    }
    if let Some(p) = chpl {
        file.chpl_chapters = crate::chapters::parse_chpl(p, file.timescale);
    }
    let mut budget = SampleBudget::new(len);
    // the track titles share one budget, as the movie's text metadata does
    let mut titles_left = MAX_METADATA_BYTES;
    for p in trak_payloads {
        let t = parse_trak(p, &file, len, &mut budget, &mut titles_left)?;
        file.tracks.push(t);
    }
    // Movie fragments.
    let mut next_dts: Vec<i64> = file.tracks.iter().map(|t| t.samples.last().map(|s| s.dts + s.duration as i64).unwrap_or(0)).collect();
    // A duplicate track ID resolves to its first track.
    let mut track_index = HashMap::new();
    for (i, t) in file.tracks.iter().enumerate() {
        track_index.entry(t.id).or_insert(i);
    }
    let mut before_last_moof = Vec::new();
    for (i, (moof_off, moof)) in moofs.iter().enumerate() {
        let last = i + 1 == moofs.len();
        if last {
            before_last_moof = file.tracks.iter().map(|t| t.samples.len()).collect();
        }
        let moof = Moof { offset: *moof_off, body: moof, file_end: last.then_some(len) };
        // Samples of the last `moof` left out because their bytes are not in the file: a cut.
        cut_short |= parse_moof(moof, &mut file.tracks, &track_index, &trex, &mut next_dts, &mut budget)?;
    }
    // A file cut inside the media data of its last fragment still lists the samples of that
    // fragment whose bytes it lost. Each track ends at its last sample there that the file holds.
    for (t, from) in file.tracks.iter_mut().zip(before_last_moof) {
        let held = |s: &Sample| s.offset.checked_add(u64::from(s.size)).is_some_and(|end| end <= len);
        let keep = t.samples.get(from..).and_then(|run| run.iter().rposition(held)).map_or(from, |i| from + i + 1);
        cut_short |= keep < t.samples.len();
        t.samples.truncate(keep);
    }
    // The durations `moov` declares for a fragmented file may cover fragments a cut lost: a file
    // cut short lasts as long as the samples it holds are shown.
    let held_only = file.fragmented && cut_short;
    if held_only {
        file.duration = 0;
    }
    for t in &mut file.tracks {
        if held_only || (file.fragmented && !moofs.is_empty()) {
            let d: u64 = t.samples.iter().map(|s| s.duration as u64).sum();
            t.duration = if held_only { d.max(shown_until(&t.samples)) } else { t.duration.max(d) };
            if t.timescale > 0 && file.timescale > 0 {
                let md = (t.duration as u128 * file.timescale as u128 / t.timescale as u128) as u64;
                file.duration = file.duration.max(md);
            }
        }
        t.finish_indexes();
        // Timecode start frame from the first sample.
        if let Some(CodecConfig::Timecode(tc)) = t.entries.first_mut().map(|e| &mut e.codec)
            && let Some(s) = t.samples.first()
            && s.size >= 4
        {
            let mut b = [0u8; 4];
            if src.read_at(s.offset, &mut b).is_ok() {
                tc.start_frame = Some(u32::from_be_bytes(b));
            }
        }
    }
    Ok(file)
}

/// How long `samples`, in decode order, run: from the decode time of the first to where the last
/// of them stops being shown. A cut that loses B-frames can hold a picture shown after them, past
/// the sum of the durations.
fn shown_until(samples: &[Sample]) -> u64 {
    let Some(first) = samples.first() else { return 0 };
    let end = samples.iter().map(|s| i128::from(s.pts) + i128::from(s.duration)).max().unwrap_or_default();
    u64::try_from((end - i128::from(first.dts)).max(0)).unwrap_or(u64::MAX)
}

#[derive(Clone, Copy, Debug, Default)]
struct Trex {
    description_index: u32,
    duration: u32,
    size: u32,
    flags: u32,
}

fn parse_language(code: u16) -> String {
    if code < 0x400 {
        // QuickTime Macintosh language code.
        return if code == 0 { "eng".into() } else { "und".into() };
    }
    let c = |s: u16| (((code >> s) & 0x1F) as u8 + 0x60) as char;
    let s: String = [c(10), c(5), c(0)].into_iter().collect();
    if s.chars().all(|ch| ch.is_ascii_lowercase()) { s } else { "und".into() }
}

fn rescale(v: i128, from: u32, to: u32) -> i64 {
    if from == 0 {
        return 0;
    }
    (v * to as i128 / from as i128).clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// What one track title costs the title budget besides its text, as a metadata entry does.
const TITLE_ENTRY_COST: usize = 64;

/// Takes a title of `len` bytes (and its entry cost) from `left`; false once it would not fit.
fn charge_title(left: &mut usize, len: usize) -> bool {
    match left.checked_sub(len.saturating_add(TITLE_ENTRY_COST)) {
        Some(rest) => {
            *left = rest;
            true
        }
        None => false,
    }
}

/// The length `String::from_utf8_lossy(s)` has, without building it: each invalid sequence
/// becomes one three-byte replacement character.
fn lossy_len(s: &[u8]) -> usize {
    s.utf8_chunks().map(|c| c.valid().len().saturating_add(if c.invalid().is_empty() { 0 } else { 3 })).fold(0, usize::saturating_add)
}

/// The UTF-16BE code units of `s` (an odd trailing byte is dropped).
fn utf16_units(s: &[u8]) -> impl Iterator<Item = u16> + '_ {
    s.as_chunks::<2>().0.iter().map(|b| u16::from_be_bytes(*b))
}

/// Length of a title's decoded text without building it, so the budget is charged before any
/// conversion allocates: the exact lossy UTF-8 length for plain text, and for UTF-16BE the sum
/// of the decoded chars' lengths (an unpaired unit counts as the replacement char it becomes).
fn title_text_len(s: &[u8]) -> usize {
    match s.strip_prefix(&[0xFE, 0xFF]) {
        Some(rest) => char::decode_utf16(utf16_units(rest)).map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER).len_utf8()).fold(0, usize::saturating_add),
        None => lossy_len(s),
    }
}

/// A track title's text: UTF-16BE behind the FE FF BOM, else UTF-8 (lossy). Its decoded length
/// is charged to `left` before the text is built, so a hostile title can't force an allocation
/// past the budget (each invalid UTF-8 byte would become a three-byte replacement). An empty
/// text is no title and costs nothing.
fn decode_title_text(s: &[u8], left: &mut usize) -> Option<String> {
    let len = title_text_len(s);
    if len == 0 || !charge_title(left, len) {
        return None;
    }
    Some(match s.strip_prefix(&[0xFE, 0xFF]) {
        Some(rest) => char::decode_utf16(utf16_units(rest)).map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER)).collect(),
        None => String::from_utf8_lossy(s).into_owned(),
    })
}

/// The text bytes of a plain (unstructured) title, up to its terminator. UTF-16BE text (FE FF
/// BOM) ends at an aligned U+0000 unit: splitting at the first zero byte would cut every
/// ASCII-range character in half.
fn plain_title_bytes(payload: &[u8]) -> &[u8] {
    if payload.starts_with(&[0xFE, 0xFF]) {
        let units = payload.get(2..).unwrap_or_default().as_chunks::<2>().0;
        match units.iter().position(|u| *u == [0, 0]) {
            Some(i) => payload.get(..2 + 2 * i).unwrap_or(payload),
            None => payload,
        }
    } else {
        payload.split(|&b| b == 0).next().unwrap_or_default()
    }
}

/// A `trak/udta/name` title. Two shapes exist: the plain bytes ffmpeg writes (no header,
/// optionally NUL-terminated), and the QuickTime string atom `[u16 length][u16 locale][text]`,
/// which fills the payload exactly: a longer plain title whose first two bytes happen to give
/// a length that fits stays plain.
fn track_title(payload: &[u8], left: &mut usize) -> Option<String> {
    if let [a, b, _, _, text @ ..] = payload {
        let n = usize::from(u16::from_be_bytes([*a, *b]));
        if n > 0 && text.len() == n {
            return decode_title_text(text, left);
        }
    }
    decode_title_text(plain_title_bytes(payload), left)
}

/// A 3GP title atom (`tnam`, `titl`): version and flags, language, then the NUL-terminated text.
fn track_title_3gp(payload: &[u8], left: &mut usize) -> Option<String> {
    decode_title_text(plain_title_bytes(payload.get(6..)?), left)
}

fn parse_trak(p: &[u8], file: &Mp4File, file_len: u64, budget: &mut SampleBudget, titles_left: &mut usize) -> Result<Track> {
    let mut t = Track {
        id: 0,
        kind: TrackKind::Other,
        handler: FourCc::default(),
        handler_name: String::new(),
        name: None,
        timescale: 0,
        duration: 0,
        tkhd_duration: 0,
        language: "und".into(),
        width: 0,
        height: 0,
        enabled: true,
        alternate_group: 0,
        volume: 0,
        matrix: [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000],
        entries: Vec::new(),
        samples: Vec::new(),
        edits: Vec::new(),
        edit_offset: 0,
        references: Vec::new(),
        sdtp: Vec::new(),
        sample_groups: Vec::new(),
        pcm_chunked: false,
        spherical_v1: None,
        sync_index: Vec::new(),
        pts_order: Vec::new(),
    };
    let mut mdia = None;
    for b in boxes(p) {
        let b = b?;
        match &b.kind.0 {
            b"tkhd" => {
                let mut c = Cur::new(b.payload, "tkhd");
                let (v, flags) = c.full_header()?;
                t.enabled = flags & 1 != 0;
                if v == 1 {
                    c.skip(16)?;
                    t.id = c.u32()?;
                    c.skip(4)?;
                    t.tkhd_duration = c.u64()?;
                } else {
                    c.skip(8)?;
                    t.id = c.u32()?;
                    c.skip(4)?;
                    t.tkhd_duration = c.u32()? as u64;
                }
                c.skip(8)?;
                let _layer = c.i16()?;
                t.alternate_group = c.u16()?;
                t.volume = c.i16()?;
                c.skip(2)?;
                for m in t.matrix.iter_mut() {
                    *m = c.i32()?;
                }
                t.width = c.u32()? >> 16;
                t.height = c.u32()? >> 16;
            }
            b"edts" => {
                if let Some(e) = find(b.payload, b"elst") {
                    let mut c = Cur::new(e, "elst");
                    let (v, _) = c.full_header()?;
                    let n = c.count(if v == 1 { 20 } else { 12 })?;
                    for _ in 0..n {
                        let (segment_duration, media_time) = if v == 1 { (c.u64()?, c.i64()?) } else { (c.u32()? as u64, c.i32()? as i64) };
                        t.edits.push(Edit { segment_duration, media_time, media_rate: c.i32()? });
                    }
                }
            }
            b"tref" => {
                for r in boxes(b.payload).map_while(|b| b.ok()) {
                    let ids = r.payload.as_chunks::<4>().0.iter().map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect();
                    t.references.push((r.kind, ids));
                }
            }
            b"mdia" => mdia = Some(b.payload),
            b"udta" if t.name.is_none() => {
                t.name = find(b.payload, b"name")
                    .and_then(|p| track_title(p, titles_left))
                    .or_else(|| find(b.payload, b"tnam").or_else(|| find(b.payload, b"titl")).and_then(|p| track_title_3gp(p, titles_left)));
            }
            b"uuid" if b.uuid == Some(crate::spherical::SPHERICAL_V1_UUID) => t.spherical_v1 = crate::spherical::SphericalV1::parse(b.payload),
            _ => {}
        }
    }
    let mdia = mdia.ok_or_else(|| Error::Invalid("trak without mdia".into()))?;
    let mut minf = None;
    for b in boxes(mdia) {
        let b = b?;
        match &b.kind.0 {
            b"mdhd" => {
                let mut c = Cur::new(b.payload, "mdhd");
                let (v, _) = c.full_header()?;
                if v == 1 {
                    c.skip(16)?;
                    t.timescale = c.u32()?;
                    t.duration = c.u64()?;
                } else {
                    c.skip(8)?;
                    t.timescale = c.u32()?;
                    t.duration = c.u32()? as u64;
                }
                t.language = parse_language(c.u16()?);
            }
            b"hdlr" => {
                let mut c = Cur::new(b.payload, "hdlr");
                c.full_header()?;
                let _pre = c.u32()?;
                t.handler = c.fourcc()?;
                c.skip(12)?;
                let name = c.rest();
                // ISO: null-terminated UTF-8; QuickTime: Pascal string.
                let s = if !name.is_empty() && name[0] as usize == name.len() - 1 && name.len() > 1 {
                    &name[1..]
                } else {
                    name.split(|&b| b == 0).next().unwrap_or(&[])
                };
                t.handler_name = String::from_utf8_lossy(s).into_owned();
            }
            b"minf" => minf = Some(b.payload),
            _ => {}
        }
    }
    t.kind = match &t.handler.0 {
        b"vide" => TrackKind::Video,
        b"soun" => TrackKind::Audio,
        b"tmcd" => TrackKind::Timecode,
        b"text" | b"sbtl" | b"subt" | b"clcp" => TrackKind::Subtitle,
        _ => TrackKind::Other,
    };
    // Edit offset in media timescale.
    let mut empty = 0i128;
    for e in &t.edits {
        if e.media_time == -1 {
            empty += e.segment_duration as i128;
        } else {
            t.edit_offset = rescale(empty, file.timescale, t.timescale).saturating_sub(e.media_time);
            break;
        }
    }
    if let Some(stbl) = minf.and_then(|m| find(m, b"stbl")) {
        parse_stbl(stbl, &mut t, file.is_quicktime, file_len, budget)?;
    }
    Ok(t)
}

struct SttsCursor<'a> {
    runs: &'a [(u32, u32)],
    run: usize,
    used: u32,
}

impl SttsCursor<'_> {
    /// Advance by `n` samples, returning the summed duration.
    fn take(&mut self, mut n: u64) -> u64 {
        let mut total = 0u64;
        while n > 0 && self.run < self.runs.len() {
            let (count, delta) = self.runs[self.run];
            let avail = (count - self.used) as u64;
            let k = avail.min(n);
            total = total.saturating_add(k.saturating_mul(delta as u64));
            n -= k;
            self.used += k as u32;
            if self.used >= count {
                self.run += 1;
                self.used = 0;
            }
        }
        total
    }
    fn next_value(&mut self) -> u32 {
        while self.run < self.runs.len() && self.runs[self.run].0 == 0 {
            self.run += 1;
        }
        let Some(&(_, d)) = self.runs.get(self.run) else { return 0 };
        self.take(1);
        d
    }
}

fn parse_stbl(stbl: &[u8], t: &mut Track, is_qt: bool, file_len: u64, budget: &mut SampleBudget) -> Result<()> {
    let mut stts: Vec<(u32, u32)> = Vec::new();
    let mut ctts: Vec<(u32, u32)> = Vec::new();
    let mut stss: Option<Vec<u32>> = None;
    let mut stsc: Vec<(u32, u32, u32)> = Vec::new();
    let mut const_size = 0u32;
    let mut sample_count = 0usize;
    let mut sizes: Vec<u32> = Vec::new();
    let mut chunks: Vec<u64> = Vec::new();
    let mut sbgp: Vec<(FourCc, Vec<(u32, u32)>)> = Vec::new();
    let mut sgpd: HashMap<FourCc, Vec<Vec<u8>>> = HashMap::new();
    for b in boxes(stbl) {
        let b = b?;
        let mut c = Cur::new(b.payload, "stbl child");
        match &b.kind.0 {
            b"stsd" => {
                c.full_header()?;
                let n = c.count(8)?;
                for e in boxes(c.rest()).take(n) {
                    let e = e?;
                    t.entries.push(parse_sample_entry(e.kind, e.payload, t.handler, is_qt)?);
                }
            }
            b"stts" => {
                c.full_header()?;
                let n = c.count(8)?;
                stts = (0..n).map(|_| Ok((c.u32()?, c.u32()?))).collect::<Result<_>>()?;
            }
            b"ctts" => {
                c.full_header()?;
                let n = c.count(8)?;
                ctts = (0..n).map(|_| Ok((c.u32()?, c.u32()?))).collect::<Result<_>>()?;
            }
            b"stss" => {
                c.full_header()?;
                let n = c.count(4)?;
                let mut v: Vec<u32> = (0..n).map(|_| c.u32()).collect::<Result<_>>()?;
                v.sort_unstable();
                stss = Some(v);
            }
            b"stsc" => {
                c.full_header()?;
                let n = c.count(12)?;
                stsc = (0..n).map(|_| Ok((c.u32()?, c.u32()?, c.u32()?))).collect::<Result<_>>()?;
            }
            b"stsz" => {
                c.full_header()?;
                const_size = c.u32()?;
                let n = c.u32()? as usize;
                if const_size == 0 {
                    c.check_count(n, 4)?;
                    sizes = (0..n).map(|_| c.u32()).collect::<Result<_>>()?;
                    sample_count = n;
                } else {
                    // Samples of constant size must fit in the file: clamp absurd counts.
                    sample_count = (n as u64).min(file_len / const_size as u64) as usize;
                }
            }
            b"stz2" => {
                c.full_header()?;
                let field = c.u32()? & 0xFF;
                let n = c.u32()? as usize;
                let bits = match field {
                    4 | 8 | 16 => field as usize,
                    _ => return invalid(format!("stz2 field size {field}")),
                };
                if n.checked_mul(bits).is_none_or(|b| b.div_ceil(8) > c.remaining()) {
                    return Err(Error::Truncated("stz2"));
                }
                let d = c.rest();
                sizes = (0..n)
                    .map(|i| match bits {
                        4 => ((d[i / 2] >> if i % 2 == 0 { 4 } else { 0 }) & 0xF) as u32,
                        8 => d[i] as u32,
                        _ => u16::from_be_bytes([d[2 * i], d[2 * i + 1]]) as u32,
                    })
                    .collect();
                sample_count = n;
            }
            b"stco" => {
                c.full_header()?;
                let n = c.count(4)?;
                chunks = (0..n).map(|_| c.u32().map(|v| v as u64)).collect::<Result<_>>()?;
            }
            b"co64" => {
                c.full_header()?;
                let n = c.count(8)?;
                chunks = (0..n).map(|_| c.u64()).collect::<Result<_>>()?;
            }
            b"sdtp" => {
                c.full_header()?;
                t.sdtp = c.rest().to_vec();
            }
            b"sbgp" => {
                let (v, _) = c.full_header()?;
                let gt = c.fourcc()?;
                if v == 1 {
                    c.u32()?;
                }
                let n = c.count(8)?;
                let runs = (0..n).map(|_| Ok((c.u32()?, c.u32()?))).collect::<Result<_>>()?;
                sbgp.push((gt, runs));
            }
            b"sgpd" => {
                let (v, _) = c.full_header()?;
                let gt = c.fourcc()?;
                let default_len = if v >= 1 { c.u32()? } else { 0 };
                if v >= 2 {
                    c.u32()?;
                }
                let n = c.count(0)?;
                let mut descs = Vec::new();
                for _ in 0..n {
                    let l = if v >= 1 && default_len == 0 { c.u32()? } else { default_len };
                    if l == 0 {
                        // Version 0 without known length: keep the remainder as a single entry.
                        descs.push(c.rest().to_vec());
                        break;
                    }
                    descs.push(c.bytes(l as usize)?.to_vec());
                }
                sgpd.insert(gt, descs);
            }
            _ => {}
        }
    }
    t.sample_groups = sbgp.into_iter().map(|(gt, runs)| SampleGroup { grouping_type: gt, runs, descriptions: sgpd.remove(&gt).unwrap_or_default() }).collect();
    if sample_count == 0 || chunks.is_empty() || stsc.is_empty() {
        return Ok(());
    }
    if stsc[0].0 == 0 || stsc.windows(2).any(|w| w[1].0 <= w[0].0) {
        return invalid("stsc first_chunk values are not increasing from 1");
    }
    let pcm = match t.entries.first().map(|e| &e.codec) {
        Some(CodecConfig::Pcm(p)) if const_size != 0 => Some(*p),
        _ => None,
    };
    let mut stts_c = SttsCursor { runs: &stts, run: 0, used: 0 };
    let mut ctts_c = SttsCursor { runs: &ctts, run: 0, used: 0 };
    let mut samples = Vec::new();
    let mut sidx = 0usize;
    let mut dts = 0i64;
    let mut stsc_i = 0usize;
    if let Some(p) = pcm {
        t.pcm_chunked = true;
        let a = t.audio().cloned().unwrap_or_default();
        // Frames come in units of `unit` frames and `unit_bytes` bytes (QuickTime v1 packets).
        let (unit, unit_bytes) = if a.qt_version == 1 && a.bytes_per_frame > 0 && a.samples_per_packet > 0 {
            (u64::from(a.samples_per_packet), u64::from(a.bytes_per_frame))
        } else if const_size > 1 {
            (1, u64::from(const_size))
        } else {
            (1, u64::from(p.bytes_per_frame()))
        };
        let frame_bytes = |frames: u64| -> u64 { (frames / unit).saturating_mul(unit_bytes) };
        let piece_frames = pcm_piece_frames(unit, unit_bytes);
        if chunks.len() > budget.samples {
            return Err(Error::TooLarge("chunk count"));
        }
        samples.reserve(chunks.len());
        for (ci, &off) in chunks.iter().enumerate() {
            while stsc_i + 1 < stsc.len() && stsc[stsc_i + 1].0 as usize <= ci + 1 {
                stsc_i += 1;
            }
            let spc = (stsc[stsc_i].1 as usize).min(sample_count - sidx);
            if spc == 0 {
                continue;
            }
            // A chunk past PCM_MAX_SAMPLE_BYTES becomes several samples.
            let mut left = spc as u64;
            let mut pos = off;
            while left > 0 {
                if samples.len() >= budget.samples {
                    return Err(Error::TooLarge("sample count"));
                }
                let split = frame_bytes(left) > PCM_MAX_SAMPLE_BYTES;
                let frames = if split { piece_frames.min(left) } else { left };
                let dur = stts_c.take(frames);
                let size = frame_bytes(frames);
                if split {
                    // Each piece is at least half of PCM_MAX_SAMPLE_BYTES, so the file's size
                    // bounds how many a hostile chunk size can make.
                    budget.implied_bytes = budget.implied_bytes.checked_sub(size).ok_or(Error::TooLarge("PCM chunk size"))?;
                }
                samples.push(Sample {
                    offset: pos,
                    size: size.min(u32::MAX as u64) as u32,
                    dts,
                    pts: dts,
                    duration: dur.min(u32::MAX as u64) as u32,
                    is_sync: true,
                    description_index: stsc[stsc_i].2,
                });
                dts = dts.saturating_add(dur.min(i64::MAX as u64) as i64);
                pos = pos.saturating_add(size);
                left -= frames;
            }
            sidx += spc;
            if sidx >= sample_count {
                break;
            }
        }
    } else {
        if const_size != 0 {
            sample_count = sample_count.min((budget.implied_bytes / const_size as u64) as usize);
        }
        if sample_count > budget.samples {
            return Err(Error::TooLarge("sample count"));
        }
        // Reserve only what the chunk map can place. A declared count far past it would keep
        // capacity the budget below never charges, track after track.
        let mut mapped = 0usize;
        let mut map_i = 0usize;
        for ci in 0..chunks.len() {
            while map_i + 1 < stsc.len() && stsc[map_i + 1].0 as usize <= ci + 1 {
                map_i += 1;
            }
            mapped = mapped.saturating_add(stsc.get(map_i).map_or(0, |e| e.1 as usize));
            if mapped >= sample_count {
                break;
            }
        }
        samples.try_reserve(sample_count.min(mapped)).map_err(|_| Error::TooLarge("sample count"))?;
        let mut stss_i = 0usize;
        'chunks: for (ci, &off) in chunks.iter().enumerate() {
            while stsc_i + 1 < stsc.len() && stsc[stsc_i + 1].0 as usize <= ci + 1 {
                stsc_i += 1;
            }
            let (_, spc, sdi) = stsc[stsc_i];
            let mut pos = off;
            for _ in 0..spc {
                if sidx >= sample_count {
                    break 'chunks;
                }
                let size = if const_size != 0 { const_size } else { sizes[sidx] };
                let duration = stts_c.next_value();
                let cts = ctts_c.next_value() as i32 as i64;
                let is_sync = match &stss {
                    None => true,
                    Some(v) => {
                        while stss_i < v.len() && (v[stss_i] as usize) < sidx + 1 {
                            stss_i += 1;
                        }
                        stss_i < v.len() && v[stss_i] as usize == sidx + 1
                    }
                };
                samples.push(Sample { offset: pos, size, dts, pts: dts.saturating_add(cts), duration, is_sync, description_index: sdi });
                pos = pos.saturating_add(size as u64);
                dts = dts.saturating_add(duration as i64);
                sidx += 1;
            }
        }
    }
    if pcm.is_none() && const_size != 0 {
        budget.implied_bytes = budget.implied_bytes.saturating_sub((samples.len() as u64).saturating_mul(u64::from(const_size)));
    }
    budget.take(samples.len())?;
    t.samples = samples;
    Ok(())
}

/// A top-level `moof` box.
struct Moof<'a> {
    /// Byte offset of the box in the file.
    offset: u64,
    /// The box body.
    body: &'a [u8],
    /// The length of the file when this is its last `moof`, which a cut may have left without
    /// some of its media data.
    file_end: Option<u64>,
}

/// Reads the samples of `moof` into `tracks`. True when it leaves out samples of the last `moof`
/// whose bytes are not in the file.
fn parse_moof(
    moof: Moof<'_>,
    tracks: &mut [Track],
    track_index: &HashMap<u32, usize>,
    trex: &HashMap<u32, Trex>,
    next_dts: &mut [i64],
    budget: &mut SampleBudget,
) -> Result<bool> {
    let Moof { offset: moof_off, body: moof, file_end } = moof;
    let mut left_out_any = false;
    // End of data of the previous traf, for the base-offset default of subsequent trafs.
    let mut prev_end: Option<u64> = None;
    for b in boxes(moof) {
        let b = b?;
        if b.kind != b"traf" {
            continue;
        }
        let mut tfhd = None;
        let mut tfdt = None;
        let mut truns = Vec::new();
        for c in boxes(b.payload) {
            let c = c?;
            match &c.kind.0 {
                b"tfhd" => tfhd = Some(c.payload),
                b"tfdt" => tfdt = Some(c.payload),
                b"trun" => truns.push(c.payload),
                _ => {}
            }
        }
        let tfhd = tfhd.ok_or_else(|| Error::Invalid("traf without tfhd".into()))?;
        let mut c = Cur::new(tfhd, "tfhd");
        let (_, fl) = c.full_header()?;
        let id = c.u32()?;
        let Some(&ti) = track_index.get(&id) else { continue };
        let d = trex.get(&id).copied().unwrap_or_default();
        let base = if fl & 1 != 0 {
            c.u64()?
        } else if fl & 0x20000 != 0 {
            moof_off
        } else {
            prev_end.unwrap_or(moof_off)
        };
        let sdi = if fl & 2 != 0 { c.u32()? } else { d.description_index };
        let def_dur = if fl & 8 != 0 { c.u32()? } else { d.duration };
        let def_size = if fl & 0x10 != 0 { c.u32()? } else { d.size };
        let def_flags = if fl & 0x20 != 0 { c.u32()? } else { d.flags };
        if let Some(p) = tfdt {
            let mut c = Cur::new(p, "tfdt");
            let (v, _) = c.full_header()?;
            let t = if v == 1 { c.u64()? } else { c.u32()? as u64 };
            next_dts[ti] = t.min(i64::MAX as u64) as i64;
        }
        let mut data_pos = base;
        for tr in truns {
            let mut c = Cur::new(tr, "trun");
            let (v, tf) = c.full_header()?;
            let per = [0x100u32, 0x200, 0x400, 0x800].iter().filter(|&&f| tf & f != 0).count() * 4;
            let n = c.u32()? as usize;
            if per > 0 {
                c.check_count(n, per)?;
            }
            if tf & 1 != 0 {
                data_pos = base.wrapping_add_signed(c.i32()? as i64);
            }
            let first_flags = if tf & 4 != 0 { Some(c.u32()?) } else { None };
            // A run with no per-sample fields lists samples of the default size, each claiming at
            // least a byte of the file. In the last `moof`, which a cut may have left without some
            // of its media data, it lists only the samples whose bytes are in the file.
            let listed = if per > 0 {
                n
            } else {
                let listed = match file_end {
                    Some(end) if data_pos > end => 0,
                    Some(end) if def_size > 0 => n.min(usize::try_from((end - data_pos) / u64::from(def_size)).unwrap_or(usize::MAX)),
                    _ => n,
                };
                let implied = (listed as u64).saturating_mul(def_size.max(1) as u64);
                budget.implied_bytes = budget.implied_bytes.checked_sub(implied).ok_or(Error::TooLarge("trun sample count"))?;
                listed
            };
            budget.take(listed)?;
            let t = &mut tracks[ti];
            t.samples.reserve(listed);
            for i in 0..listed {
                let dur = if tf & 0x100 != 0 { c.u32()? } else { def_dur };
                let size = if tf & 0x200 != 0 { c.u32()? } else { def_size };
                let flags = if tf & 0x400 != 0 { c.u32()? } else { def_flags };
                // first_sample_flags overrides the flags of the first sample only.
                let flags = if i == 0 { first_flags.unwrap_or(flags) } else { flags };
                let cto = if tf & 0x800 != 0 {
                    let raw = c.u32()?;
                    if v == 0 { raw as i64 } else { raw as i32 as i64 }
                } else {
                    0
                };
                let dts = next_dts[ti];
                t.samples.push(Sample {
                    offset: data_pos,
                    size,
                    dts,
                    pts: dts.saturating_add(cto),
                    duration: dur,
                    is_sync: flags & 0x1_0000 == 0,
                    description_index: sdi,
                });
                data_pos = data_pos.saturating_add(size as u64);
                next_dts[ti] = dts.saturating_add(dur as i64);
            }
            // The samples left out still take their place: later runs start after them.
            let left_out = n.saturating_sub(listed) as u64;
            left_out_any |= left_out > 0;
            data_pos = data_pos.saturating_add(left_out.saturating_mul(u64::from(def_size)));
            let left_out_time = i64::try_from(left_out.saturating_mul(u64::from(def_dur))).unwrap_or(i64::MAX);
            next_dts[ti] = next_dts[ti].saturating_add(left_out_time);
        }
        prev_end = Some(data_pos);
    }
    Ok(left_out_any)
}

fn parse_udta(p: &[u8], md: &mut Metadata) {
    for b in boxes(p).map_while(|b| b.ok()) {
        if b.kind == b"meta" {
            parse_meta(b.payload, md);
        } else if b.kind.0[0] == 0xA9 && b.payload.len() >= 4 {
            let n = u16::from_be_bytes([b.payload[0], b.payload[1]]) as usize;
            if let Some(s) = b.payload.get(4..4 + n) {
                push_metadata(md, &b.kind.to_string_lossy(), s);
            }
        }
    }
}

fn parse_meta(p: &[u8], md: &mut Metadata) {
    // QuickTime `meta` is a plain box; ISO `meta` is a full box.
    let body = if p.len() >= 8 && &p[4..8] == b"hdlr" { p } else { p.get(4..).unwrap_or(&[]) };
    let mut keys: Vec<String> = Vec::new();
    if let Some(k) = find(body, b"keys") {
        let mut c = Cur::new(k, "keys");
        if c.full_header().is_ok()
            && let Ok(n) = c.count(8)
        {
            for _ in 0..n {
                let Ok(sz) = c.u32() else { break };
                let Ok(_ns) = c.u32() else { break };
                let Ok(name) = c.bytes((sz as usize).saturating_sub(8)) else { break };
                keys.push(String::from_utf8_lossy(name).into_owned());
            }
        }
    }
    let Some(ilst) = find(body, b"ilst") else { return };
    for item in boxes(ilst).map_while(|b| b.ok()) {
        let idx = item.kind.as_u32() as usize;
        let key = if !keys.is_empty() && idx >= 1 && idx <= keys.len() {
            std::borrow::Cow::Borrowed(keys[idx - 1].as_str())
        } else {
            std::borrow::Cow::Owned(item.kind.to_string_lossy())
        };
        if let Some(d) = find(item.payload, b"data")
            && d.len() >= 8
        {
            let ty = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) & 0xFF_FFFF;
            if ty == 1 || ty == 0 {
                push_metadata(md, &key, &d[8..]);
            }
        }
    }
}

/// Metadata is untrusted presentation data. Bound its cumulative expanded representation before
/// cloning repeated numeric keys or converting values into owned strings.
const MAX_METADATA_BYTES: usize = 1 << 20;
const MAX_METADATA_ENTRIES: usize = 4_096;

fn push_metadata(md: &mut Metadata, key: &str, value: &[u8]) {
    if md.entries.len() >= MAX_METADATA_ENTRIES {
        return;
    }
    let used = md.entries.iter().map(|(k, v)| k.len().saturating_add(v.len())).sum::<usize>();
    // Invalid UTF-8 can expand to one three-byte replacement character per input byte.
    let worst = key.len().saturating_add(value.len().saturating_mul(3));
    if used.saturating_add(worst) > MAX_METADATA_BYTES {
        return;
    }
    md.entries.push((key.to_owned(), String::from_utf8_lossy(value).into_owned()));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Track titles (craft-libs c5a90f3d6, fd468bd33, 1f0b5e204 and 9e6473845): ffmpeg's plain
    /// form, the QuickTime string atom, UTF-16BE behind a BOM, and an empty or over-budget title.
    #[test]
    fn plain_and_structured_track_titles_decode() {
        let mut left = 1 << 20;
        // ffmpeg's plain form, with and without the terminating NUL
        assert_eq!(track_title(b"Game", &mut left).as_deref(), Some("Game"));
        assert_eq!(track_title(b"Game\0ignored", &mut left).as_deref(), Some("Game"));
        // QuickTime string atom: [u16 length][u16 locale][text]
        assert_eq!(track_title(b"\x00\x04\x55\xc4Game", &mut left).as_deref(), Some("Game"));
        // structured form with UTF-16BE text behind a BOM
        let mut utf16 = vec![0x00, 0x0A, 0x00, 0x00, 0xFE, 0xFF];
        utf16.extend("Game".encode_utf16().flat_map(|u| u.to_be_bytes()));
        assert_eq!(track_title(&utf16, &mut left).as_deref(), Some("Game"));
        // plain UTF-16BE behind a BOM ends at an aligned zero unit, not at the high byte of
        // every ASCII-range character
        let mut plain16 = vec![0xFE, 0xFF];
        plain16.extend("Game".encode_utf16().flat_map(|u| u.to_be_bytes()));
        plain16.extend_from_slice(&[0x00, 0x00]);
        plain16.extend_from_slice(b"ignored");
        assert_eq!(track_title(&plain16, &mut left).as_deref(), Some("Game"));
        // a long plain title whose first two bytes ('AA') give a length that fits is no atom
        let long_plain = vec![b'A'; 18_000];
        let mut big_left = 1 << 20;
        assert_eq!(track_title(&long_plain, &mut big_left).map(|t| t.len()), Some(18_000));
        // empty stays absent, and an exhausted budget refuses the title
        assert_eq!(track_title(b"", &mut left), None);
        assert_eq!(track_title(b"\0", &mut left), None);
        assert_eq!(track_title(b"Game", &mut 0), None);
    }

    /// The budget is charged at the decoded length before converting (craft-libs 9e6473845).
    #[test]
    fn track_title_budget_is_charged_at_the_decoded_length_before_converting() {
        // ten invalid bytes decode to ten three-byte replacements (30 bytes): with the 64-byte
        // entry cost a budget of 93 refuses the title, and the refusal leaves it untouched
        let payload = [0xFFu8; 10];
        let mut left = 93;
        assert_eq!(track_title(&payload, &mut left), None);
        assert_eq!(left, 93);
        let mut left = 94;
        let text = track_title(&payload, &mut left).expect("title fits its decoded length");
        assert_eq!(text.chars().count(), 10);
        assert!(text.chars().all(|c| c == char::REPLACEMENT_CHARACTER));
        assert_eq!(left, 0);
        let mut gp = vec![0x00, 0x00, 0x00, 0x00, 0x55, 0xC4];
        gp.extend_from_slice(&[0xFF; 10]);
        assert_eq!(track_title_3gp(&gp, &mut 93), None);
    }

    #[test]
    fn three_gp_track_titles_decode() {
        let mut left = 1 << 20;
        let mut payload = vec![0x00, 0x00, 0x00, 0x00, 0x55, 0xC4];
        payload.extend_from_slice(b"Mic\0rest");
        assert_eq!(track_title_3gp(&payload, &mut left).as_deref(), Some("Mic"));
        // UTF-16BE text after the 6-byte header, U+0000-terminated
        let mut payload16 = vec![0x00, 0x00, 0x00, 0x00, 0x55, 0xC4, 0xFE, 0xFF];
        payload16.extend("Mic".encode_utf16().flat_map(|u| u.to_be_bytes()));
        payload16.extend_from_slice(&[0x00, 0x00]);
        assert_eq!(track_title_3gp(&payload16, &mut left).as_deref(), Some("Mic"));
        assert_eq!(track_title_3gp(&payload[..5], &mut left), None);
    }

    #[test]
    fn language_codes() {
        // "und" = 0x55C4
        assert_eq!(parse_language(0x55C4), "und");
        assert_eq!(parse_language(0), "eng");
        assert_eq!(parse_language(0x15C7), "eng");
    }

    #[test]
    fn stts_cursor() {
        let runs = [(2, 10), (0, 99), (3, 5)];
        let mut c = SttsCursor { runs: &runs, run: 0, used: 0 };
        assert_eq!(c.next_value(), 10);
        assert_eq!(c.take(3), 10 + 5 + 5);
        assert_eq!(c.next_value(), 5);
        assert_eq!(c.next_value(), 0);
    }

    #[test]
    fn metadata_expansion_is_bounded_before_strings_are_retained() {
        let mut md = Metadata::default();
        push_metadata(&mut md, "k", &vec![b'x'; MAX_METADATA_BYTES]);
        assert!(md.entries.is_empty());
        for _ in 0..MAX_METADATA_ENTRIES + 10 {
            push_metadata(&mut md, "key", b"value");
        }
        assert_eq!(md.entries.len(), MAX_METADATA_ENTRIES);
    }

    #[test]
    fn rejects_no_moov_and_cmov() {
        let mut b = crate::bytes::BoxBuf::new();
        b.leaf(b"free", &[0; 4]);
        assert!(matches!(open(b.buf.clone()), Err(Error::NoMoov)));
        let m = b.start(b"moov");
        b.leaf(b"cmov", &[]);
        b.end(m);
        assert!(matches!(open(b.buf), Err(Error::Unsupported(_))));
    }

    #[test]
    fn metadata_qt_and_ilst() {
        let mut b = crate::bytes::BoxBuf::new();
        let m = b.start(&[0xA9, b'n', b'a', b'm']);
        b.u16(2);
        b.u16(0);
        b.bytes(b"hi");
        b.end(m);
        let meta = b.start_full(b"meta", 0, 0);
        b.leaf(b"hdlr", &[0; 24]);
        let il = b.start(b"ilst");
        let it = b.start(&[0xA9, b'A', b'R', b'T']);
        let d = b.start(b"data");
        b.u32(1);
        b.u32(0);
        b.bytes(b"me");
        b.end(d);
        b.end(it);
        b.end(il);
        b.end(meta);
        let mut md = Metadata::default();
        parse_udta(&b.buf, &mut md);
        assert_eq!(md.title(), Some("hi"));
        assert_eq!(md.get("©ART"), Some("me"));
    }

    use crate::bytes::BoxBuf;

    fn full(b: &mut BoxBuf, kind: &[u8; 4], v: u8, f: impl FnOnce(&mut BoxBuf)) {
        let m = b.start_full(kind, v, 0);
        f(b);
        b.end(m);
    }

    /// Hand-built file: uuid/wide/skip boxes, stz2 sizes, co64, ctts v1 with negative offsets,
    /// stss, sdtp, sbgp/sgpd, and an edit list with a leading empty edit.
    fn handmade(stsz_override: Option<(u32, u32)>) -> Vec<u8> {
        let mut b = BoxBuf::new();
        let m = b.start(b"ftyp");
        b.bytes(b"isom");
        b.u32(0);
        b.bytes(b"isom");
        b.end(m);
        let m = b.start(b"uuid");
        b.bytes(&[0xAB; 16]);
        b.bytes(b"payload");
        b.end(m);
        b.leaf(b"wide", &[]);
        b.leaf(b"skip", &[1, 2, 3]);
        // mdat with 64-bit size: 4 samples of 3,1,2,4 bytes.
        let data_start = b.len() as u64 + 16;
        b.u32(1);
        b.bytes(b"mdat");
        b.u64(16 + 10);
        b.bytes(&[1, 1, 1, 2, 3, 3, 4, 4, 4, 4]);
        let moov = b.start(b"moov");
        full(&mut b, b"mvhd", 0, |b| {
            b.u32(0);
            b.u32(0);
            b.u32(1000);
            b.u32(500);
            b.zeros(80);
        });
        let trak = b.start(b"trak");
        full(&mut b, b"tkhd", 0, |b| {
            b.u32(0);
            b.u32(0);
            b.u32(7);
            b.u32(0);
            b.u32(500);
            b.zeros(52);
            b.u32(320 << 16);
            b.u32(240 << 16);
        });
        let edts = b.start(b"edts");
        full(&mut b, b"elst", 1, |b| {
            b.u32(2);
            b.u64(100);
            b.i64(-1);
            b.i32(0x10000);
            b.u64(400);
            b.i64(20);
            b.i32(0x10000);
        });
        b.end(edts);
        let mdia = b.start(b"mdia");
        full(&mut b, b"mdhd", 0, |b| {
            b.u32(0);
            b.u32(0);
            b.u32(100);
            b.u32(40);
            b.u16(0x15C7);
            b.u16(0);
        });
        full(&mut b, b"hdlr", 0, |b| {
            b.u32(0);
            b.bytes(b"vide");
            b.zeros(12);
            b.bytes(b"Video\0");
        });
        let minf = b.start(b"minf");
        let stbl = b.start(b"stbl");
        full(&mut b, b"stsd", 0, |b| {
            b.u32(1);
            crate::codec::SampleEntry::jpeg(320, 240).write(b, false).unwrap();
        });
        full(&mut b, b"stts", 0, |b| {
            b.u32(1);
            b.u32(4);
            b.u32(10);
        });
        full(&mut b, b"ctts", 1, |b| {
            b.u32(2);
            b.u32(2);
            b.i32(-5);
            b.u32(2);
            b.i32(5);
        });
        full(&mut b, b"stss", 0, |b| {
            b.u32(2);
            b.u32(3);
            b.u32(1);
        });
        full(&mut b, b"stsc", 0, |b| {
            b.u32(2);
            b.u32(1);
            b.u32(3);
            b.u32(1);
            b.u32(2);
            b.u32(1);
            b.u32(1);
        });
        match stsz_override {
            Some((size, count)) => full(&mut b, b"stsz", 0, |b| {
                b.u32(size);
                b.u32(count);
            }),
            None => full(&mut b, b"stz2", 0, |b| {
                b.u32(4);
                b.u32(4);
                b.u8(0x31);
                b.u8(0x24);
            }),
        }
        full(&mut b, b"co64", 0, |b| {
            b.u32(2);
            b.u64(data_start);
            b.u64(data_start + 6);
        });
        full(&mut b, b"sdtp", 0, |b| b.bytes(&[0x20, 0x10, 0x10, 0x10]));
        full(&mut b, b"sbgp", 0, |b| {
            b.bytes(b"roll");
            b.u32(1);
            b.u32(4);
            b.u32(1);
        });
        full(&mut b, b"sgpd", 1, |b| {
            b.bytes(b"roll");
            b.u32(2);
            b.u32(1);
            b.i16(-1);
        });
        b.end(stbl);
        b.end(minf);
        b.end(mdia);
        b.end(trak);
        b.end(moov);
        // Trailing box extending to EOF (size 0).
        b.u32(0);
        b.bytes(b"free");
        b.bytes(&[9; 5]);
        b.buf
    }

    #[test]
    fn handmade_sample_table() {
        let d = handmade(None);
        let f = open(d.as_slice()).unwrap();
        assert_eq!(f.major_brand, *b"isom");
        let t = &f.tracks[0];
        assert_eq!((t.id, t.kind, t.timescale, t.language.as_str()), (7, TrackKind::Video, 100, "eng"));
        assert_eq!((t.width, t.height), (320, 240));
        assert_eq!(t.handler_name, "Video");
        let sizes: Vec<u32> = t.samples.iter().map(|s| s.size).collect();
        assert_eq!(sizes, [3, 1, 2, 4]);
        let offs: Vec<u64> = t.samples.iter().map(|s| s.offset - t.samples[0].offset).collect();
        assert_eq!(offs, [0, 3, 4, 6]);
        let pts: Vec<i64> = t.samples.iter().map(|s| s.pts).collect();
        assert_eq!(pts, [-5, 5, 25, 35]);
        let sync: Vec<bool> = t.samples.iter().map(|s| s.is_sync).collect();
        assert_eq!(sync, [true, false, true, false]);
        for (i, want) in [vec![1u8, 1, 1], vec![2], vec![3, 3], vec![4; 4]].iter().enumerate() {
            assert_eq!(&f.read_sample(d.as_slice(), 0, i).unwrap(), want);
        }
        // Empty edit of 100 movie ticks = 10 media ticks, then media starts at 20.
        assert_eq!(t.edits.len(), 2);
        assert_eq!(t.edit_offset, 10 - 20);
        assert_eq!(t.presentation_pts(2), Some(15));
        assert_eq!(t.sdtp.len(), 4);
        assert_eq!(t.sample_groups[0].grouping_type, *b"roll");
        assert_eq!(t.sample_groups[0].descriptions, vec![vec![0xFF, 0xFF]]);
        assert!(f.read_sample(d.as_slice(), 0, 4).is_err());
        assert!(f.read_sample(d.as_slice(), 1, 0).is_err());
    }

    #[test]
    fn absurd_counts_are_bounded() {
        // Constant-size stsz claiming 4 billion samples is clamped to what fits in the file.
        let d = handmade(Some((1, u32::MAX)));
        let f = open(d.as_slice()).unwrap();
        assert!(f.tracks[0].samples.len() <= d.len());
        // A table claiming more entries than its box holds fails cleanly.
        let mut d = handmade(None);
        let p = d.windows(4).position(|w| w == b"stts").unwrap();
        d[p + 8..p + 12].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(open(d.as_slice()), Err(Error::Truncated(_))));
        // Box larger than its parent.
        let mut d = handmade(None);
        let p = d.windows(4).position(|w| w == b"stsc").unwrap();
        d[p - 4..p].copy_from_slice(&0x7FFF_FFFFu32.to_be_bytes());
        assert!(open(d.as_slice()).is_err());
    }

    #[test]
    fn a_declared_sample_count_past_the_chunk_map_reserves_only_what_it_maps() {
        // stsz claims u32::MAX samples; the two chunks place four.
        let d = handmade(Some((1, u32::MAX)));
        let f = open(d.as_slice()).unwrap();
        assert_eq!(f.tracks[0].samples.len(), 4);
        assert!(f.tracks[0].samples.capacity() < 64, "{}", f.tracks[0].samples.capacity());
    }

    #[test]
    fn constant_size_samples_share_one_file_budget() {
        // One chunk of u32::MAX constant-size samples makes a track build one sample per file
        // byte. Repeating the track must not repeat that allocation.
        let mut d = handmade(Some((1, u32::MAX)));
        let p = d.windows(4).position(|w| w == b"stsc").unwrap();
        d[p + 16..p + 20].copy_from_slice(&u32::MAX.to_be_bytes());
        let at = d.windows(4).position(|w| w == b"trak").unwrap() - 4;
        let size = u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize;
        let trak = d[at..at + size].to_vec();
        for _ in 0..3 {
            d.splice(at..at, trak.iter().copied());
        }
        let moov = d.windows(4).position(|w| w == b"moov").unwrap() - 4;
        let moov_size = u32::from_be_bytes(d[moov..moov + 4].try_into().unwrap()) + 3 * size as u32;
        d[moov..moov + 4].copy_from_slice(&moov_size.to_be_bytes());
        let f = open(d.as_slice()).unwrap();
        assert_eq!(f.tracks.len(), 4);
        assert!(f.tracks[0].samples.len() > d.len() / 2);
        assert!(f.tracks.iter().map(|t| t.samples.len()).sum::<usize>() <= d.len());
    }

    /// `data` followed by zeros up to `len` bytes.
    struct Padded(Vec<u8>, u64);

    impl ByteSource for Padded {
        fn len(&self) -> u64 {
            self.1
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            buf.fill(0);
            let start = (offset as usize).min(self.0.len());
            let end = (start + buf.len()).min(self.0.len());
            buf[..end - start].copy_from_slice(&self.0[start..end]);
            Ok(())
        }
    }

    #[test]
    fn samples_scale_with_the_file_length() {
        assert_eq!(SampleBudget::new(1000).samples, MIN_SAMPLE_ALLOWANCE);
        assert_eq!(SampleBudget::new(64 << 20).samples, 16 << 20);
        assert_eq!(SampleBudget::new(u64::MAX).samples, MAX_SAMPLES);
        // A constant-size stsz of one-byte samples claims as many as a 64 MiB file has bytes.
        let d = handmade(Some((1, u32::MAX)));
        assert!(matches!(open(Padded(d, 64 << 20)), Err(Error::TooLarge(_))));
    }

    /// Fragments that each claim as many samples as the file has bytes no longer add up past it.
    #[test]
    fn fragments_share_the_file_sample_budget() {
        use crate::{Brand, FragmentedWriter, SampleEntry, TrackConfig, WriteSample, WriterOptions};
        let mut w = FragmentedWriter::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4));
        let t = w.add_track(TrackConfig::new(SampleEntry::jpeg(16, 16), 1000)).unwrap();
        for _ in 0..2 {
            w.write_sample(t, WriteSample { data: &[0xFF; 8], duration: 40, composition_offset: 0, is_sync: true }).unwrap();
            w.flush_fragment().unwrap();
        }
        let d = w.finish().unwrap().into_inner();
        assert_eq!(open(d.as_slice()).unwrap().tracks[0].samples.len(), 2);
        // Every trun claims more than half as many samples as the file has bytes, with no
        // per-sample fields: each one alone fits the file, together they do not.
        let mut d = d;
        let claim = (d.len() / 2 + 1) as u32;
        let mut runs = 0;
        let mut at = 0;
        while let Some(p) = d[at..].windows(4).position(|w| w == b"trun").map(|p| p + at) {
            let flags = u32::from_be_bytes(d[p + 4..p + 8].try_into().unwrap());
            d[p + 4..p + 8].copy_from_slice(&(flags & !0xF00).to_be_bytes());
            d[p + 8..p + 12].copy_from_slice(&claim.to_be_bytes());
            runs += 1;
            at = p + 4;
        }
        assert_eq!(runs, 2);
        assert!(matches!(open(d.as_slice()), Err(Error::TooLarge(_))));
    }

    #[test]
    fn a_pcm_chunk_past_4_gib_reads_as_bounded_samples() {
        use crate::{Brand, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions};
        // 16-bit mono (`sowt`): two bytes a frame
        let pcm = PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 1, sample_rate: 48000.0 };
        let mut w = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
        let t = w.add_track(TrackConfig::new(SampleEntry::pcm(pcm), 48000)).unwrap();
        w.write_sample(t, WriteSample { data: &[0; 8], duration: 0, composition_offset: 0, is_sync: true }).unwrap();
        let mut d = w.finish_faststart().unwrap().into_inner();
        assert_eq!(open(d.as_slice()).unwrap().tracks[0].samples.len(), 1);
        // One chunk of u32::MAX frames (8 GiB), as a writer without chunk limits makes for a long
        // recording.
        let frames = u32::MAX.to_be_bytes();
        for (kind, at) in [(b"stts", 12), (b"stsz", 12), (b"stsc", 16)] {
            let p = d.windows(4).position(|w| w == kind).unwrap();
            d[p + at..p + at + 4].copy_from_slice(&frames);
        }
        // In a file too small for it, the claim is clamped to the file.
        let f = open(d.as_slice()).unwrap();
        assert!(f.tracks[0].samples.iter().map(|s| u64::from(s.size)).sum::<u64>() <= d.len() as u64);
        let bytes = 2 * u64::from(u32::MAX);
        let len = d.len() as u64 + bytes;
        let f = open(Padded(d, len)).unwrap();
        let s = &f.tracks[0].samples;
        assert_eq!(s.len(), 512);
        assert!(s.iter().all(|s| u64::from(s.size) <= PCM_MAX_SAMPLE_BYTES));
        assert_eq!(s.iter().map(|s| u64::from(s.size)).sum::<u64>(), bytes);
        assert_eq!(s.iter().map(|s| u64::from(s.duration)).sum::<u64>(), u64::from(u32::MAX));
        assert!(s.windows(2).all(|w| w[1].offset == w[0].offset + u64::from(w[0].size) && w[1].dts == w[0].dts + i64::from(w[0].duration)));
    }
}
