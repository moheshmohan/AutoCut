//! Clean-room Ogg demuxer, written from RFC 3533 (the Ogg encapsulation format), RFC 7845 (Ogg
//! Opus) and the Vorbis I specification's Ogg mapping (section A).
//!
//! [`open`] reads every page (capture pattern, header, lacing values, CRC-32 checked; damaged
//! regions are skipped by searching for the next `OggS`), groups them by logical bitstream and
//! assembles packets — including packets that continue across pages — as lists of byte ranges,
//! with the granule position of the page each packet completes on. Codec headers (Opus:
//! `OpusHead` + `OpusTags`; Vorbis: identification, comment, setup) are collected separately from
//! the audio packets.
//!
//! [`OpusTiming`] implements RFC 7845 §4: packet start positions from granule positions and
//! TOC-derived durations, the pre-skip, and end trimming of the final page, so a player can seek
//! to any 48 kHz sample.
//!
//! [`VorbisModes`] reads how long each Vorbis packet is (the identification header's block sizes
//! and the setup header's modes, Vorbis I §4.2.2, §4.2.4 and §4.3.8) without decoding, for any
//! container that carries Vorbis (Matroska stamps its packets too coarsely to place them).
//! [`VorbisTiming`] places each packet of an Ogg Vorbis stream from those durations and the
//! pages' granule positions (§A.2): the first page's negative start, a page holding only the
//! priming packet, a damaged (raised) first granule, and the final page's end trimming.
//!
//! Layer L0: no dependencies beyond `std`, no `unsafe`, builds for `wasm32-unknown-unknown`.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

mod vorbis;

use std::collections::HashMap;
use std::fmt;
use std::io;

pub use vorbis::{VorbisModes, VorbisTiming};

/// Random-access, read-only byte source (same shape as the other FilmCraft demuxers').
pub trait ByteSource {
    fn len(&self) -> u64;
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl ByteSource for [u8] {
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let eof = || io::Error::new(io::ErrorKind::UnexpectedEof, "read past end");
        let a = usize::try_from(offset).map_err(|_| eof())?;
        buf.copy_from_slice(self.get(a..a.checked_add(buf.len()).ok_or_else(eof)?).ok_or_else(eof)?);
        Ok(())
    }
}

impl ByteSource for Vec<u8> {
    fn len(&self) -> u64 {
        self.as_slice().len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.as_slice().read_at(offset, buf)
    }
}

