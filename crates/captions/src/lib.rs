//! FilmCraft captions.
//!
//! - **Files:** [SubRip](srt) (`.srt`), [WebVTT](vtt) (`.vtt`), [Scenarist SCC](scc) (`.scc`,
//!   CEA-608 pop-on, roll-up and paint-on on read; pop-on on write), [MacCaption MCC](mcc)
//!   (`.mcc`, SMPTE ST 334-2 packets with CEA-608 and CEA-708), [EBU STL](stl) (`.stl`, EBU
//!   Tech 3264), [TTML](ttml) (`.ttml` IMSC1 Text profile, `.dfxp` DFXP) and [Advanced
//!   SubStation Alpha](ass) (`.ass`, and SSA `.ssa` on read) parse into a
//!   [`Document`] of [`Cue`]s and write back. Readers are forgiving (BOM, UTF-16, Windows-1252 fallback, CRLF/CR,
//!   missing SRT indexes, `,` or `.` milliseconds, missing hours, no blank line between cues);
//!   writers are strict. WebVTT cue identifiers, cue settings, `<v Speaker>` voices and
//!   STYLE/REGION/NOTE blocks are kept.
//! - **Time:** cue times are exact [`Tick`]s. SRT/VTT milliseconds and SCC 29.97 fps timecodes
//!   (drop-frame or not) convert exactly; [`Document::snap_to_frames`] snaps to a sequence's frames.
//!   SCC and MCC time codes count from [`Document::start_timecode`] (a sequence's start timecode,
//!   its label carried to 29.97 fps by [`label_time`] / [`label_frame`]);
//!   [`Document::count_from`] reads them back from one.
//! - **Model:** [`track_from_document`] / [`document_from_track`] convert to and from the project's
//!   [`CaptionTrack`].
//! - **Embedding:** [`embed`] carries CEA-608 / CEA-708 captions in H.264 / H.265 video as ATSC
//!   A/53 `cc_data` in `user_data_registered_itu_t_t35` SEI messages, timed to the frames, and
//!   reads them back.
//! - **Burn-in:** [`burn`] lays a caption out with the track style and draws it with the
//!   `filmcraft-text` engine (Inter SemiBold, shaped and kerned).

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod animated;
pub mod ass;
pub mod burn;
pub mod cea608;
pub mod embed;
pub mod mcc;
pub mod scc;
pub mod srt;
pub mod stl;
pub mod ttml;
pub mod vtt;

use filmcraft_project::{Caption, CaptionFormat, CaptionStyle, CaptionTrack, ClipId, TrackId};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, fields_to_frames, frames_to_fields};

/// A caption file format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    Srt,
    WebVtt,
    Scc,
    /// MacCaption MCC (CEA-608 + CEA-708 in SMPTE ST 334-2 packets).
    Mcc,
    /// EBU STL (EBU Tech 3264).
    Stl,
    /// TTML, IMSC1 Text profile.
    Ttml,
    /// DFXP (TTML1).
    Dfxp,
    /// Advanced SubStation Alpha (`.ass`; SubStation Alpha `.ssa` is read too).
    Ass,
}

impl Format {
    pub const ALL: [Format; 8] = [Format::Srt, Format::WebVtt, Format::Scc, Format::Mcc, Format::Stl, Format::Ttml, Format::Dfxp, Format::Ass];
    pub fn name(self) -> &'static str {
        match self {
            Format::Srt => "SubRip (SRT)",
            Format::WebVtt => "WebVTT",
            Format::Scc => "Scenarist SCC (CEA-608)",
            Format::Mcc => "MacCaption MCC (CEA-608/708)",
            Format::Stl => "EBU STL",
            Format::Ttml => "TTML (IMSC1)",
            Format::Dfxp => "DFXP (TTML1)",
            Format::Ass => "Advanced SubStation Alpha (ASS/SSA)",
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            Format::Srt => "srt",
            Format::WebVtt => "vtt",
            Format::Scc => "scc",
            Format::Mcc => "mcc",
            Format::Stl => "stl",
            Format::Ttml => "ttml",
            Format::Dfxp => "dfxp",
            Format::Ass => "ass",
        }
    }
    pub fn from_name(s: &str) -> Option<Format> {
        match s.trim_start_matches('.').to_ascii_lowercase().as_str() {
            "srt" | "subrip" => Some(Format::Srt),
            "vtt" | "webvtt" => Some(Format::WebVtt),
            "scc" | "cea608" | "cea-608" => Some(Format::Scc),
            "mcc" | "maccaption" | "cea708" | "cea-708" => Some(Format::Mcc),
            "stl" | "ebu-stl" | "ebustl" | "ebu" => Some(Format::Stl),
            "ttml" | "imsc" | "imsc1" | "xml" => Some(Format::Ttml),
            "dfxp" => Some(Format::Dfxp),
            "ass" | "ssa" | "substation" | "substationalpha" => Some(Format::Ass),
            _ => None,
        }
    }
    /// The caption track format a file of this kind maps to.
    pub fn track_format(self) -> CaptionFormat {
        match self {
            Format::Scc => CaptionFormat::Cea608,
            Format::Mcc => CaptionFormat::Cea708,
            Format::Stl => CaptionFormat::Teletext,
            _ => CaptionFormat::Subtitle,
        }
    }
    /// Whether the format is a binary file (EBU STL).
    pub fn is_binary(self) -> bool {
        self == Format::Stl
    }
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("not a {0} file")]
    NotFormat(&'static str),
    #[error("line {line}: {msg}")]
    Syntax { line: usize, msg: String },
}