impl<T: ByteSource + ?Sized> ByteSource for &T {
    fn len(&self) -> u64 {
        (**self).len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        (**self).read_at(offset, buf)
    }
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// No Ogg page found.
    NotOgg,
    Invalid(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::NotOgg => write!(f, "not an Ogg file"),
            Error::Invalid(s) => write!(f, "invalid Ogg: {s}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// The capture pattern at the start of a file.
pub fn sniff(head: &[u8]) -> bool {
    head.len() >= 27 && &head[..4] == b"OggS" && head[4] == 0
}

/// CRC-32 of RFC 3533 §6: polynomial 0x04C11DB7, initial value 0, no reflection, no final XOR.
pub fn crc32(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

/// `CRC_TABLES[k][b]`: the CRC register after feeding byte `b` followed by `k` zero bytes
/// (slice-by-16: sixteen independent lookups per 16 input bytes instead of a serial chain of 16).
static CRC_TABLES: [[u32; 256]; 16] = crc_tables();

const fn crc_tables() -> [[u32; 256]; 16] {
    let mut t = [[0u32; 256]; 16];
    let mut i = 0;
    while i < 256 {
        let mut r = (i as u32) << 24;
        let mut b = 0;
        while b < 8 {
            r = if r & 0x8000_0000 != 0 { (r << 1) ^ 0x04C1_1DB7 } else { r << 1 };
            b += 1;
        }
        t[0][i] = r;
        i += 1;
    }
    let mut k = 1;
    while k < 16 {
        let mut i = 0;
        while i < 256 {
            let p = t[k - 1][i];
            t[k][i] = (p << 8) ^ t[0][(p >> 24) as usize];
            i += 1;
        }
        k += 1;
    }
    t
}

/// Continue an RFC 3533 CRC-32 over `data` from register `crc`.
pub fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    let t = &CRC_TABLES;
    let (chunks, rest) = data.as_chunks::<16>();
    for c in chunks {
        let w = crc ^ u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        crc = t[15][(w >> 24) as usize]
            ^ t[14][((w >> 16) & 0xFF) as usize]
            ^ t[13][((w >> 8) & 0xFF) as usize]
            ^ t[12][(w & 0xFF) as usize]
            ^ t[11][c[4] as usize]
            ^ t[10][c[5] as usize]
            ^ t[9][c[6] as usize]
            ^ t[8][c[7] as usize]
            ^ t[7][c[8] as usize]
            ^ t[6][c[9] as usize]
            ^ t[5][c[10] as usize]
            ^ t[4][c[11] as usize]
            ^ t[3][c[12] as usize]
            ^ t[2][c[13] as usize]
            ^ t[1][c[14] as usize]
            ^ t[0][c[15] as usize];
    }
    rest.iter().fold(crc, |c, &b| (c << 8) ^ t[0][((c >> 24) as u8 ^ b) as usize])
}

/// The codec of a logical bitstream (from its first packet).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Opus,
    Vorbis,
    Flac,
    Theora,
    Speex,
    Unknown,
}

impl Codec {
    fn of(first: &[u8]) -> Codec {
        if first.starts_with(b"OpusHead") {
            Codec::Opus
        } else if first.starts_with(b"\x01vorbis") {
            Codec::Vorbis
        } else if first.starts_with(b"\x7fFLAC") {
            Codec::Flac
        } else if first.starts_with(b"\x80theora") {
            Codec::Theora
        } else if first.starts_with(b"Speex   ") {
            Codec::Speex
        } else {
            Codec::Unknown
        }
    }
    /// Header packets before the audio packets.
    fn header_count(self) -> usize {
        match self {
            Codec::Opus => 2,
            Codec::Vorbis | Codec::Theora => 3,
            Codec::Speex => 2,
            Codec::Flac | Codec::Unknown => 1,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Codec::Opus => "Opus",
            Codec::Vorbis => "Vorbis",
            Codec::Flac => "FLAC",
            Codec::Theora => "Theora",
            Codec::Speex => "Speex",
            Codec::Unknown => "unknown",
        }
    }
}

/// A packet: its byte ranges (a packet may span pages) and the granule position of the page it
/// completes on when it is that page's last completed packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub parts: Vec<(u64, u32)>,
    pub size: u32,
    /// Granule position of the completing page if this is the last packet completed on it.
    pub granule: Option<i64>,
    /// Index of the page (within the stream) the packet completes on.
    pub page: u32,
    /// The packet completes on the stream's end-of-stream page.
    pub eos: bool,
    /// The first bytes of the packet (TOC for Opus, packet type for Vorbis).
    pub prefix: [u8; 2],
}

/// A logical bitstream.
#[derive(Clone, Debug)]
pub struct Stream {
    pub serial: u32,
    pub codec: Codec,
    /// Codec header packets (contents).
    pub headers: Vec<Vec<u8>>,
    /// Data packets after the headers.
    pub packets: Vec<Packet>,
    pub pages: u32,
    /// Granule position of the last page with one.
    pub last_granule: Option<i64>,
    pub saw_eos: bool,
}

/// An opened Ogg file.
#[derive(Clone, Debug)]
pub struct OggFile {
    pub streams: Vec<Stream>,
    /// Pages dropped for a bad CRC, lost sync, truncation…
    pub warnings: Vec<String>,
}

struct Partial {
    parts: Vec<(u64, u32)>,
    size: u32,
    prefix: Vec<u8>,
}

/// Memory budget for the packet lists `open` builds, in bytes (256 MiB; about 4.8 million packets).
/// Zero-length packets cost one lacing byte each in the file but a whole [`Packet`] in memory, so
/// without a bound a small hostile file could make `open` allocate about fifty times its own size.
///
/// The budget is global: it is shared by all logical bitstreams of the file. It counts each audio
/// [`Packet`] struct plus its `parts` entries (at their final count, so a packet spanning pages is
/// charged once). It does not count allocator overhead or `Vec` capacity, so the real memory use
/// for many small packets can be roughly twice the budget. Header packets and the per-stream
/// structures are not charged either.
pub const PACKET_BUDGET_BYTES: usize = 256 << 20;

/// What one packet costs against the budget: the struct plus its byte ranges.
fn packet_cost(p: &Packet) -> usize {
    std::mem::size_of::<Packet>().saturating_add(p.parts.len().saturating_mul(std::mem::size_of::<(u64, u32)>()))
}

/// Cap on the packets kept from one file, all streams and headers together.
const MAX_PACKETS: usize = 1 << 26;
/// Bytes of file each kept packet needs beyond the first `MIN_PACKET_ALLOWANCE`. A kept packet
/// takes about 60 bytes of memory and a zero lacing value describes one in a single byte, so
/// without this a file could make the packet lists about 60 times its own size.
const FILE_BYTES_PER_PACKET: u64 = 8;
/// Packets any file may keep, however short.
const MIN_PACKET_ALLOWANCE: usize = 1 << 20;
/// Warnings kept about damaged pages; the rest are counted in one closing warning.
const MAX_DAMAGE_WARNINGS: usize = 1024;

/// The warnings of [`open`]: those about damaged pages are capped at `MAX_DAMAGE_WARNINGS`, so a
/// file of damage cannot make a warning per byte.
#[derive(Default)]
struct Warnings {
    list: Vec<String>,
    damage: usize,
}

impl Warnings {
    fn push(&mut self, warning: String) {
        self.list.push(warning);
    }
    fn damage(&mut self, warning: impl FnOnce() -> String) {
        if self.damage < MAX_DAMAGE_WARNINGS {
            self.list.push(warning());
        }
        self.damage = self.damage.saturating_add(1);
    }
    fn finish(mut self) -> Vec<String> {
        if let Some(more) = self.damage.checked_sub(MAX_DAMAGE_WARNINGS).filter(|&n| n > 0) {
            self.list.push(format!("{more} more damaged regions not listed"));
        }
        self.list
    }
}

/// Read every page and assemble the packets of every logical bitstream.
///
/// Stops with a warning, keeping what it has, once the packet lists would exceed
/// [`PACKET_BUDGET_BYTES`].
pub fn open(src: &(impl ByteSource + ?Sized)) -> Result<OggFile> {
    open_with_packet_budget(src, PACKET_BUDGET_BYTES)
}

/// [`open`] with an explicit packet memory budget in bytes (a test hook for small budgets).
fn open_with_packet_budget(src: &(impl ByteSource + ?Sized), packet_budget: usize) -> Result<OggFile> {
    let len = src.len();
    let mut streams: Vec<Stream> = Vec::new();
    let mut by_serial: HashMap<u32, usize> = HashMap::new();
    // the page sequence number the next page of each stream (by index in `streams`) should carry
    let mut next_seq: Vec<Option<u32>> = Vec::new();
    let mut partial: HashMap<u32, Partial> = HashMap::new();
    let mut warnings = Warnings::default();
    let mut pos = 0u64;
    let mut found_any = false;
    let mut recovery_budget: usize = 64 << 20;
    let mut packet_bytes: usize = 0;
    let mut packets_left = usize::try_from(len / FILE_BYTES_PER_PACKET).unwrap_or(usize::MAX).clamp(MIN_PACKET_ALLOWANCE, MAX_PACKETS);
    let mut budget_hit = false;
    let mut hdr = [0u8; 27 + 255];
    'pages: while pos + 27 <= len {
        src.read_at(pos, &mut hdr[..27])?;
        if &hdr[..4] != b"OggS" || hdr[4] != 0 {
            recovery_budget = recovery_budget.saturating_sub(27);
            match find_capture(src, pos + 1, len, &mut recovery_budget)? {
                Some(p) => {
                    if found_any {
                        warnings.damage(|| format!("lost sync at byte {pos}; resumed at {p}"));
                    }
                    pos = p;
                    continue;
                }
                None => {
                    if recovery_budget == 0 {
                        warnings.push(format!("gave up resynchronising after byte {pos}"));
                    }
                    break;
                }
            }
        }
        let nseg = hdr[26] as usize;
        if pos + 27 + nseg as u64 > len {
            warnings.push(format!("truncated page header at byte {pos}"));
            break;
        }
        src.read_at(pos + 27, &mut hdr[27..27 + nseg])?;
        let body_len: u64 = hdr[27..27 + nseg].iter().map(|&b| b as u64).sum();
        let page_len = 27 + nseg as u64 + body_len;
        if pos + page_len > len {
            warnings.push(format!("truncated page at byte {pos}"));
            break;
        }
        let mut page = vec![0u8; page_len as usize];
        src.read_at(pos, &mut page)?;
        let stored_crc = u32::from_le_bytes([page[22], page[23], page[24], page[25]]);
        page[22..26].fill(0);
        if crc32(&page) != stored_crc {
            warnings.damage(|| format!("bad CRC on page at byte {pos}"));
            // a dense run of fake capture patterns would otherwise re-read a page per byte; charge what
            // this candidate cost: the header and segment table at the top, then the whole page again
            recovery_budget = recovery_budget.saturating_sub(27 + nseg + page.len());
            if recovery_budget == 0 {
                warnings.push(format!("gave up resynchronising after byte {pos}"));
                break;
            }
            pos += 1;
            continue;
        }
        found_any = true;
        let flags = page[5];
        let granule = i64::from_le_bytes(page[6..14].try_into().unwrap_or([0; 8]));
        let serial = u32::from_le_bytes([page[14], page[15], page[16], page[17]]);
        let seq = u32::from_le_bytes([page[18], page[19], page[20], page[21]]);
        let lacing = page[27..27 + nseg].to_vec();
        let body_off = pos + 27 + nseg as u64;
        // a beginning-of-stream page for a serial already seen starts the next link of a chained
        // file (RFC 3533 §4), which may reuse the serial; one that carries on the page sequence of
        // a stream with no end-of-stream page yet is a stray flag in that stream
        if flags & 0x02 != 0
            && let Some(&si) = by_serial.get(&serial)
        {
            let saw_eos = streams.get(si).is_some_and(|st| st.saw_eos);
            if !saw_eos && next_seq.get(si).copied().flatten() == Some(seq) {
                warnings.damage(|| format!("stray beginning-of-stream flag on page at byte {pos}, read as part of stream {serial}"));
            } else {
                if !saw_eos {
                    warnings.damage(|| format!("stream {serial} starts again at byte {pos} before its end-of-stream page"));
                }
                by_serial.remove(&serial);
                if partial.remove(&serial).is_some() {
                    warnings.damage(|| format!("incomplete packet before page at byte {pos}"));
                }
            }
        }
        let si = *by_serial.entry(serial).or_insert_with(|| {
            streams.push(Stream { serial, codec: Codec::Unknown, headers: Vec::new(), packets: Vec::new(), pages: 0, last_granule: None, saw_eos: false });
            next_seq.push(None);
            streams.len() - 1
        });
        // a gap in the page sequence numbers is a lost page: a packet it continued is incomplete
        if let Some(expected) = next_seq.get_mut(si) {
            if expected.is_some_and(|n| n != seq) {
                warnings.damage(|| format!("pages missing before page at byte {pos}"));
                partial.remove(&serial);
            }
            *expected = Some(seq.wrapping_add(1));
        }
        let st = &mut streams[si];
        let page_index = st.pages;
        st.pages += 1;
        if flags & 0x04 != 0 {
            st.saw_eos = true;
        }
        // a continued page without a pending packet (lost a page): drop the fragment
        let continued = flags & 0x01 != 0;
        if !continued && partial.remove(&serial).is_some() {
            warnings.damage(|| format!("incomplete packet before page at byte {pos}"));
        }
        let mut completed: Vec<Packet> = Vec::new();
        let mut off = 0u64;
        let mut seg_start = 0u64;
        let mut skip_fragment = continued && !partial.contains_key(&serial);
        for (k, &l) in lacing.iter().enumerate() {
            off += l as u64;
            if l < 255 || k + 1 == nseg {
                let (a, n) = (seg_start, off - seg_start);
                seg_start = off;
                if skip_fragment {
                    if l < 255 {
                        skip_fragment = false;
                    }
                    continue;
                }
                let p = partial.entry(serial).or_insert_with(|| Partial { parts: Vec::new(), size: 0, prefix: Vec::new() });
                if n > 0 {
                    let Some(size) = p.size.checked_add(n as u32) else {
                        warnings.push(format!("packet over 4 GiB dropped at byte {pos}"));
                        partial.remove(&serial);
                        skip_fragment = l == 255;
                        continue;
                    };
                    p.parts.push((body_off + a, n as u32));
                    p.size = size;
                    let s = (body_off - pos + a) as usize;
                    let need = 2usize.saturating_sub(p.prefix.len()).min(n as usize);
                    p.prefix.extend_from_slice(&page[s..s + need]);
                }
                if l < 255
                    && let Some(p) = partial.remove(&serial)
                {
                    let mut prefix = [0u8; 2];
                    prefix[..p.prefix.len().min(2)].copy_from_slice(&p.prefix[..p.prefix.len().min(2)]);
                    completed.push(Packet { parts: p.parts, size: p.size, granule: None, page: page_index, eos: flags & 0x04 != 0, prefix });
                }
            }
        }
        let Some(left) = packets_left.checked_sub(completed.len()) else {
            warnings.push(format!("stopped at byte {pos}: more packets than a file of this size can hold"));
            budget_hit = true;
            break;
        };
        packets_left = left;
        if granule != -1 {
            st.last_granule = Some(granule);
            if let Some(last) = completed.last_mut() {
                last.granule = Some(granule);
            }
        }
        for pk in completed {
            if st.headers.is_empty() && st.packets.is_empty() {
                let data = read_parts(src, &pk.parts)?;
                st.codec = Codec::of(&data);
            }
            if st.headers.len() < st.codec.header_count() && st.packets.is_empty() {
                st.headers.push(read_parts(src, &pk.parts)?);
            } else {
                let cost = packet_cost(&pk);
                match packet_bytes.checked_add(cost) {
                    Some(total) if total <= packet_budget => packet_bytes = total,
                    _ => {
                        warnings.push(format!("stopped reading at byte {pos}: packet list exceeds {} MiB", packet_budget >> 20));
                        budget_hit = true;
                        break 'pages;
                    }
                }
                st.packets.push(pk);
            }
        }
        pos += page_len;
    }
    if !found_any {
        return Err(Error::NotOgg);
    }
    // after a budget stop the cut page may end inside a packet; the budget warning already explains it
    if !partial.is_empty() && !budget_hit {
        warnings.push("file ends inside a packet".into());
    }
    Ok(OggFile { streams, warnings: warnings.finish() })
}