pub type Result<T> = std::result::Result<T, Error>;

/// One caption cue.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cue {
    pub start: Tick,
    pub end: Tick,
    /// Text as written (lines separated by `\n`, inline tags kept).
    pub text: String,
    /// WebVTT voice (`<v Name>`).
    pub speaker: Option<String>,
    /// WebVTT cue identifier.
    pub id: Option<String>,
    /// WebVTT cue settings, verbatim.
    pub settings: String,
    /// Per-word timing (ASS karaoke `\k` syllables): `(start, end, text)` in file time; empty
    /// when the file has none.
    pub words: Vec<(Tick, Tick, String)>,
}

/// A parsed caption file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Document {
    pub cues: Vec<Cue>,
    /// WebVTT STYLE / REGION / NOTE blocks (verbatim, without trailing blank lines).
    pub blocks: Vec<String>,
    /// Non-fatal problems found while reading (skipped cues…).
    pub warnings: Vec<String>,
    /// The track style the file sets (ASS/SSA styles), or None to keep the track's. Writers that
    /// carry a style (ASS) write it.
    pub style: Option<CaptionStyle>,
    /// BCP 47 language tag of the text, when known: TTML's `xml:lang` on import, the caption
    /// track's language on export. TTML and DFXP write it (else `en`).
    pub language: Option<String>,
    /// SCC / MCC: the time code label of time zero, read as a time ([`label_time`]: a sequence's
    /// start timecode on export). The writers count their time codes from the label it reads as,
    /// so 01:00:00:00 at 25 fps is 01:00:00;00 or 01:00:00:00 at 29.97. Readers leave it at zero.
    pub start_timecode: Tick,
    /// SCC / MCC read from a file: the frame rate of its time code labels and whether they are
    /// drop-frame. [`Document::count_from`] needs it.
    pub labels: Option<(FrameRate, bool)>,
}

/// Frame `frame` of a `rate` time code (drop-frame or not) as its label read as a time: hours,
/// minutes, seconds and the frame's share of a second at the label's nominal rate (25 for 25 fps,
/// 30 for 29.97). Negative frames read as zero.
pub fn label_time(frame: i64, rate: FrameRate, drop_frame: bool) -> Tick {
    let base = rate.timecode_base();
    let (_, h, m, s, f) = frames_to_fields(frame.max(0), rate, drop_frame && rate.supports_drop_frame());
    let seconds = h.saturating_mul(3600).saturating_add(m.saturating_mul(60)).saturating_add(s);
    Tick(TICKS_PER_SECOND.saturating_mul(seconds)) + FrameRate::new(base, 1).tick_of(f)
}

/// The frame of a `rate` time code (drop-frame or not) whose label reads as `label` (as
/// [`label_time`] gives it), to the nearest frame of the label's nominal rate.
pub fn label_frame(label: Tick, rate: FrameRate, drop_frame: bool) -> i64 {
    let nominal = FrameRate::new(rate.timecode_base(), 1);
    let n = nominal.frame_at(nominal.snap_nearest(label.max(Tick::ZERO)));
    let (_, h, m, s, f) = frames_to_fields(n, nominal, false);
    fields_to_frames(h, m, s, f, rate, drop_frame && rate.supports_drop_frame())
}