fn find_capture(src: &(impl ByteSource + ?Sized), from: u64, len: u64, budget: &mut usize) -> Result<Option<u64>> {
    let mut at = from;
    // the next page is usually close: start with a small window and grow it, so one resync reads (and
    // is charged) about the distance to the next capture pattern instead of a fixed 1 MiB
    let mut window = 4096usize;
    let mut buf = Vec::new();
    while at + 4 <= len && *budget > 0 {
        let n = ((len - at) as usize).min(window).min(*budget);
        buf.resize(n, 0);
        src.read_at(at, &mut buf)?;
        *budget = budget.saturating_sub(n);
        if let Some(i) = buf.windows(4).position(|w| w == b"OggS") {
            return Ok(Some(at + i as u64));
        }
        if n < 4 {
            break;
        }
        at += (n - 3) as u64;
        window = (window * 2).min(1 << 20);
    }
    Ok(None)
}

fn read_parts(src: &(impl ByteSource + ?Sized), parts: &[(u64, u32)]) -> Result<Vec<u8>> {
    // Ranges come from a scan of some source; check them against this one before sizing a buffer.
    let len = src.len();
    if parts.iter().any(|&(o, n)| o.checked_add(u64::from(n)).is_none_or(|end| end > len)) {
        return Err(Error::Invalid("packet range lies outside the source".into()));
    }
    let mut v = Vec::with_capacity(parts.iter().fold(0usize, |a, p| a.saturating_add(p.1 as usize)));
    for &(o, n) in parts {
        let a = v.len();
        v.resize(a + n as usize, 0);
        src.read_at(o, &mut v[a..])?;
    }
    Ok(v)
}

impl OggFile {
    /// The first stream of `codec`.
    pub fn stream_of(&self, codec: Codec) -> Option<usize> {
        self.streams.iter().position(|s| s.codec == codec)
    }
    /// The bytes of packet `i` of stream `s`.
    pub fn read_packet(&self, src: &(impl ByteSource + ?Sized), s: usize, i: usize) -> Result<Vec<u8>> {
        let p = self.streams.get(s).and_then(|st| st.packets.get(i)).ok_or_else(|| Error::Invalid(format!("no packet {i} in stream {s}")))?;
        read_parts(src, &p.parts)
    }
}

/// Duration of an Opus packet in 48 kHz samples from its TOC (RFC 6716 §3.1); `None` if invalid.
pub fn opus_packet_samples(prefix: [u8; 2], size: u32) -> Option<u32> {
    if size == 0 {
        return None;
    }
    let toc = prefix[0];
    let config = toc >> 3;
    let frame = match config {
        0..=11 => [480, 960, 1920, 2880][(config & 3) as usize],
        12..=15 => [480, 960][(config & 1) as usize],
        _ => [120, 240, 480, 960][(config & 3) as usize],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => {
            if size < 2 {
                return None;
            }
            (prefix[1] & 0x3F) as u32
        }
    };
    let n = frame * frames;
    (n > 0 && n <= 5760).then_some(n)
}