impl Document {
    /// SCC / MCC read from a file: count cue times from the time code labelled `start` (as
    /// [`Document::start_timecode`]) rather than from 00:00:00:00, the inverse of what the writers
    /// do. Only when every cue is at or after it, so a file that counts from zero keeps its times.
    /// Returns whether the cues moved.
    pub fn count_from(&mut self, start: Tick) -> bool {
        let Some((rate, drop_frame)) = self.labels else { return false };
        let origin = rate.tick_of(label_frame(start, rate, drop_frame));
        if origin <= Tick::ZERO || self.cues.iter().any(|c| c.start < origin) {
            return false;
        }
        for c in &mut self.cues {
            c.start -= origin;
            c.end -= origin;
            for w in &mut c.words {
                w.0 -= origin;
                w.1 -= origin;
            }
        }
        true
    }

    /// Snap cue times to frame boundaries of `rate` (nearest), keeping every cue at least one frame
    /// long and removing overlaps (a cue is cut where the next one starts).
    pub fn snap_to_frames(&mut self, rate: FrameRate) {
        for c in &mut self.cues {
            c.start = rate.snap_nearest(c.start);
            c.end = rate.snap_nearest(c.end).max(c.start + rate.frame_duration());
        }
        self.normalize();
    }

    /// Sort by start, drop empty cues and cut overlaps.
    pub fn normalize(&mut self) {
        self.cues.retain(|c| c.end > c.start);
        self.cues.sort_by_key(|c| (c.start, c.end));
        let mut out: Vec<Cue> = Vec::with_capacity(self.cues.len());
        for c in self.cues.drain(..) {
            let mut c = c;
            if let Some(prev) = out.last_mut()
                && c.start < prev.end
            {
                if c.start > prev.start {
                    prev.end = c.start;
                } else {
                    // same start: keep the first, shift this one after it
                    c.start = prev.end;
                    if c.end <= c.start {
                        self.warnings.push(format!("dropped overlapping cue \"{}\"", c.text.lines().next().unwrap_or("")));
                        continue;
                    }
                }
            }
            out.push(c);
        }
        self.cues = out;
    }
}

/// Guess a caption format from content (and the file extension as a hint).
pub fn detect(bytes: &[u8], ext: Option<&str>) -> Option<Format> {
    if stl::sniff(bytes) {
        return Some(Format::Stl);
    }
    let text = decode_text(&bytes[..bytes.len().min(4096)]);
    let head = text.trim_start_matches('\u{feff}').trim_start();
    if head.starts_with("WEBVTT") {
        return Some(Format::WebVtt);
    }
    if head.starts_with("Scenarist_SCC") {
        return Some(Format::Scc);
    }
    if head.starts_with("File Format=MacCaption_MCC") {
        return Some(Format::Mcc);
    }
    let ext = ext.map(|e| e.trim_start_matches('.').to_ascii_lowercase());
    if head.get(..13).is_some_and(|h| h.eq_ignore_ascii_case("[script info]"))
        || (matches!(ext.as_deref(), Some("ass" | "ssa"))
            && head.lines().take(400).any(|l| l.trim().eq_ignore_ascii_case("[events]") || l.trim_start().starts_with("Dialogue:")))
    {
        return Some(Format::Ass);
    }
    if (head.starts_with('<') && (head.contains("<tt ") || head.contains("<tt>") || head.contains(":tt ")))
        && (head.contains("ns/ttml") || head.contains("ttaf1"))
    {
        let legacy = head.contains("ttaf1") || head.contains("dfxp");
        return Some(if ext.as_deref() == Some("dfxp") || (legacy && ext.as_deref() != Some("ttml")) { Format::Dfxp } else { Format::Ttml });
    }
    let has_arrow_timing = head.lines().take(40).any(|l| srt::parse_timing_line(l).is_some());
    match ext.as_deref() {
        Some("srt") if has_arrow_timing || head.is_empty() => Some(Format::Srt),
        Some("vtt") if has_arrow_timing => Some(Format::WebVtt),
        Some("srt" | "vtt" | "scc" | "mcc" | "stl" | "ttml" | "dfxp" | "xml" | "ass" | "ssa") => None,
        _ if has_arrow_timing => Some(Format::Srt),
        _ => None,
    }
}