/// RFC 7845 §4 timing of an Opus stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpusTiming {
    pub pre_skip: u32,
    /// Start of each packet's decoded output in output samples (48 kHz): 0 is the first sample
    /// after the pre-skip; the pre-skip samples have negative positions.
    pub starts: Vec<i64>,
    /// Decoded samples of each packet.
    pub durations: Vec<u32>,
    /// Playable samples (end trimming applied).
    pub total: i64,
}

/// Largest granule position [`OpusTiming::of`] trusts: 2^62 samples at 48 kHz is about 3 million years.
pub const MAX_OPUS_GRANULE: i64 = 1 << 62;

impl OpusTiming {
    /// Timing of the Opus stream `s` (`pre_skip` from its `OpusHead`).
    ///
    /// A granule position outside `0..=MAX_OPUS_GRANULE` (a negative value other than -1, or an
    /// absurdly large one) is treated like a missing granule: the page's packets continue from the
    /// previous position instead of jumping to a nonsense one. All arithmetic saturates, so no
    /// file can overflow it. Files with sane granules get the same timing as before.
    ///
    /// A granule position ahead of where the packets before it end leaves a gap (lost pages);
    /// [`Self::bound_gaps`] then limits the silence the gaps may hold by the size of the file.
    ///
    /// The first page's granule position anchors the stream, unless the second page shows it was
    /// raised: a page cannot end after the next one starts, nor after the stream's end on a last
    /// page (which may only trim its own samples). Such a first page is damaged and is placed to
    /// end where the next page starts (before a last page: from 0), instead of putting every later
    /// packet before the start and leaving a stream of zero length.
    pub fn of(stream: &Stream, pre_skip: u32) -> OpusTiming {
        Self::of_with_durations(stream, pre_skip, |packet| opus_packet_samples(packet.prefix, packet.size).unwrap_or(0))
    }