/// Parse caption bytes.
pub fn parse(bytes: &[u8], format: Format) -> Result<Document> {
    if format == Format::Stl {
        return stl::parse(bytes);
    }
    let text = decode_text(bytes);
    match format {
        Format::Srt => srt::parse(&text),
        Format::WebVtt => vtt::parse(&text),
        Format::Scc => scc::parse(&text),
        Format::Mcc => mcc::parse(&text),
        Format::Ttml | Format::Dfxp => ttml::parse(&text),
        Format::Ass => ass::parse(&text),
        Format::Stl => stl::parse(bytes),
    }
}

/// Options for [`write`].
#[derive(Clone, Copy, Debug)]
pub struct WriteOptions {
    /// SCC / MCC: drop-frame timecode (the usual choice for 29.97 fps).
    pub drop_frame: bool,
    /// The sequence frame rate: TTML (IMSC1) writes exact frame times at it; EBU STL picks
    /// `STL25.01` or `STL30.01` from it (None = 25 fps). Other formats ignore it.
    pub rate: Option<FrameRate>,
    /// MCC: a packet on every frame from the start to this time (the end of the programme), with
    /// no caption data where there is none, as SDI and frame-wrapped MXF carry one per frame.
    /// The frames are MCC's 29.97 fps ones, so this is one packet per video frame only for
    /// 29.97 fps video. None (the default) writes only the frames that carry caption data. At
    /// most [`mcc::MAX_PADDED_FRAMES`] (24 hours) are filled. With it, a first caption that
    /// starts too soon after frame 0 to be loaded before it is painted on in CEA-608 from its
    /// start frame (see the [`scc`] module).
    pub every_frame_until: Option<Tick>,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self { drop_frame: true, rate: None, every_frame_until: None }
    }
}

/// Write a document.
pub fn write(doc: &Document, format: Format, opts: WriteOptions) -> Vec<u8> {
    match format {
        Format::Srt => srt::write(doc).into_bytes(),
        Format::WebVtt => vtt::write(doc).into_bytes(),
        Format::Scc => scc::write(doc, opts.drop_frame).into_bytes(),
        Format::Mcc => mcc::write_padded(doc, opts.drop_frame, true, true, mcc_pad_frames(opts)).into_bytes(),
        Format::Stl => stl::write(doc, opts.rate),
        Format::Ttml => ttml::write(doc, ttml::Flavor::Imsc1, opts.rate, doc.language.as_deref().unwrap_or("")).into_bytes(),
        Format::Dfxp => ttml::write(doc, ttml::Flavor::Dfxp, opts.rate, doc.language.as_deref().unwrap_or("")).into_bytes(),
        Format::Ass => ass::write(doc).into_bytes(),
    }
}

/// [`write`] into `out`. MCC goes out line by line, so a long `every_frame_until` export is never
/// held in memory (wrap a file in a `BufWriter`); the other formats are small and written whole.
pub fn write_to(out: &mut dyn std::io::Write, doc: &Document, format: Format, opts: WriteOptions) -> std::io::Result<()> {
    match format {
        Format::Mcc => mcc::write_padded_to(out, doc, opts.drop_frame, true, true, mcc_pad_frames(opts)),
        _ => out.write_all(&write(doc, format, opts)),
    }
}

/// The MCC frames `opts.every_frame_until` asks for: those that start before it, so a last
/// partial frame gets its packet too.
fn mcc_pad_frames(opts: WriteOptions) -> i64 {
    opts.every_frame_until.map_or(0, |end| {
        let f = mcc::RATE.frame_at(end);
        if mcc::RATE.tick_of(f) < end { f.saturating_add(1) } else { f }
    })
}

/// Decode text bytes: UTF-8 (BOM stripped), UTF-16 with BOM, else Windows-1252. Line endings are
/// normalised to `\n`.
pub fn decode_text(bytes: &[u8]) -> String {
    let s = if let Some(rest) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        String::from_utf8_lossy(rest).into_owned()
    } else if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let le = bytes[0] == 0xff;
        let units: Vec<u16> =
            bytes[2..].as_chunks::<2>().0.iter().map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&units)
    } else {
        match std::str::from_utf8(bytes) {
            Ok(s) => s.to_string(),
            Err(_) => bytes.iter().map(|&b| cp1252(b)).collect(),
        }
    };
    let s = s.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(s);
    if s.contains('\r') { s.replace("\r\n", "\n").replace('\r', "\n") } else { s }
}

fn cp1252(b: u8) -> char {
    const HI: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™',
        'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
    ];
    if (0x80..0xa0).contains(&b) { HI[(b - 0x80) as usize] } else { b as char }
}

pub(crate) const TICKS_PER_MS: i64 = TICKS_PER_SECOND / 1000;

/// Parse `[H…:]MM:SS[.,]fff` (the fraction may have 1–9 digits) into ticks.
pub fn parse_clock(s: &str) -> Option<Tick> {
    let s = s.trim();
    let (hms, frac) = match s.find([',', '.']) {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => (s, ""),
    };
    let parts: Vec<&str> = hms.split(':').collect();
    let num = |p: &str| -> Option<i64> { if !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()) { p.parse().ok() } else { None } };
    let (h, m, sec) = match parts.as_slice() {
        [h, m, s] => (num(h)?, num(m)?, num(s)?),
        [m, s] => (0, num(m)?, num(s)?),
        _ => return None,
    };
    if m >= 60 || sec >= 60 || h > 9999 {
        return None;
    }
    let mut ticks = ((h * 60 + m) * 60 + sec) * TICKS_PER_SECOND;
    if !frac.is_empty() {
        if frac.len() > 9 || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let d: i64 = frac.parse().ok()?;
        ticks += (d as i128 * TICKS_PER_SECOND as i128 / 10i128.pow(frac.len() as u32)) as i64;
    }
    Some(Tick(ticks))
}

/// Format ticks as `HH:MM:SS<sep>mmm` (rounded to the nearest millisecond).
pub fn format_clock(t: Tick, sep: char) -> String {
    // The rounding addition must not overflow for an input-derived Tick near i64::MAX.
    let ms = (i128::from(t.0.max(0)) + i128::from(TICKS_PER_MS) / 2) / i128::from(TICKS_PER_MS);
    let (h, m, s, f) = (ms / 3_600_000, (ms / 60_000) % 60, (ms / 1000) % 60, ms % 1000);
    format!("{h:02}:{m:02}:{s:02}{sep}{f:03}")
}

/// Build a caption track from a document, in the document's language when it has one (else
/// the default, `en`). Ids are allocated with `alloc`.
pub fn track_from_document(doc: &Document, id: TrackId, name: &str, format: CaptionFormat, alloc: &mut dyn FnMut() -> u64) -> CaptionTrack {
    let mut t = CaptionTrack::new(id, name.to_string(), format);
    if let Some(language) = &doc.language {
        t.language = language.clone();
    }
    t.vtt_blocks = doc.blocks.clone();
    if let Some(style) = &doc.style {
        t.style = style.clone();
    }
    t.captions = doc
        .cues
        .iter()
        .filter(|c| c.end > c.start)
        .map(|c| {
            let mut cap = Caption {
                id: ClipId(alloc()),
                start: c.start,
                duration: c.end - c.start,
                text: c.text.clone(),
                speaker: c.speaker.clone(),
                cue_id: c.id.clone(),
                settings: c.settings.clone(),
                words: Vec::new(),
            };
            let words: Vec<(String, Tick, Tick)> = c.words.iter().map(|(s, e, w)| (w.clone(), *s, *e)).collect();
            cap.set_word_times(&words);
            cap
        })
        .collect();
    t.sort();
    t
}