    /// [`Self::of`] with each packet's duration in 48 kHz samples from `duration`, called once per
    /// packet in stream order: a reader that conceals an unreadable packet gives the duration it
    /// conceals it at (the previous packet's), so the packets around it keep their places.
    pub fn of_with_durations(stream: &Stream, pre_skip: u32, duration: impl FnMut(&Packet) -> u32) -> OpusTiming {
        let durations: Vec<u32> = stream.packets.iter().map(duration).collect();
        let n = durations.len();
        let mut ends: Vec<Option<i64>> = vec![None; n];
        let mut i = 0;
        let mut cursor: Option<i64> = None;
        let mut trimmed_end: Option<i64> = None;
        // the packets of the first page with a granule position (`a..=b`) and their samples
        let mut first_page: Option<(usize, usize, i64)> = None;
        let mut granule_pages = 0usize;
        let granule_of = |k: usize| stream.packets.get(k).and_then(|p| p.granule).filter(|g| (0..=MAX_OPUS_GRANULE).contains(g));
        while i < n {
            // packets completing on the same page: i..j, the last carries the page granule
            let mut j = i;
            while j < n && granule_of(j).is_none() {
                j += 1;
            }
            if j == n {
                // trailing packets without a granule (truncated file): continue from the cursor
                let mut c = cursor.unwrap_or(0);
                for k in i..n {
                    c = c.saturating_add(durations[k] as i64);
                    ends[k] = Some(c);
                }
                // the total counts these packets too
                cursor = Some(c);
                break;
            }
            let Some(g) = granule_of(j) else { break };
            let sum: i64 = durations[i..=j].iter().fold(0i64, |a, &d| a.saturating_add(d as i64));
            let eos = stream.packets.get(j).is_some_and(|p| p.eos);
            // the second page with a granule position shows whether the first one's was raised
            if granule_pages == 1
                && let (Some((a, b, first_sum)), Some(first_end)) = (first_page, cursor)
            {
                let next_start = g.saturating_sub(sum);
                let raised = if eos { g < first_end } else { next_start < first_end };
                if raised {
                    let placed_end = if eos { first_sum } else { next_start };
                    let mut e = placed_end;
                    for k in (a..=b).rev() {
                        if let Some(slot) = ends.get_mut(k) {
                            *slot = Some(e);
                        }
                        e = e.saturating_sub(durations.get(k).copied().unwrap_or(0) as i64);
                    }
                    cursor = Some(placed_end);
                }
            }
            let forward = cursor.map(|c| c.saturating_add(sum));
            let end = match forward {
                // end trimming on the last page (RFC 7845 §4.5): keep the forward positions
                Some(f) if eos && g < f => {
                    trimmed_end = Some(g);
                    f
                }
                Some(f) if f == g => f,
                // first page, or a discontinuity: trust the granule (`bound_gaps` bounds the gaps)
                _ => g,
            };
            let mut e = end;
            for k in (i..=j).rev() {
                ends[k] = Some(e);
                e = e.saturating_sub(durations[k] as i64);
            }
            if granule_pages == 0 {
                first_page = Some((i, j, sum));
            }
            granule_pages = granule_pages.saturating_add(1);
            cursor = Some(end);
            i = j + 1;
        }
        let raw_starts: Vec<i64> = ends.iter().zip(&durations).map(|(e, &d)| e.unwrap_or(0).saturating_sub(d as i64)).collect();
        let base = raw_starts.first().copied().unwrap_or(0).max(0);
        let shift = base.saturating_add(pre_skip as i64);
        let starts: Vec<i64> = raw_starts.iter().map(|s| s.saturating_sub(shift)).collect();
        let end_all = trimmed_end.or(cursor).unwrap_or(0);
        let total = end_all.saturating_sub(shift).max(0);
        OpusTiming { pre_skip, starts, durations, total }
    }

    /// Bounds the silence the gaps between this stream's packets leave, for a file of
    /// `file_bytes` bytes (see [`bound_gaps`]); `true` marks a packet that follows a granule
    /// position jump taken out of the timeline.
    pub fn bound_gaps(&mut self, file_bytes: u64) -> Vec<bool> {
        let durations: Vec<u64> = self.durations.iter().map(|&d| u64::from(d)).collect();
        bound_gaps(&mut self.starts, &durations, &mut self.total, file_bytes)
    }
}

/// Bounds the silence that gaps between Ogg packets' places leave (lost pages): `starts` holds
/// each packet's place, `durations` the samples each decodes to and `total` the presented
/// samples, on one timeline. The gaps of a file of `file_bytes` bytes may hold, in all, the
/// samples of one longest packet per byte of the file, so a few damaged bytes cannot declare days
/// of audio. A gap that does not fit in what is left is a damaged granule position: the packets
/// from it on move back by the gap to follow the packet before it, and the packet after it is
/// marked in the result. A later packet placed before the end of the one before it (the granule
/// positions come back down after one damaged page) moves forward to that end, so no two packets
/// overlap. A `total` past the last packet's end shrinks by what stays taken off at the end, so
/// end trimming behind a jump is kept.
pub fn bound_gaps(starts: &mut [i64], durations: &[u64], total: &mut i64, file_bytes: u64) -> Vec<bool> {
    let n = starts.len().min(durations.len());
    let dur = |k: usize| durations.get(k).map_or(0, |&d| i64::try_from(d).unwrap_or(i64::MAX));
    let longest = durations.iter().copied().max().unwrap_or(0).max(1);
    let mut budget = file_bytes.saturating_mul(longest);
    let mut jumps = vec![false; starts.len()];
    // samples taken off the starts from the last damaged granule position on
    let mut shift = 0i64;
    for k in 1..n {
        let (Some(&prev), Some(&here)) = (starts.get(k - 1), starts.get(k)) else { break };
        let expected = prev.saturating_add(dur(k - 1));
        let mut start = here.saturating_sub(shift);
        if start < expected {
            let back = expected.saturating_sub(start);
            shift = shift.saturating_sub(back).max(0);
            start = expected;
        }
        if let Some(frames) = u64::try_from(start.saturating_sub(expected)).ok().filter(|&f| f > 0) {
            if frames <= budget {
                budget -= frames;
            } else {
                shift = shift.saturating_add(start.saturating_sub(expected));
                start = expected;
                if let Some(jump) = jumps.get_mut(k) {
                    *jump = true;
                }
            }
        }
        if let Some(slot) = starts.get_mut(k) {
            *slot = start;
        }
    }
    // A total past the last packet's end is on the jumped timeline; one within it (a last page
    // whose granule position came back down) already leaves the jump out.
    let end = n.checked_sub(1).and_then(|k| starts.get(k).map(|&s| s.saturating_add(dur(k)))).unwrap_or(0);
    if shift > 0 && *total > end {
        *total = total.saturating_sub(shift).max(0);
    }
    jumps
}

/// Vorbis identification header fields (Vorbis I §4.2.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VorbisInfo {
    pub channels: u8,
    pub sample_rate: u32,
    pub bitrate_nominal: i32,
    /// The short block size in samples (`1 << exponent`, the low four bits of byte 28).
    pub blocksize_0: u32,
    /// The long block size in samples (the high four bits of byte 28).
    pub blocksize_1: u32,
}

impl VorbisInfo {
    pub fn parse(h: &[u8]) -> Option<VorbisInfo> {
        if h.len() < 30 || !h.starts_with(b"\x01vorbis") {
            return None;
        }
        Some(VorbisInfo {
            channels: h[11],
            sample_rate: u32::from_le_bytes([h[12], h[13], h[14], h[15]]),
            bitrate_nominal: i32::from_le_bytes([h[20], h[21], h[22], h[23]]),
            blocksize_0: 1 << (h[28] & 0x0F),
            blocksize_1: 1 << (h[28] >> 4),
        })
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod vorbis_tests;