/// The document for a caption track (for export). `offset` is subtracted from every time (export
/// of a range starting later than zero).
pub fn document_from_track(t: &CaptionTrack, offset: Tick) -> Document {
    Document {
        cues: t
            .captions
            .iter()
            .filter(|c| c.end() > offset)
            .map(|c| Cue {
                start: (c.start - offset).max(Tick::ZERO),
                end: c.end() - offset,
                text: c.text.clone(),
                speaker: c.speaker.clone(),
                id: c.cue_id.clone(),
                settings: c.settings.clone(),
                words: c
                    .words
                    .iter()
                    .map(|w| (Tick(c.start.0.saturating_add(w.start.0)) - offset, Tick(c.start.0.saturating_add(w.end.0)) - offset, w.text.clone()))
                    .collect(),
            })
            .collect(),
        blocks: t.vtt_blocks.clone(),
        warnings: Vec::new(),
        style: Some(t.style.clone()),
        language: Some(t.language.clone()).filter(|l| !l.is_empty()),
        start_timecode: Tick::ZERO,
        labels: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A start time code keeps its label from a sequence's rate to the SCC / MCC 29.97 grid.
    #[test]
    fn start_timecode_labels_carry_across_rates() {
        let secs = |s: i64| Tick(TICKS_PER_SECOND * s);
        let scc = FrameRate::FPS_29_97;
        // 01:00:00:00 at 25, 24 and 29.97 drop-frame all read as one hour
        assert_eq!(label_time(90_000, FrameRate::FPS_25, false), secs(3600));
        assert_eq!(label_time(86_400, FrameRate::FPS_23_976, false), secs(3600));
        assert_eq!(label_time(107_892, scc, true), secs(3600));
        assert_eq!(label_time(108_000, scc, false), secs(3600));
        // 01:00:02:00 at 25 fps is 01:00:02;00 drop-frame and 01:00:02:00 non-drop at 29.97
        let two = label_time(90_050, FrameRate::FPS_25, false);
        assert_eq!(filmcraft_time::format_timecode_frames(label_frame(two, scc, true), scc, true), "01;00;02;00");
        assert_eq!(filmcraft_time::format_timecode_frames(label_frame(two, scc, false), scc, false), "01:00:02:00");
        // a frame's share of a second goes to the nearest 29.97 label frame
        assert_eq!(label_frame(label_time(90_001, FrameRate::FPS_25, false), scc, false), 108_001);
        // drop-frame on a rate that has none counts non-drop
        assert_eq!(label_time(90_000, FrameRate::FPS_25, true), secs(3600));
        // hostile values neither panic nor go negative
        assert_eq!(label_time(-5, FrameRate::FPS_25, false), Tick::ZERO);
        assert!(label_time(i64::MAX, FrameRate::FPS_25, false) > Tick::ZERO);
        assert_eq!(label_frame(Tick(i64::MIN), scc, true), 0);
        assert!(label_frame(Tick(i64::MAX), scc, true) > 0);
        let hostile = FrameRate::new(i64::MAX, 1);
        let _ = (label_time(i64::MAX, hostile, true), label_frame(Tick(i64::MAX), hostile, false));
        let zero = FrameRate { num: 0, den: 0 };
        let _ = (label_time(i64::MAX, zero, true), label_frame(Tick(i64::MAX), zero, true));
    }

    /// `count_from` moves cues only when the file has labels and every cue is at or after the
    /// start time code; a hostile start neither panics nor moves anything.
    #[test]
    fn count_from_only_moves_cues_at_or_after_the_start() {
        let rate = FrameRate::FPS_29_97;
        let cue = |f: i64| Cue { start: rate.tick_of(f), end: rate.tick_of(f + 30), ..Default::default() };
        let hour = Tick(3600 * TICKS_PER_SECOND);
        let mut unlabelled = Document { cues: vec![cue(108_000)], ..Default::default() };
        assert!(!unlabelled.count_from(hour), "no labels: not an SCC or MCC file");
        let mut doc = Document { cues: vec![cue(108_030)], labels: Some((rate, false)), ..Default::default() };
        for start in [Tick::ZERO, Tick(-1), Tick(i64::MIN), Tick(i64::MAX)] {
            assert!(!doc.clone().count_from(start), "{start:?}");
        }
        assert!(doc.count_from(hour));
        assert_eq!(doc.cues[0].start, rate.tick_of(30));
    }

    /// `write_to` streams the same bytes `write` returns, for every format and a padded MCC, and
    /// a padded MCC covers every 29.97 frame that starts before `every_frame_until`.
    #[test]
    fn write_to_matches_write() {
        let cue = Cue { start: Tick(TICKS_PER_SECOND), end: Tick(2 * TICKS_PER_SECOND), text: "Hello".into(), ..Default::default() };
        let doc = Document { cues: vec![cue], ..Default::default() };
        let padded = WriteOptions { every_frame_until: Some(Tick(3 * TICKS_PER_SECOND)), ..Default::default() };
        for (format, opts) in Format::ALL.map(|f| (f, WriteOptions::default())).into_iter().chain([(Format::Mcc, padded)]) {
            let mut out = Vec::new();
            write_to(&mut out, &doc, format, opts).unwrap();
            assert_eq!(out, write(&doc, format, opts), "{format:?}");
        }
        let packets = |opts: WriteOptions| String::from_utf8(write(&doc, Format::Mcc, opts)).unwrap().lines().filter(|l| l.contains('\t')).count();
        // 3 s is 89.91 frames at 29.97: frames 0..=89 start before it
        assert_eq!(packets(padded), 90);
        assert_eq!(packets(WriteOptions { every_frame_until: Some(mcc::RATE.tick_of(90)), ..Default::default() }), 90);
        assert_eq!(packets(WriteOptions { every_frame_until: Some(mcc::RATE.tick_of(90) + Tick(1)), ..Default::default() }), 91);
        let sparse = packets(WriteOptions::default());
        for end in [Tick::ZERO, Tick(-1), Tick(i64::MIN)] {
            assert_eq!(packets(WriteOptions { every_frame_until: Some(end), ..Default::default() }), sparse, "{end:?}");
        }
    }

    #[test]
    fn clock() {
        assert_eq!(parse_clock("00:00:01,500"), Some(Tick(TICKS_PER_SECOND * 3 / 2)));
        assert_eq!(parse_clock("01:02.25"), Some(Tick(TICKS_PER_SECOND * 62 + TICKS_PER_SECOND / 4)));
        assert_eq!(parse_clock("100:00:00.000"), Some(Tick(TICKS_PER_SECOND * 360_000)));
        assert_eq!(parse_clock("00:61:00,000"), None);
        assert_eq!(parse_clock("aa:00:00,000"), None);
        assert_eq!(format_clock(Tick(TICKS_PER_SECOND * 3723 + TICKS_PER_MS * 45), ','), "01:02:03,045");
        assert!(format_clock(Tick(i64::MAX), ',').ends_with(",077"));
        assert_eq!(format_clock(Tick(i64::MIN), '.'), "00:00:00.000");
    }

    #[test]
    fn decode() {
        assert_eq!(decode_text(b"\xef\xbb\xbfa\r\nb\rc"), "a\nb\nc");
        assert_eq!(decode_text(&[0xff, 0xfe, b'h', 0, b'i', 0]), "hi");
        assert_eq!(decode_text(b"caf\xe9 \x93x\x94"), "café “x”");
    }

    #[test]
    fn detects() {
        assert_eq!(detect(b"WEBVTT\n\n00:01.000 --> 00:02.000\nhi\n", Some("vtt")), Some(Format::WebVtt));
        assert_eq!(detect(b"1\n00:00:01,000 --> 00:00:02,000\nhi\n", Some("srt")), Some(Format::Srt));
        assert_eq!(detect(b"Scenarist_SCC V1.0\n\n00:00:00;00\t9420\n", Some("scc")), Some(Format::Scc));
        assert_eq!(detect(b"hello", Some("srt")), None);
        assert_eq!(detect(b"<xml/>", None), None);
        assert_eq!(detect(b"File Format=MacCaption_MCC V1.0\n", Some("mcc")), Some(Format::Mcc));
        let ttml = b"<?xml version=\"1.0\"?><tt xmlns=\"http://www.w3.org/ns/ttml\"><body/></tt>";
        assert_eq!(detect(ttml, Some("ttml")), Some(Format::Ttml));
        assert_eq!(detect(ttml, Some("dfxp")), Some(Format::Dfxp));
        assert_eq!(detect(b"<tt xmlns=\"http://www.w3.org/2006/10/ttaf1\"></tt>", Some("xml")), Some(Format::Dfxp));
        let stl = stl::write(&Document::default(), None);
        assert_eq!(detect(&stl, Some("stl")), Some(Format::Stl));
        assert_eq!(detect(b"\xef\xbb\xbf[Script Info]\r\nScriptType: v4.00+\r\n", None), Some(Format::Ass));
        assert_eq!(detect(b"[script info]\n", Some("txt")), Some(Format::Ass));
        assert_eq!(detect(b"[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,x\n", Some("ssa")), Some(Format::Ass));
        assert_eq!(detect(b"hello", Some("ass")), None);
        assert_eq!(Format::from_name("ssa"), Some(Format::Ass));
        for f in Format::ALL {
            assert_eq!(Format::from_name(f.extension()), Some(f));
        }
    }

    #[test]
    fn normalize_cuts_overlaps() {
        let c = |s: i64, e: i64| Cue { start: Tick(s), end: Tick(e), text: "x".into(), ..Default::default() };
        let mut d = Document { cues: vec![c(10, 20), c(0, 15), c(10, 12)], ..Default::default() };
        d.normalize();
        let r: Vec<(i64, i64)> = d.cues.iter().map(|c| (c.start.0, c.end.0)).collect();
        assert_eq!(r, vec![(0, 10), (10, 12), (12, 20)]);
    }
}
