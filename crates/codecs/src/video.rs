//! The video decoder trait and the built-in Motion-JPEG decoder.

use filmcraft_frame::VideoFrame;
use filmcraft_isobmff::{CodecConfig, SampleEntry};

use crate::{CodecError, Result};

/// A decoded picture with its presentation timestamp (track timescale).
pub struct DecodedFrame {
    pub pts: i64,
    pub frame: VideoFrame,
    /// Decoded in draft mode ([`VideoDecoder::set_draft`]): approximate, for reduced-resolution
    /// playback only.
    pub draft: bool,
}

/// A stateful video decoder. Samples are fed in decode order; pictures come out in
/// presentation order (a decoder with reordering may return zero or several per call).
pub trait VideoDecoder: Send {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>>;
    /// Drain pictures held for reordering (end of stream / before a seek).
    fn flush(&mut self) -> Vec<DecodedFrame>;
    /// Forget all state (called after seeking to a sync sample).
    fn reset(&mut self);
    fn name(&self) -> &str;
    /// Every picture is coded independently (no reordering, no references), so frames can be
    /// decoded in any order and in parallel by separate decoder instances.
    fn intra_only(&self) -> bool {
        false
    }
    /// Whether decoding can start at `sample` (`None`: unknown, trust the container's sync flags).
    /// Containers may flag samples as sync that the codec cannot start from (an MP4 without
    /// `stss` marks every sample), so codecs that can tell say so.
    fn is_random_access(&self, _sample: &[u8]) -> Option<bool> {
        None
    }
    /// Whether `sample` can be left out without changing any other picture: a non-reference
    /// picture. Decoding forward to a frame while catching up skips such samples when their
    /// frames are late ([`filmcraft_media::cancel::catch_up`]). False when unknown.
    fn is_disposable(&self, _sample: &[u8]) -> bool {
        false
    }
    /// Draft decoding for reduced-resolution playback (off by default; see
    /// [`filmcraft_media::cancel::with_draft`]): samples fed from now on may be decoded with
    /// shortcuts that only change pictures nothing references, which come out flagged
    /// [`DecodedFrame::draft`]. Decoders without such a mode ignore it.
    fn set_draft(&mut self, _on: bool) {}
    /// Made with fewer worker threads than a decoder for playback gets, because it was made for
    /// background work ([`filmcraft_media::cancel::with_background`]). A request for a monitor
    /// replaces such a decoder.
    fn thread_limited(&self) -> bool {
        false
    }
    /// What went wrong in the last [`Self::flush`], which can only return pictures: a decoder that
    /// works asynchronously may learn there that an earlier sample failed. Taken by the call.
    fn flush_error(&mut self) -> Option<CodecError> {
        None
    }
    /// The decoder failed too far from a random-access sample to carry on from where it is: only a
    /// [`Self::reset`] and such a sample bring it back, and then every picture comes out again.
    fn must_restart(&self) -> bool {
        false
    }
}

/// Worker threads of the H.264 decoders made for background work (thumbnails): a frame-threaded
/// 4K decoder holds `threads + 2` pictures in flight (~0.5 GB with 16 threads), and the frame
/// workers already decode different files in parallel.
const BACKGROUND_H264_THREADS: usize = 2;

/// NAL unit headers of a length-prefixed (avcC / hvcC) sample: the first two bytes of each unit.
fn nal_headers(sample: &[u8], length_size: usize) -> impl Iterator<Item = (u8, u8)> + '_ {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        if length_size == 0 || length_size > 4 || pos + length_size > sample.len() {
            return None;
        }
        let len = sample[pos..pos + length_size].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
        pos += length_size;
        if len == 0 || pos + len > sample.len() {
            return None;
        }
        let h = (sample[pos], if len > 1 { sample[pos + 1] } else { 0 });
        pos += len;
        Some(h)
    })
}

/// H.264 (7.4.1): every coded slice (NAL types 1-5) of the access unit has nal_ref_idc 0.
pub fn h264_disposable(sample: &[u8], length_size: usize) -> bool {
    let mut slices = 0;
    for (h, _) in nal_headers(sample, length_size) {
        if (1..=5).contains(&(h & 0x1f)) {
            if h & 0x60 != 0 {
                return false;
            }
            slices += 1;
        }
    }
    slices > 0
}

/// [`h264_disposable`] for an Annex B (start-code) sample.
pub fn h264_disposable_annexb(sample: &[u8]) -> bool {
    let mut slices = 0;
    for n in filmcraft_bitstream::annexb_nals(sample) {
        let Some(&h) = n.first() else { continue };
        if (1..=5).contains(&(h & 0x1f)) {
            if h & 0x60 != 0 {
                return false;
            }
            slices += 1;
        }
    }
    slices > 0
}

/// HEVC (7.4.2.2): every VCL NAL unit is a sub-layer non-reference picture (TRAIL_N, TSA_N,
/// STSA_N, RADL_N, RASL_N, RSV_VCL_N10/12/14) of the highest temporal sub-layer, so no picture
/// references it. `highest_tid` = numTemporalLayers - 1 from the hvcC (None: unknown).
pub fn hevc_disposable(sample: &[u8], length_size: usize, highest_tid: Option<u8>) -> bool {
    let Some(top) = highest_tid else { return false };
    let mut slices = 0;
    for (h0, h1) in nal_headers(sample, length_size) {
        let t = (h0 >> 1) & 0x3f;
        if t < 32 {
            let tid = (h1 & 7).saturating_sub(1);
            if t > 14 || t % 2 == 1 || tid != top {
                return false;
            }
            slices += 1;
        }
    }
    slices > 0
}

/// A plane as a tight `w`×`h` buffer. Decoders hand over owned planes that usually are tight
/// already: those are moved, not copied (a 2160p 4:2:0 picture is 12 MB per copy).
pub(crate) fn tight_plane<T: Copy>(src: Vec<T>, stride: usize, w: usize, h: usize) -> Vec<T> {
    if stride == w && src.len() >= w * h {
        let mut v = src;
        v.truncate(w * h);
        return v;
    }
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        out.extend_from_slice(&src[y * stride..y * stride + w]);
    }
    out
}

/// Colour of an H.264 / HEVC picture from its VUI code points (ITU-T H.273), as the decoders
/// report it: BT.709 by default with the matrix guessed from the size, the signalled primaries,
/// matrix and transfer when known, and full range when flagged. Shared by the software and
/// hardware decoders so the two are interchangeable.
pub fn vui_color(width: u32, height: u32, primaries: u8, matrix: u8, transfer: u8, full_range: bool) -> filmcraft_color::ColorInfo {
    let mut color = filmcraft_color::ColorInfo { matrix: filmcraft_frame::default_matrix(width, height), ..filmcraft_color::ColorInfo::REC709 };
    if let Some(p) = primaries_from_code(primaries) {
        color.primaries = p;
    }
    if let Some(m) = filmcraft_color::Matrix::from_code(matrix) {
        color.matrix = m;
    }
    if let Some(t) = filmcraft_color::Transfer::from_code(transfer) {
        color.transfer = t;
    }
    if full_range {
        color.range = filmcraft_color::Range::Full;
    }
    color
}

/// Pixel aspect ratio from a VUI sample aspect ratio ((0, 0) = unspecified = square).
pub fn sar_par(sar: (u16, u16)) -> (u32, u32) {
    if sar.0 > 0 && sar.1 > 0 { (sar.0 as u32, sar.1 as u32) } else { (1, 1) }
}

/// NAL length-prefix size of an `avcC` record (byte 4: lengthSizeMinusOne).
pub fn avcc_length_size(avcc: &[u8]) -> usize {
    avcc.get(4).map_or(4, |b| (b & 3) as usize + 1)
}

/// NAL length-prefix size and highest TemporalId of an `hvcC` record.
pub fn hvcc_length_size_and_tid(hvcc: &[u8]) -> (usize, Option<u8>) {
    // hvcC byte 21: constantFrameRate(2) numTemporalLayers(3) temporalIdNested(1) lengthSizeMinusOne(2)
    let length_size = hvcc.get(21).map_or(4, |b| (b & 3) as usize + 1);
    let highest_tid = hvcc.get(21).map(|b| (b >> 3) & 7).filter(|&n| n > 0).map(|n| n - 1);
    (length_size, highest_tid)
}

/// A factory returns `None` when it does not handle the entry.
pub type VideoDecoderFactory = fn(&SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>>;

/// The typical Huffman tables of ITU-T T.81 Annex K.3 as one DHT segment (luminance and
/// chrominance, DC and AC): what a Motion JPEG frame without its own tables is coded with (AVI's
/// "MJPG", the AVI1 convention of capture cards and cameras).
const DEFAULT_DHT: &[u8] = &[
    0xFF, 0xC4, 0x01, 0xA2, //
    0x00, 0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, //
    0x01, 0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, //
    0x10, 0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7D, //
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, //
    0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, //
    0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, //
    0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, //
    0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, //
    0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2, //
    0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, //
    0x11, 0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77, //
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, //
    0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0, 0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26, //
    0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, //
    0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, //
    0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, //
    0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, //
    0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
];

/// A JPEG with the [`DEFAULT_DHT`] inserted before its first scan when it defines no Huffman
/// table of its own (else unchanged, borrowed).
pub fn with_default_huffman(jpeg: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    use std::borrow::Cow;
    if jpeg.get(..2) != Some(&[0xFF, 0xD8]) {
        return Cow::Borrowed(jpeg);
    }
    // walk the marker segments up to the start of scan
    let mut at = 2usize;
    while let (Some(&0xFF), Some(&m)) = (jpeg.get(at), jpeg.get(at + 1)) {
        match m {
            0xFF => at += 1, // fill byte
            0xC4 => return Cow::Borrowed(jpeg),
            0xDA => {
                let mut out = Vec::with_capacity(jpeg.len() + DEFAULT_DHT.len());
                out.extend_from_slice(jpeg.get(..at).unwrap_or_default());
                out.extend_from_slice(DEFAULT_DHT);
                out.extend_from_slice(jpeg.get(at..).unwrap_or_default());
                return Cow::Owned(out);
            }
            0xD0..=0xD9 | 0x01 => at += 2,
            _ => {
                let Some(len) = jpeg.get(at + 2..at + 4).map(|b| usize::from(u16::from_be_bytes([b[0], b[1]]))) else { break };
                at += 2 + len;
            }
        }
    }
    Cow::Borrowed(jpeg)
}

/// Motion-JPEG / Photo-JPEG (each sample is a complete JPEG).
pub struct MjpegDecoder;

impl VideoDecoder for MjpegDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let sample = with_default_huffman(sample);
        // mjpa samples may contain two fields; decode the first image (field-merging lands with interlace support).
        let img = image::load_from_memory_with_format(&sample, image::ImageFormat::Jpeg).map_err(|e| CodecError::Decode(e.to_string()))?;
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        Ok(vec![DecodedFrame { pts, frame: VideoFrame::rgba8(w, h, rgba.into_raw()), draft: false }])
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        Vec::new()
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        "Motion JPEG"
    }
    fn intra_only(&self) -> bool {
        true
    }
}

pub fn mjpeg_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    matches!(e.codec, CodecConfig::Jpeg { .. }).then(|| Ok(Box::new(MjpegDecoder) as Box<dyn VideoDecoder>))
}

/// Our pure-Rust H.264 decoder (Baseline to High, High 10, High 4:2:2 and their Intra
/// profiles; frame-threaded).
pub struct H264Decoder {
    avcc: Vec<u8>,
    dec: filmcraft_h264::Decoder,
    length_size: usize,
    draft: bool,
    /// Worker threads (a background decoder gets fewer).
    threads: usize,
    /// Picture-size limit ([`crate::limits`]), kept across resets.
    limits: crate::DecoderLimits,
}

impl H264Decoder {
    /// The worker threads for a decoder made now.
    fn threads_now() -> usize {
        if filmcraft_media::cancel::background() { BACKGROUND_H264_THREADS.min(h264_threads()) } else { h264_threads() }
    }

    fn make_inner(avcc: &[u8], threads: usize, limits: &crate::DecoderLimits) -> Result<filmcraft_h264::Decoder> {
        let mut dec = filmcraft_h264::Decoder::with_threads(threads);
        limits.apply_h264(&mut dec);
        if !avcc.is_empty() {
            dec.configure_avcc(avcc).map_err(h264_error)?;
        }
        Ok(dec)
    }

    /// A decoder for `avcC`-configured samples with the process-wide [`crate::decoder_limits`].
    pub fn new(avcc: Vec<u8>) -> Result<Self> {
        Self::with_limits(avcc, crate::decoder_limits())
    }
    /// [`H264Decoder::new`] with explicit limits.
    pub fn with_limits(avcc: Vec<u8>, limits: crate::DecoderLimits) -> Result<Self> {
        recycle_h264_planes();
        let threads = Self::threads_now();
        let dec = Self::make_inner(&avcc, threads, &limits)?;
        let length_size = avcc_length_size(&avcc);
        Ok(Self { avcc, dec, length_size, draft: false, threads, limits })
    }
    /// A decoder for Annex B byte-stream samples (start codes, in-band parameter sets: MXF, TS).
    pub fn annexb() -> Self {
        Self::annexb_with_limits(crate::decoder_limits())
    }
    /// [`H264Decoder::annexb`] with explicit limits.
    pub fn annexb_with_limits(limits: crate::DecoderLimits) -> Self {
        recycle_h264_planes();
        let threads = Self::threads_now();
        let mut dec = filmcraft_h264::Decoder::with_threads(threads);
        limits.apply_h264(&mut dec);
        Self { avcc: Vec::new(), dec, length_size: 0, draft: false, threads, limits }
    }
    fn convert(p: filmcraft_h264::Picture) -> DecodedFrame {
        let draft = p.draft;
        let (w, h) = (p.width as usize, p.height as usize);
        let (cw, ch) = (p.chroma_width as usize, p.chroma_height as usize);
        let (ys, uvs) = (p.y_stride, p.uv_stride);
        let data = h264_pixel_data([p.y, p.u, p.v], (p.bit_depth, p.bit_depth_chroma), p.chroma, [w, h, cw, ch, ys, uvs]);
        let color = vui_color(p.width, p.height, p.color.primaries, p.color.matrix, p.color.transfer, p.color.full_range);
        let par = sar_par(p.sar);
        let frame = VideoFrame { width: p.width, height: p.height, data, color, par, pts: filmcraft_time::Tick::ZERO };
        DecodedFrame { pts: p.pts, frame, draft }
    }
}

/// The planes of a decoded H.264 picture as frame pixels, as [`hevc_pixel_data`] does for HEVC:
/// 8-bit 4:2:0 / 4:2:2 frames for 8-bit pictures, 16-bit frames at the deeper of the two depths
/// for High 10 / High 4:2:2 (10-bit) ones, labelled with their chroma sampling. Before, every
/// H.264 frame was 8-bit 4:2:0.
pub(crate) fn h264_pixel_data(
    planes: [filmcraft_h264::Plane; 3],
    depths: (u32, u32),
    sampling: filmcraft_h264::ChromaFormat,
    size: [usize; 6],
) -> filmcraft_frame::PixelData {
    let sampling = match sampling {
        filmcraft_h264::ChromaFormat::C420 => filmcraft_frame::Chroma::C420,
        filmcraft_h264::ChromaFormat::C422 => filmcraft_frame::Chroma::C422,
    };
    let planes = planes.map(|p| match p {
        filmcraft_h264::Plane::U8(v) => Samples::U8(v),
        filmcraft_h264::Plane::U16(v) => Samples::U16(v),
    });
    yuv_pixel_data(planes, depths, sampling, size)
}

/// Samples of one decoded plane, whichever decoder made it.
pub(crate) enum Samples {
    U8(Vec<u8>),
    U16(Vec<u16>),
}

/// Planes `[y, u, v]` with their luma / chroma bit depths, chroma sampling and `[width, height,
/// chroma width, chroma height, luma stride, chroma stride]` as frame pixels: 8-bit when all
/// three planes are, else 16-bit at one depth for the frame (the shallower planes scaled up to
/// the deeper one).
fn yuv_pixel_data(planes: [Samples; 3], (luma, chroma): (u32, u32), sampling: filmcraft_frame::Chroma, size: [usize; 6]) -> filmcraft_frame::PixelData {
    use std::sync::Arc;
    let [w, h, cw, ch, ys, uvs] = size;
    let bits = luma.max(chroma).clamp(1, 16);
    let wide = |pl: Samples, depth: u32| -> Vec<u16> {
        let shift = bits.saturating_sub(depth.clamp(1, 16));
        match pl {
            Samples::U16(v) if shift == 0 => v,
            Samples::U16(v) => v.into_iter().map(|s| s << shift).collect(),
            Samples::U8(v) => v.into_iter().map(|s| u16::from(s) << shift).collect(),
        }
    };
    match planes {
        [Samples::U8(y), Samples::U8(u), Samples::U8(v)] => filmcraft_frame::PixelData::Yuv8 {
            planes: [Arc::new(tight_plane(y, ys, w, h)), Arc::new(tight_plane(u, uvs, cw, ch)), Arc::new(tight_plane(v, uvs, cw, ch))],
            chroma: sampling,
            alpha: None,
        },
        [y, u, v] => filmcraft_frame::PixelData::Yuv16 {
            planes: [
                Arc::new(tight_plane(wide(y, luma), ys, w, h)),
                Arc::new(tight_plane(wide(u, chroma), uvs, cw, ch)),
                Arc::new(tight_plane(wide(v, chroma), uvs, cw, ch)),
            ],
            chroma: sampling,
            bits,
            alpha: None,
        },
    }
}

/// An H.264 decoder error as a [`CodecError`]: a feature the decoder does not implement (High
/// 4:4:4, field pictures...) is [`CodecError::Unsupported`], so the media pool shows the
/// unreadable slate instead of a black picture (#626); anything else is a decode error.
fn h264_error(e: filmcraft_h264::Error) -> CodecError {
    match e {
        filmcraft_h264::Error::Unsupported(what) => CodecError::Unsupported(format!("H.264: {what}")),
        e => CodecError::Decode(e.to_string()),
    }
}

impl VideoDecoder for H264Decoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let pics = self.dec.decode(sample, pts).map_err(h264_error)?;
        Ok(pics.into_iter().map(Self::convert).collect())
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.dec.flush().into_iter().map(Self::convert).collect()
    }
    fn reset(&mut self) {
        if let Ok(d) = Self::make_inner(&self.avcc, self.threads, &self.limits) {
            self.dec = d;
        }
        self.dec.set_draft(self.draft);
    }
    fn name(&self) -> &str {
        "FilmCraft H.264"
    }
    fn thread_limited(&self) -> bool {
        self.threads < h264_threads()
    }
    fn set_draft(&mut self, on: bool) {
        self.draft = on;
        self.dec.set_draft(on);
    }
    fn is_disposable(&self, sample: &[u8]) -> bool {
        if self.length_size == 0 {
            return h264_disposable_annexb(sample);
        }
        h264_disposable(sample, self.length_size)
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        // Annex B samples carry their parameter sets: an IDR access unit is a starting point, and
        // so is a non-IDR one with a recovery point SEI of recovery_frame_cnt 0 (open GOP), the
        // same rule as the transport stream splitter's `key`.
        (self.length_size == 0).then(|| {
            filmcraft_bitstream::annexb_nals(sample).iter().any(|n| match n.first().map(|h| h & 0x1f) {
                Some(5) => true,
                Some(6) => filmcraft_mpegts::sei_has_recovery_point(n),
                _ => false,
            })
        })
    }
}

/// The H.264 decoder's output planes come from the frames the caches evicted
/// (`filmcraft_frame::pool`) instead of the allocator.
fn recycle_h264_planes() {
    filmcraft_h264::set_plane_allocator(filmcraft_frame::pool::take_u8);
}

/// Worker threads each H.264 decoder uses (frame threading; 1 on wasm).
pub fn h264_threads() -> usize {
    filmcraft_h264::default_threads()
}

pub fn h264_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    match &e.codec {
        CodecConfig::Avc(a) => Some(H264Decoder::new(a.to_bytes()).map(|d| Box::new(d) as Box<dyn VideoDecoder>)),
        _ => None,
    }
}

/// Our pure-Rust HEVC decoder (Main / Main 10 / Main 4:2:2 10, frame-threaded).
pub struct HevcDecoder {
    hvcc: Vec<u8>,
    dec: filmcraft_hevc::Decoder,
    length_size: usize,
    highest_tid: Option<u8>,
}

impl HevcDecoder {
    pub fn new(hvcc: Vec<u8>) -> Result<Self> {
        let dec = filmcraft_hevc::Decoder::from_hvcc(&hvcc).map_err(hevc_error)?;
        let (length_size, highest_tid) = hvcc_length_size_and_tid(&hvcc);
        Ok(Self { hvcc, dec, length_size, highest_tid })
    }
    /// A decoder for Annex B byte-stream samples (start codes, in-band parameter sets: TS).
    pub fn annexb() -> Self {
        Self { hvcc: Vec::new(), dec: filmcraft_hevc::Decoder::new(), length_size: 0, highest_tid: None }
    }
    fn convert(p: filmcraft_hevc::Picture) -> DecodedFrame {
        let (w, h) = (p.width as usize, p.height as usize);
        let (cw, ch) = (p.chroma_width as usize, p.chroma_height as usize);
        let (ys, uvs) = (p.y_stride, p.uv_stride);
        let data = hevc_pixel_data([p.y, p.u, p.v], (p.bit_depth, p.bit_depth_chroma), p.chroma, [w, h, cw, ch, ys, uvs]);
        let color = vui_color(p.width, p.height, p.color.primaries, p.color.matrix, p.color.transfer, p.color.full_range);
        let par = sar_par(p.sar);
        let frame = VideoFrame { width: p.width, height: p.height, data, color, par, pts: filmcraft_time::Tick::ZERO };
        DecodedFrame { pts: p.pts, frame, draft: p.draft }
    }
}

/// The planes of a decoded HEVC picture (`[y, u, v]`, luma and chroma bit depths, its chroma
/// sampling, and `[width, height, chroma width, chroma height, luma stride, chroma stride]`) as
/// frame pixels: 8-bit when all three planes are, else 16-bit at one depth for the frame. A stream
/// may code luma and chroma at different depths (8-bit luma with 10-bit chroma is a legal Main 10
/// stream), so the shallower planes are scaled up to the deeper one; before, the chroma was read
/// at the luma's depth. 4:2:2 pictures (half-width, full-height chroma) become 4:2:2 frames and
/// 4:4:4 pictures 4:4:4 frames. Monochrome pictures (no chroma planes) become grey 4:2:0 frames:
/// neutral chroma (half the code range) at the luma depth.
pub(crate) fn hevc_pixel_data(
    planes: [filmcraft_hevc::Plane; 3],
    depths: (u32, u32),
    sampling: filmcraft_hevc::ChromaFormat,
    size: [usize; 6],
) -> filmcraft_frame::PixelData {
    let [y, u, v] = planes.map(|p| match p {
        filmcraft_hevc::Plane::U8(v) => Samples::U8(v),
        filmcraft_hevc::Plane::U16(v) => Samples::U16(v),
    });
    let sampling = match sampling {
        filmcraft_hevc::ChromaFormat::C420 => filmcraft_frame::Chroma::C420,
        filmcraft_hevc::ChromaFormat::C422 => filmcraft_frame::Chroma::C422,
        filmcraft_hevc::ChromaFormat::C444 => filmcraft_frame::Chroma::C444,
        filmcraft_hevc::ChromaFormat::C400 => {
            let [w, h, _, _, ys, _] = size;
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            let depth = depths.0.clamp(1, 16);
            let n = cw.saturating_mul(ch);
            let neutral = || match &y {
                Samples::U8(_) => Samples::U8(vec![1u8 << (depth.min(8) - 1); n]),
                Samples::U16(_) => Samples::U16(vec![1u16 << (depth - 1); n]),
            };
            let (u, v) = (neutral(), neutral());
            return yuv_pixel_data([y, u, v], (depths.0, depths.0), filmcraft_frame::Chroma::C420, [w, h, cw, ch, ys, cw]);
        }
    };
    yuv_pixel_data([y, u, v], depths, sampling, size)
}

/// An HEVC decoder error as a [`CodecError`] (see [`h264_error`]).
fn hevc_error(e: filmcraft_hevc::Error) -> CodecError {
    match e {
        filmcraft_hevc::Error::Unsupported(what) => CodecError::Unsupported(format!("HEVC: {what}")),
        e => CodecError::Decode(e.to_string()),
    }
}

impl VideoDecoder for HevcDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let pics = self.dec.decode(sample, pts).map_err(hevc_error)?;
        Ok(pics.into_iter().map(Self::convert).collect())
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.dec.flush().into_iter().map(Self::convert).collect()
    }
    fn reset(&mut self) {
        if self.hvcc.is_empty() {
            self.dec = filmcraft_hevc::Decoder::new();
        } else if let Ok(d) = filmcraft_hevc::Decoder::from_hvcc(&self.hvcc) {
            self.dec = d;
        }
    }
    fn name(&self) -> &str {
        "FilmCraft HEVC"
    }
    fn is_disposable(&self, sample: &[u8]) -> bool {
        hevc_disposable(sample, self.length_size, self.highest_tid)
    }
    fn set_draft(&mut self, on: bool) {
        self.dec.set_draft(on);
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        // Annex B samples carry their parameter sets: an IDR / CRA / BLA access unit is a
        // starting point.
        (self.length_size == 0)
            .then(|| filmcraft_bitstream::annexb_nals(sample).iter().any(|n| n.first().is_some_and(|h| (16..=21).contains(&((h >> 1) & 0x3F)))))
    }
}

pub fn hevc_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    match &e.codec {
        CodecConfig::Hevc(c) => Some(HevcDecoder::new(c.to_bytes()).map(|d| Box::new(d) as Box<dyn VideoDecoder>)),
        _ => None,
    }
}

/// Our pure-Rust VP9 decoder (profiles 0-3, 8/10/12-bit; tile columns and loop filter decode in
/// parallel).
pub struct Vp9Decoder {
    dec: filmcraft_vp9::Decoder,
    /// Container colour (vpcC / Matroska `Colour`): transfer and primaries are not in the VP9
    /// bitstream.
    transfer: Option<filmcraft_color::Transfer>,
    primaries: Option<filmcraft_color::Primaries>,
}

/// Colour primaries from an ISO/IEC 23091-2 code, as [`filmcraft_color::Primaries::nearest_from_code`]
/// reads it: SMPTE 240M (7) is the 525-line primaries of SMPTE 170M, and DCI-P3 (11) is P3 D65
/// (the same red, green and blue). Every reader of a stream's or a picture's code goes through it.
pub(crate) fn primaries_from_code(c: u8) -> Option<filmcraft_color::Primaries> {
    filmcraft_color::Primaries::nearest_from_code(c).map(|(p, _)| p)
}

impl Vp9Decoder {
    /// A decoder with the process-wide [`crate::decoder_limits`].
    pub fn new(cfg: Option<&filmcraft_isobmff::VpcConfig>) -> Self {
        Self::with_limits(cfg, crate::decoder_limits())
    }

    /// [`Vp9Decoder::new`] with explicit limits (kept across resets).
    pub fn with_limits(cfg: Option<&filmcraft_isobmff::VpcConfig>, limits: crate::DecoderLimits) -> Self {
        let mut dec = filmcraft_vp9::Decoder::new();
        limits.apply_vp9(&mut dec);
        Self {
            dec,
            transfer: cfg.and_then(|c| filmcraft_color::Transfer::from_code(c.transfer_characteristics)),
            primaries: cfg.and_then(|c| primaries_from_code(c.colour_primaries)),
        }
    }

    /// `None` for a picture whose planes mix sample types (never produced by the decoder).
    fn convert(&self, p: filmcraft_vp9::Picture) -> Option<DecodedFrame> {
        use filmcraft_color::Range;
        use filmcraft_frame::{Chroma, PixelData};
        use filmcraft_vp9::Plane;
        use std::sync::Arc;
        let (w, h) = (p.width as usize, p.height as usize);
        let (cw, ch) = (p.chroma_width as usize, p.chroma_height as usize);
        // (shared with the hardware decoders: `hw_frame::vp9_color`)
        let color = crate::hw_frame::vp9_color(p.width, p.height, p.color.color_space, p.color.full_range, self.transfer, self.primaries);
        let (pts, draft) = (p.pts, p.draft);
        if p.color.color_space == 7 {
            // RGB (profiles 1 / 3, 4:4:4): the planes carry G, B, R.
            let shift = p.bit_depth - 8;
            let mut rgba = Vec::with_capacity(w * h * 4);
            for i in 0..w * h {
                rgba.extend_from_slice(&[(p.v.get(i) >> shift) as u8, (p.y.get(i) >> shift) as u8, (p.u.get(i) >> shift) as u8, 255]);
            }
            let mut frame = VideoFrame::rgba8(p.width, p.height, rgba);
            frame.color = filmcraft_color::ColorInfo { range: Range::Full, transfer: filmcraft_color::Transfer::Srgb, ..color };
            return Some(DecodedFrame { pts, frame, draft });
        }
        // 4:4:0 has no frame format of its own: chroma rows are repeated to 4:4:4.
        let (chroma, rows_440) = match (p.subsampling_x, p.subsampling_y) {
            (true, true) => (Chroma::C420, false),
            (true, false) => (Chroma::C422, false),
            (false, false) => (Chroma::C444, false),
            (false, true) => (Chroma::C444, true),
        };
        // planes are moved (tight already), not copied
        fn expand<T: Copy>(v: Vec<T>, cw: usize, ch: usize, h: usize, rows_440: bool) -> Vec<T> {
            if !rows_440 {
                return tight_plane(v, cw, cw, ch);
            }
            let mut out = Vec::with_capacity(cw * h);
            for y in 0..h {
                out.extend_from_slice(&v[(y >> 1) * cw..(y >> 1) * cw + cw]);
            }
            out
        }
        let data = match (p.y, p.u, p.v) {
            (Plane::U8(y), Plane::U8(u), Plane::U8(v)) => PixelData::Yuv8 {
                planes: [Arc::new(tight_plane(y, w, w, h)), Arc::new(expand(u, cw, ch, h, rows_440)), Arc::new(expand(v, cw, ch, h, rows_440))],
                chroma,
                alpha: None,
            },
            (Plane::U16(y), Plane::U16(u), Plane::U16(v)) => PixelData::Yuv16 {
                planes: [Arc::new(tight_plane(y, w, w, h)), Arc::new(expand(u, cw, ch, h, rows_440)), Arc::new(expand(v, cw, ch, h, rows_440))],
                chroma,
                bits: p.bit_depth,
                alpha: None,
            },
            _ => return None,
        };
        // render_size (the intended display size) is not applied: the container's display
        // dimensions / pixel aspect describe the presentation.
        let par = (1, 1);
        Some(DecodedFrame { pts, frame: VideoFrame { width: p.width, height: p.height, data, color, par, pts: filmcraft_time::Tick::ZERO }, draft })
    }
}

impl VideoDecoder for Vp9Decoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let pics = self.dec.decode(sample, pts).map_err(|e| CodecError::Decode(e.to_string()))?;
        Ok(pics.into_iter().filter_map(|p| self.convert(p)).collect())
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.dec.flush().into_iter().filter_map(|p| self.convert(p)).collect()
    }
    fn reset(&mut self) {
        self.dec.reset();
    }
    fn name(&self) -> &str {
        "FilmCraft VP9"
    }
    fn set_draft(&mut self, on: bool) {
        self.dec.set_draft(on);
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        Some(filmcraft_vp9::is_keyframe(sample))
    }
}

pub fn vp9_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    match &e.codec {
        CodecConfig::Vp9(c) => Some(Ok(Box::new(Vp9Decoder::new(Some(c))) as Box<dyn VideoDecoder>)),
        _ => None,
    }
}

/// Our pure-Rust VP8 decoder (RFC 6386; #432): WebM / Matroska `V_VP8` and MP4 `vp08`.
pub struct Vp8Decoder {
    dec: filmcraft_vp8::Decoder,
}

impl Default for Vp8Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Vp8Decoder {
    /// A decoder with the process-wide [`crate::decoder_limits`].
    pub fn new() -> Self {
        Self::with_limits(crate::decoder_limits())
    }

    /// [`Vp8Decoder::new`] with explicit limits (kept across resets).
    pub fn with_limits(limits: crate::DecoderLimits) -> Self {
        Self { dec: limits.vp8_decoder() }
    }

    fn convert(p: filmcraft_vp8::Picture) -> DecodedFrame {
        use filmcraft_frame::{Chroma, PixelData};
        use std::sync::Arc;
        // color_space 0 is BT.601 YUV (RFC 6386 9.2), studio swing; a container's Colour wins
        let color = filmcraft_color::ColorInfo { matrix: filmcraft_color::Matrix::Bt601, ..filmcraft_color::ColorInfo::REC709 };
        let data = PixelData::Yuv8 { planes: [Arc::new(p.y), Arc::new(p.u), Arc::new(p.v)], chroma: Chroma::C420, alpha: None };
        let frame = VideoFrame { width: p.width, height: p.height, data, color, par: (1, 1), pts: filmcraft_time::Tick::ZERO };
        DecodedFrame { pts: p.pts, frame, draft: false }
    }
}

impl VideoDecoder for Vp8Decoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let pic = self.dec.decode(sample, pts).map_err(|e| CodecError::Decode(e.to_string()))?;
        Ok(pic.into_iter().map(Self::convert).collect())
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        // no reordering: every picture comes out with its frame
        Vec::new()
    }
    fn reset(&mut self) {
        self.dec.reset();
    }
    fn name(&self) -> &str {
        "FilmCraft VP8"
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        Some(filmcraft_vp8::is_keyframe(sample))
    }
    fn is_disposable(&self, sample: &[u8]) -> bool {
        self.dec.is_disposable(sample)
    }
}

pub fn vp8_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    (e.format.0 == *b"vp08").then(|| Ok(Box::new(Vp8Decoder::new()) as Box<dyn VideoDecoder>))
}

/// Our AV1 decoder. The `av1C` configuration OBUs (sequence header) are fed before the first
/// sample and again after every reset.
pub struct Av1Decoder {
    dec: filmcraft_av1::Decoder,
    config_obus: Vec<u8>,
    primed: bool,
}

impl Av1Decoder {
    pub fn new(config_obus: Vec<u8>) -> Av1Decoder {
        Av1Decoder { dec: filmcraft_av1::Decoder::new(), config_obus, primed: false }
    }

    fn convert(p: filmcraft_av1::Picture, pts: i64) -> DecodedFrame {
        let draft = p.draft;
        DecodedFrame { pts, frame: av1_frame(p, None), draft }
    }
}

/// An AV1 picture as a frame, its colour from `colour` (primaries, transfer, matrix, full range:
/// a container's) or else the sequence header's. A 4:4:4 picture with the identity matrix
/// (`matrix_coefficients` 0) carries G, B and R planes: it becomes an RGBA frame, as the AVIF
/// reader and VP9's RGB profiles do, not planes read as Y'CbCr.
pub(crate) fn av1_frame(p: filmcraft_av1::Picture, colour: Option<(u8, u8, u8, bool)>) -> VideoFrame {
    use std::sync::Arc;
    let w = p.width as usize;
    let h = p.height as usize;
    let (primaries, transfer, matrix, full) = colour.unwrap_or((p.color_primaries, p.transfer_characteristics, p.matrix_coefficients, p.full_range));
    // (shared with the hardware decoders: `hw_frame::av1_color`)
    let color = crate::hw_frame::av1_color(p.width, p.height, matrix, transfer, primaries, full);
    if matrix == 0
        && !p.mono_chrome
        && (p.subsampling_x, p.subsampling_y) == (0, 0)
        && let Some(rgba) = av1_gbr_rgba(&p, full)
    {
        // RGB code values, full range; a transfer the stream leaves unspecified is sRGB's
        let transfer = filmcraft_color::Transfer::from_code(transfer).unwrap_or(filmcraft_color::Transfer::Srgb);
        let mut frame = VideoFrame::rgba8(p.width, p.height, rgba);
        frame.color = filmcraft_color::ColorInfo { range: filmcraft_color::Range::Full, transfer, ..color };
        return frame;
    }
    let chroma = match (p.subsampling_x, p.subsampling_y) {
        (1, 1) => filmcraft_frame::Chroma::C420,
        (1, 0) => filmcraft_frame::Chroma::C422,
        _ => filmcraft_frame::Chroma::C444,
    };
    let cw = (w + p.subsampling_x as usize) >> p.subsampling_x;
    let ch = (h + p.subsampling_y as usize) >> p.subsampling_y;
    let [y, mut u, mut v] = p.planes;
    if p.mono_chrome {
        u = vec![1u16 << (p.bit_depth - 1); cw * ch];
        v = u.clone();
    }
    let data = if p.bit_depth == 8 {
        let to8 = |p: Vec<u16>| Arc::new(p.into_iter().map(|v| v as u8).collect::<Vec<u8>>());
        filmcraft_frame::PixelData::Yuv8 { planes: [to8(y), to8(u), to8(v)], chroma, alpha: None }
    } else {
        filmcraft_frame::PixelData::Yuv16 { planes: [Arc::new(y), Arc::new(u), Arc::new(v)], chroma, bits: p.bit_depth as u32, alpha: None }
    };
    VideoFrame { width: p.width, height: p.height, data, color, par: (1, 1), pts: filmcraft_time::Tick::ZERO }
}

/// The RGBA of a 4:4:4 AV1 picture coded with the identity matrix: its planes are G, B and R.
/// Limited-range codes are stretched to full range; deeper samples are rounded to 8 bits. `None`
/// when a plane is smaller than the picture.
pub(crate) fn av1_gbr_rgba(p: &filmcraft_av1::Picture, full: bool) -> Option<Vec<u8>> {
    let n = (p.width as usize).saturating_mul(p.height as usize);
    let [g, b, r] = &p.planes;
    if g.len() < n || b.len() < n || r.len() < n {
        return None;
    }
    let depth = u32::from(p.bit_depth.clamp(8, 16));
    let max = (1u32 << depth) - 1;
    // limited range: 16-235 at 8 bits, scaled to the depth
    let (lo, hi) = if full { (0, max) } else { (16 << (depth - 8), 235 << (depth - 8)) };
    let to8 = |v: u16| ((u32::from(v).clamp(lo, hi) - lo) * 255 + (hi - lo) / 2).checked_div(hi - lo).unwrap_or(0).min(255) as u8;
    Some(g.iter().zip(b).zip(r).take(n).flat_map(|((&g, &b), &r)| [to8(r), to8(g), to8(b), 255]).collect())
}

impl VideoDecoder for Av1Decoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        if !self.primed {
            self.primed = true;
            if !self.config_obus.is_empty() {
                self.dec.decode(&self.config_obus).map_err(|e| CodecError::Decode(e.to_string()))?;
            }
        }
        // With frame threads pictures can come out of a later call; each carries its own pts.
        let pics = self.dec.decode_pts(sample, pts).map_err(|e| CodecError::Decode(e.to_string()))?;
        Ok(pics
            .into_iter()
            .map(|p| {
                let pts = p.pts;
                Self::convert(p, pts)
            })
            .collect())
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.dec
            .flush()
            .into_iter()
            .map(|p| {
                let pts = p.pts;
                Self::convert(p, pts)
            })
            .collect()
    }
    fn reset(&mut self) {
        self.dec = filmcraft_av1::Decoder::new();
        self.primed = false;
    }
    fn name(&self) -> &str {
        "FilmCraft AV1"
    }
    fn set_draft(&mut self, on: bool) {
        self.dec.set_draft(on);
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        Some(filmcraft_av1::is_key_frame_unit(sample))
    }
}

pub fn av1_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    match &e.codec {
        CodecConfig::Av1(c) => Some(Ok(Box::new(Av1Decoder::new(c.config_obus.clone())) as Box<dyn VideoDecoder>)),
        _ => None,
    }
}

/// Our ProRes decoder (every frame is intra; slices decode in parallel).
pub struct ProResDecoder {
    limits: filmcraft_prores::DecodeLimits,
}

impl Default for ProResDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl ProResDecoder {
    /// A decoder with the process-wide [`crate::decoder_limits`].
    pub fn new() -> Self {
        Self::with_limits(crate::decoder_limits())
    }

    /// [`ProResDecoder::new`] with explicit limits.
    pub fn with_limits(limits: crate::DecoderLimits) -> Self {
        Self { limits: limits.prores() }
    }
}

impl VideoDecoder for ProResDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        use std::sync::Arc;
        let opts = filmcraft_prores::DecodeOptions::default();
        let f = filmcraft_prores::decode_frame_with_limits(sample, &opts, &self.limits).map_err(prores_error)?;
        let chroma = match f.chroma {
            filmcraft_prores::ChromaFormat::Yuv422 => filmcraft_frame::Chroma::C422,
            filmcraft_prores::ChromaFormat::Yuv444 => filmcraft_frame::Chroma::C444,
        };
        // A header that leaves the matrix unspecified gets the one the stream info assumes for the
        // frame's size (BT.601 for SD), as H.264, HEVC, MPEG-2 and APV frames do.
        let mut color = filmcraft_color::ColorInfo { matrix: filmcraft_frame::default_matrix(f.width, f.height), ..filmcraft_color::ColorInfo::REC709 };
        if let Some(m) = filmcraft_color::Matrix::from_code(f.color.matrix) {
            color.matrix = m;
        }
        if let Some(t) = filmcraft_color::Transfer::from_code(f.color.transfer) {
            color.transfer = t;
        }
        // Without a container colour tag the renderer reads the frame's colour: BT.2020 and P3 D65
        // SDR need their primaries to get a gamut conversion.
        if let Some(p) = primaries_from_code(f.color.primaries) {
            color.primaries = p;
        }
        let frame = VideoFrame {
            width: f.width,
            height: f.height,
            data: filmcraft_frame::PixelData::Yuv16 {
                planes: [Arc::new(f.y), Arc::new(f.cb), Arc::new(f.cr)],
                chroma,
                bits: f.bit_depth as u32,
                alpha: f.alpha.map(Arc::new),
            },
            color,
            par: (1, 1),
            pts: filmcraft_time::Tick::ZERO,
        };
        Ok(vec![DecodedFrame { pts, frame, draft: false }])
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        Vec::new()
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        "FilmCraft ProRes"
    }
    fn intra_only(&self) -> bool {
        true
    }
}

/// A ProRes decoder error as a [`CodecError`]: a frame over the decoder's size limit or a feature
/// it does not implement is [`CodecError::Unsupported`], so the media pool shows the unreadable
/// slate as it does for H.264 (see [`h264_error`]); anything else is a decode error.
fn prores_error(e: filmcraft_prores::Error) -> CodecError {
    match e {
        filmcraft_prores::Error::Unsupported(what) => CodecError::Unsupported(format!("ProRes: {what}")),
        e => CodecError::Decode(e.to_string()),
    }
}

pub fn prores_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    matches!(e.codec, CodecConfig::ProRes { .. }).then(|| Ok(Box::new(ProResDecoder::new()) as Box<dyn VideoDecoder>))
}

/// Our APV (Advanced Professional Video, RFC 9924) decoder (every frame is intra; tiles decode in
/// parallel).
pub struct ApvDecoder;

/// Convert a decoded APV frame to a [`VideoFrame`].
pub fn apv_to_video_frame(f: filmcraft_apv::Frame) -> VideoFrame {
    use std::sync::Arc;
    let chroma = match f.chroma {
        filmcraft_apv::ChromaFormat::Yuv422 => filmcraft_frame::Chroma::C422,
        filmcraft_apv::ChromaFormat::Monochrome | filmcraft_apv::ChromaFormat::Yuv444 | filmcraft_apv::ChromaFormat::Yuv4444 => filmcraft_frame::Chroma::C444,
    };
    let mut color = filmcraft_color::ColorInfo { matrix: filmcraft_frame::default_matrix(f.width, f.height), ..filmcraft_color::ColorInfo::REC709 };
    if let Some(m) = filmcraft_color::Matrix::from_code(f.color.matrix) {
        color.matrix = m;
    }
    if let Some(t) = filmcraft_color::Transfer::from_code(f.color.transfer) {
        color.transfer = t;
    }
    if let Some(p) = primaries_from_code(f.color.primaries) {
        color.primaries = p;
    }
    if f.color.full_range {
        color.range = filmcraft_color::Range::Full;
    }
    let neutral = 1u16 << f.bit_depth.saturating_sub(1);
    let (cb, cr) = if f.chroma == filmcraft_apv::ChromaFormat::Monochrome {
        let u = vec![neutral; (f.width as usize) * (f.height as usize)];
        (u.clone(), u)
    } else {
        (f.cb, f.cr)
    };
    let data = if f.bit_depth == 8 {
        let to8 = |p: Vec<u16>| Arc::new(p.into_iter().map(|v| v as u8).collect::<Vec<u8>>());
        filmcraft_frame::PixelData::Yuv8 { planes: [to8(f.y), to8(cb), to8(cr)], chroma, alpha: f.alpha.map(to8) }
    } else {
        filmcraft_frame::PixelData::Yuv16 {
            planes: [Arc::new(f.y), Arc::new(cb), Arc::new(cr)],
            chroma,
            bits: f.bit_depth as u32,
            alpha: f.alpha.map(Arc::new),
        }
    };
    VideoFrame { width: f.width, height: f.height, data, color, par: (1, 1), pts: filmcraft_time::Tick::ZERO }
}

impl VideoDecoder for ApvDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let f = filmcraft_apv::decode_frame(sample).map_err(|e| CodecError::Decode(e.to_string()))?;
        Ok(vec![DecodedFrame { pts, frame: apv_to_video_frame(f), draft: false }])
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        Vec::new()
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        "FilmCraft APV"
    }
    fn intra_only(&self) -> bool {
        true
    }
}

pub fn apv_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    matches!(e.codec, CodecConfig::Apv(_)).then(|| Ok(Box::new(ApvDecoder) as Box<dyn VideoDecoder>))
}

/// Our DNxHD / DNxHR (VC-3) decoder (every frame is intra; macroblock rows decode in parallel).
pub struct DnxDecoder;

/// Convert a decoded VC-3 frame to a [`VideoFrame`]. RGB (4:4:4) frames are converted to
/// BT.709 video-range Y'CbCr 4:4:4 at the coded depth.
pub fn dnx_to_video_frame(f: filmcraft_dnx::Frame) -> VideoFrame {
    use std::sync::Arc;
    let chroma = match f.chroma {
        filmcraft_dnx::ChromaFormat::Yuv420 => filmcraft_frame::Chroma::C420,
        filmcraft_dnx::ChromaFormat::Yuv422 => filmcraft_frame::Chroma::C422,
        filmcraft_dnx::ChromaFormat::Yuv444 => filmcraft_frame::Chroma::C444,
    };
    let mut color = filmcraft_color::ColorInfo::REC709;
    if matches!(f.color_volume, filmcraft_dnx::ColorVolume::Bt2020Ncl | filmcraft_dnx::ColorVolume::Bt2020Cl) {
        color.matrix = filmcraft_color::Matrix::Bt2020Ncl;
        color.primaries = filmcraft_color::Primaries::Bt2020;
    }
    let (mut y, mut cb, mut cr) = (f.y, f.cb, f.cr);
    if f.rgb {
        // planes hold G, B, R (video range); derive Y'CbCr with the stream's matrix
        let (kr, kb) = color.matrix.kr_kb();
        let kg = 1.0 - kr - kb;
        let s = (1u32 << (f.bit_depth - 8)) as f32;
        let max = ((1u32 << f.bit_depth) - 1) as f32;
        let c = 224.0 / 219.0;
        for i in 0..y.len() {
            let (g, b, r) = (y[i] as f32, cb[i] as f32, cr[i] as f32);
            let yy = kr * r + kg * g + kb * b;
            let u = (b - yy) / (2.0 * (1.0 - kb)) * c + 128.0 * s;
            let v = (r - yy) / (2.0 * (1.0 - kr)) * c + 128.0 * s;
            y[i] = (yy + 0.5).clamp(0.0, max) as u16;
            cb[i] = (u + 0.5).clamp(0.0, max) as u16;
            cr[i] = (v + 0.5).clamp(0.0, max) as u16;
        }
    }
    let par = match f.par {
        (n, d) if n > 0 && d > 0 => (n as u32, d as u32),
        // thin rasters (1440 / 960 wide) are anamorphic 16:9
        _ if matches!(f.cid, 1244 | 1259 | 1260) => (4, 3),
        _ if f.cid == 1258 => (4, 3),
        _ => (1, 1),
    };
    let data = if f.bit_depth == 8 {
        let to8 = |p: Vec<u16>| Arc::new(p.into_iter().map(|v| v as u8).collect::<Vec<u8>>());
        filmcraft_frame::PixelData::Yuv8 { planes: [to8(y), to8(cb), to8(cr)], chroma, alpha: f.alpha.map(to8) }
    } else {
        filmcraft_frame::PixelData::Yuv16 { planes: [Arc::new(y), Arc::new(cb), Arc::new(cr)], chroma, bits: f.bit_depth as u32, alpha: f.alpha.map(Arc::new) }
    };
    VideoFrame { width: f.width, height: f.height, data, color, par, pts: filmcraft_time::Tick::ZERO }
}

impl VideoDecoder for DnxDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let f = filmcraft_dnx::decode_frame(sample).map_err(|e| CodecError::Decode(e.to_string()))?;
        Ok(vec![DecodedFrame { pts, frame: dnx_to_video_frame(f), draft: false }])
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        Vec::new()
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        "FilmCraft DNxHD/DNxHR"
    }
    fn intra_only(&self) -> bool {
        true
    }
}

pub fn dnx_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    matches!(e.codec, CodecConfig::Dnx { .. }).then(|| Ok(Box::new(DnxDecoder) as Box<dyn VideoDecoder>))
}

/// Our MPEG-1 / MPEG-2 video decoder (Main / 4:2:2 profile, field and frame pictures).
pub struct Mpeg2Decoder {
    dec: filmcraft_mpeg2v::Decoder,
    /// Sequence header (and extensions) fed after a reset, so a random-access point without its
    /// own sequence header decodes (MKV `CodecPrivate`, or the stream's first header).
    header: Vec<u8>,
}

impl Mpeg2Decoder {
    /// A decoder with the process-wide [`crate::decoder_limits`].
    pub fn new(header: Vec<u8>) -> Self {
        Self::with_limits(header, crate::decoder_limits())
    }
    /// [`Mpeg2Decoder::new`] with explicit limits (kept across resets).
    pub fn with_limits(header: Vec<u8>, limits: crate::DecoderLimits) -> Self {
        let mut dec = filmcraft_mpeg2v::Decoder::new();
        limits.apply_mpeg2(&mut dec);
        let mut d = Self { dec, header };
        d.prime();
        d
    }
    fn prime(&mut self) {
        if !self.header.is_empty() {
            let _ = self.dec.decode(&self.header, 0);
        }
    }
}

/// The sequence header with its extensions at the start of an MPEG video sample (up to the first
/// GOP or picture start code).
pub fn mpeg2_sequence_header(sample: &[u8]) -> Option<Vec<u8>> {
    let codes = filmcraft_mpeg2v::start_codes(sample);
    let (start, _) = *codes.iter().find(|c| c.1 == 0xB3)?;
    let end = codes.iter().find(|c| c.0 > start && matches!(c.1, 0x00 | 0xB8 | 0x01..=0xAF)).map_or(sample.len(), |c| c.0);
    Some(sample[start..end].to_vec())
}

/// Convert a decoded MPEG-1/2 picture. Colour comes from the sequence display extension
/// (defaults: BT.601 for SD, BT.709 for HD); the pixel aspect from the aspect ratio code.
pub fn mpeg2_to_video_frame(p: filmcraft_mpeg2v::Picture) -> VideoFrame {
    use std::sync::Arc;
    let info = &p.info;
    let mut color = filmcraft_color::ColorInfo { matrix: filmcraft_frame::default_matrix(p.width, p.height), ..filmcraft_color::ColorInfo::REC709 };
    if info.width <= 1024 && info.height <= 576 {
        color.primaries = if info.height == 576 || info.height == 608 { filmcraft_color::Primaries::Bt601_625 } else { filmcraft_color::Primaries::Bt601_525 };
    }
    if let Some((prim, transfer, matrix)) = info.colour {
        if let Some(m) = filmcraft_color::Matrix::from_code(matrix) {
            color.matrix = m;
        }
        if let Some(t) = filmcraft_color::Transfer::from_code(transfer) {
            color.transfer = t;
        }
        if let Some(pr) = primaries_from_code(prim) {
            color.primaries = pr;
        }
    }
    let chroma = match p.chroma {
        filmcraft_mpeg2v::ChromaFormat::Yuv420 => filmcraft_frame::Chroma::C420,
        filmcraft_mpeg2v::ChromaFormat::Yuv422 => filmcraft_frame::Chroma::C422,
        filmcraft_mpeg2v::ChromaFormat::Yuv444 => filmcraft_frame::Chroma::C444,
    };
    let par = info.sar;
    VideoFrame {
        width: p.width,
        height: p.height,
        data: filmcraft_frame::PixelData::Yuv8 { planes: [Arc::new(p.y), Arc::new(p.cb), Arc::new(p.cr)], chroma, alpha: None },
        color,
        par: if par.0 > 0 && par.1 > 0 { par } else { (1, 1) },
        pts: filmcraft_time::Tick::ZERO,
    }
}

/// "YUV 4:2:2 8-bit, interlaced (upper field first)" for the media info.
pub fn mpeg2_pixel_format(info: &filmcraft_mpeg2v::SequenceInfo, field_order: Option<filmcraft_mpeg2v::FieldOrder>) -> String {
    let sub = match info.chroma {
        filmcraft_mpeg2v::ChromaFormat::Yuv420 => "4:2:0",
        filmcraft_mpeg2v::ChromaFormat::Yuv422 => "4:2:2",
        filmcraft_mpeg2v::ChromaFormat::Yuv444 => "4:4:4",
    };
    let scan = match field_order {
        Some(filmcraft_mpeg2v::FieldOrder::TopFirst) => ", interlaced (upper field first)",
        Some(filmcraft_mpeg2v::FieldOrder::BottomFirst) => ", interlaced (lower field first)",
        None => ", progressive",
    };
    format!("YUV {sub} 8-bit{scan}")
}

impl VideoDecoder for Mpeg2Decoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let pics = self.dec.decode(sample, pts).map_err(|e| CodecError::Decode(e.to_string()))?;
        Ok(pics.into_iter().map(|p| DecodedFrame { pts: p.pts, frame: mpeg2_to_video_frame(p), draft: false }).collect())
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.dec.flush().into_iter().map(|p| DecodedFrame { pts: p.pts, frame: mpeg2_to_video_frame(p), draft: false }).collect()
    }
    fn reset(&mut self) {
        self.dec.reset();
        self.prime();
    }
    fn name(&self) -> &str {
        "FilmCraft MPEG-2"
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        Some(filmcraft_mpeg2v::scan_access_unit(sample).is_intra())
    }
    fn is_disposable(&self, sample: &[u8]) -> bool {
        filmcraft_mpeg2v::scan_access_unit(sample).is_disposable()
    }
}

/// QuickTime / MP4 sample entries carrying MPEG-1/2 video: XDCAM (EX/HD/HD422), IMX, HDV,
/// generic `mp2v`/`mpg2`, and `mp4v` whose `esds` object type is MPEG-1/2 video (0x60-0x65, 0x6A).
fn is_mpeg2_entry(fourcc: &[u8; 4], raw: &[u8]) -> bool {
    match fourcc {
        b"mp2v" | b"mpg2" | b"m2v1" | b"mpg1" | b"m1v " | b"m1v1" | b"mx3n" | b"mx4n" | b"mx5n" | b"mx3p" | b"mx4p" | b"mx5p" | b"xdhd" | b"xdh2" => true,
        [b'x', b'd', b'v' | b'5', _] | [b'h', b'd', b'v', _] => true,
        b"mp4v" => esds_object_type(raw).is_some_and(|t| (0x60..=0x65).contains(&t) || t == 0x6A),
        _ => false,
    }
}

/// objectTypeIndication of the DecoderConfigDescriptor inside an `esds` box in `raw`.
fn esds_object_type(raw: &[u8]) -> Option<u8> {
    let at = raw.windows(4).position(|w| w == b"esds")? + 8;
    let mut p = at;
    let size = |p: &mut usize| -> Option<usize> {
        let mut n = 0usize;
        for _ in 0..4 {
            let b = *raw.get(*p)?;
            *p += 1;
            n = (n << 7) | (b & 0x7F) as usize;
            if b & 0x80 == 0 {
                break;
            }
        }
        Some(n)
    };
    if *raw.get(p)? != 0x03 {
        return None;
    }
    p += 1;
    size(&mut p)?;
    let flags = *raw.get(p + 2)?;
    p += 3;
    if flags & 0x80 != 0 {
        p += 2;
    }
    if flags & 0x40 != 0 {
        p += 1 + *raw.get(p)? as usize;
    }
    if flags & 0x20 != 0 {
        p += 2;
    }
    if *raw.get(p)? != 0x04 {
        return None;
    }
    p += 1;
    size(&mut p)?;
    raw.get(p).copied()
}

/// The layout of an uncompressed QuickTime / MP4 sample entry, `None` for any other codec.
pub(crate) fn raw_mov_format(e: &SampleEntry) -> Option<RawFormat> {
    RawFormat::from_mov(e.format.0, e.video.as_ref()?.depth)
}

/// Uncompressed QuickTime / MP4 video (`raw ` 24-bit RGB or 32-bit ARGB, `2vuy`, `v210`, #2340).
pub fn raw_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    let v = e.video.as_ref()?;
    let format = raw_mov_format(e)?;
    Some(RawVideoDecoder::new(format, u32::from(v.width), u32::from(v.height), false).map(|d| Box::new(d) as Box<dyn VideoDecoder>))
}

pub fn mpeg2_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    match &e.codec {
        CodecConfig::Unknown { fourcc, raw } if is_mpeg2_entry(&fourcc.0, raw) => {
            // MKV puts the sequence header in CodecPrivate (passed as `raw` for `mp2v`)
            let header = if fourcc.0 == *b"mp2v" { mpeg2_sequence_header(raw).unwrap_or_default() } else { Vec::new() };
            Some(Ok(Box::new(Mpeg2Decoder::new(header)) as Box<dyn VideoDecoder>))
        }
        _ => None,
    }
}

#[cfg(test)]
mod disposable_tests {
    use super::{h264_disposable, hevc_disposable};

    /// A 4-byte length-prefixed sample of the given NAL units.
    fn sample(nals: &[&[u8]]) -> Vec<u8> {
        let mut v = Vec::new();
        for n in nals {
            v.extend_from_slice(&(n.len() as u32).to_be_bytes());
            v.extend_from_slice(n);
        }
        v
    }

    #[test]
    fn h264_non_reference_access_units() {
        // nal_ref_idc 0 slice (type 1), with an SEI (type 6) before it
        assert!(h264_disposable(&sample(&[&[0x06, 5, 1], &[0x01, 0x9a, 0]]), 4));
        // reference P slice (nal_ref_idc 2), IDR, mixed reference / non-reference slices
        assert!(!h264_disposable(&sample(&[&[0x41, 0x9a]]), 4));
        assert!(!h264_disposable(&sample(&[&[0x65, 0x88]]), 4));
        assert!(!h264_disposable(&sample(&[&[0x01, 0x9a], &[0x21, 0x9a]]), 4));
        // no slice at all, truncated data
        assert!(!h264_disposable(&sample(&[&[0x06, 5]]), 4));
        assert!(!h264_disposable(&[0, 0, 0, 9, 1], 4));
    }

    #[test]
    fn hevc_sub_layer_non_reference_pictures_of_the_top_layer() {
        let nal = |t: u8, tid1: u8| [t << 1, tid1, 0xaf];
        // TRAIL_N (0) at TemporalId 0 with one temporal layer
        assert!(hevc_disposable(&sample(&[&nal(39, 1), &nal(0, 1)]), 4, Some(0)));
        // TRAIL_R (1), CRA (21), IDR (19) are referenced
        for t in [1u8, 19, 21] {
            assert!(!hevc_disposable(&sample(&[&nal(t, 1)]), 4, Some(0)), "type {t}");
        }
        // RASL_N (8) at the top layer of two; at a lower layer it may be referenced
        assert!(hevc_disposable(&sample(&[&nal(8, 2)]), 4, Some(1)));
        assert!(!hevc_disposable(&sample(&[&nal(0, 1)]), 4, Some(1)));
        // unknown layering: never
        assert!(!hevc_disposable(&sample(&[&nal(0, 1)]), 4, None));
    }
}

/// Uncompressed video layouts (AVI `BI_RGB` and YUV FourCCs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawFormat {
    /// 24-bit B, G, R; rows padded to 4 bytes.
    Bgr24,
    /// 32-bit B, G, R, X.
    Bgrx32,
    /// Packed 4:2:2: Y0 U Y1 V (`YUY2`, `YUYV`).
    Yuy2,
    /// Packed 4:2:2: U Y0 V Y1 (`UYVY`, `2vuy`).
    Uyvy,
    /// Planar 4:2:0: Y, U, V (`I420`, `IYUV`).
    I420,
    /// Planar 4:2:0: Y, V, U (`YV12`).
    Yv12,
    /// Y plane, interleaved U V at half resolution (`NV12`).
    Nv12,
    /// Luma only (`Y800`, `GREY`, `Y8  `).
    Gray8,
    /// 24-bit R, G, B; rows padded to an even byte count (QuickTime `raw ` at depth 24). The last
    /// row's pad byte may be missing.
    Rgb24,
    /// 32-bit A, R, G, B, the alpha straight (QuickTime `raw ` at depth 32): the one layout here
    /// that keeps an alpha channel.
    Argb32,
    /// 10-bit 4:2:2 Y'CbCr, six pixels in four little-endian words, rows padded to 128 bytes
    /// (QuickTime `v210`); shown at 8 bits.
    V210,
}

impl RawFormat {
    /// The layout of an AVI video stream: `BI_RGB` with its bit count, or a YUV FourCC.
    /// `BI_BITFIELDS` needs its colour masks, so it goes through [`Self::from_avi_bitfields`].
    pub fn from_avi(compression: [u8; 4], bit_count: u16) -> Option<RawFormat> {
        if u32::from_le_bytes(compression) == 0 {
            return match bit_count {
                24 => Some(RawFormat::Bgr24),
                32 => Some(RawFormat::Bgrx32),
                _ => None,
            };
        }
        let mut upper = compression;
        upper.make_ascii_uppercase();
        Some(match &upper {
            b"YUY2" | b"YUYV" | b"YUNV" | b"V422" => RawFormat::Yuy2,
            b"UYVY" | b"2VUY" | b"UYNV" | b"HDYC" => RawFormat::Uyvy,
            b"I420" | b"IYUV" => RawFormat::I420,
            b"YV12" => RawFormat::Yv12,
            b"NV12" => RawFormat::Nv12,
            b"Y800" | b"GREY" | b"GRAY" | b"Y8  " => RawFormat::Gray8,
            _ => return None,
        })
    }

    /// The layout of an AVI `BI_BITFIELDS` stream: only 32-bit with the masks that make it B, G,
    /// R, X (R `0x00ff_0000`, G `0x0000_ff00`, B `0x0000_00ff`). Other masks are another byte
    /// order or packing.
    pub fn from_avi_bitfields(bit_count: u16, [r, g, b]: [u32; 3]) -> Option<RawFormat> {
        (bit_count == 32 && (r, g, b) == (0x00ff_0000, 0x0000_ff00, 0x0000_00ff)).then_some(RawFormat::Bgrx32)
    }

    /// The layout of a QuickTime / MP4 video sample entry (`raw ` RGB at depth 24 or
    /// ARGB at depth 32, `2vuy`, `v210`).
    pub fn from_mov(fourcc: [u8; 4], depth: u16) -> Option<RawFormat> {
        match (&fourcc, depth) {
            (b"raw ", 24) => Some(RawFormat::Rgb24),
            (b"raw ", 32) => Some(RawFormat::Argb32),
            (b"2vuy", _) => Some(RawFormat::Uyvy),
            (b"v210", _) => Some(RawFormat::V210),
            _ => None,
        }
    }

    /// Whether the pictures carry an alpha channel (AVI's 32-bit RGB has a spare byte, not alpha).
    pub fn has_alpha(self) -> bool {
        self == RawFormat::Argb32
    }

    pub fn label(self) -> &'static str {
        match self {
            RawFormat::Argb32 => "Uncompressed ARGB 32-bit",
            RawFormat::Bgr24 | RawFormat::Rgb24 => "Uncompressed RGB 24-bit",
            RawFormat::Bgrx32 => "Uncompressed RGB 32-bit",
            RawFormat::Yuy2 | RawFormat::Uyvy => "Uncompressed YUV 4:2:2",
            RawFormat::I420 | RawFormat::Yv12 | RawFormat::Nv12 => "Uncompressed YUV 4:2:0",
            RawFormat::Gray8 => "Uncompressed greyscale",
            RawFormat::V210 => "Uncompressed YUV 4:2:2 10-bit",
        }
    }
}

#[cfg(test)]
mod hevc_depth_tests {
    use super::*;
    use filmcraft_hevc::{ChromaFormat, Plane};

    /// 8-bit luma with 10-bit chroma (and the reverse) become one 10-bit frame: the shallower
    /// planes are scaled up, instead of 10-bit chroma being read as 8-bit (or 8-bit chroma as 10).
    #[test]
    fn planes_of_different_depths_share_the_deeper_one() {
        let size = [2, 2, 1, 1, 2, 1];
        let check = |planes: [Plane; 3], depths, want: [Vec<u16>; 3]| match hevc_pixel_data(planes, depths, ChromaFormat::C420, size) {
            filmcraft_frame::PixelData::Yuv16 { planes, bits, .. } => {
                assert_eq!(bits, 10, "{depths:?}");
                assert_eq!(planes.map(|p| p.to_vec()), want, "{depths:?}");
            }
            _ => panic!("{depths:?}: 16-bit planes expected"),
        };
        check([Plane::U16(vec![16, 128, 235, 255]), Plane::U16(vec![512]), Plane::U16(vec![900])], (8, 10), [vec![64, 512, 940, 1020], vec![512], vec![900]]);
        check([Plane::U16(vec![64, 512, 940, 1020]), Plane::U16(vec![128]), Plane::U16(vec![225])], (10, 8), [vec![64, 512, 940, 1020], vec![512], vec![900]]);
        // equal depths are unchanged; all-8-bit planes stay 8-bit
        let same = hevc_pixel_data([Plane::U16(vec![1, 2, 3, 4]), Plane::U16(vec![5]), Plane::U16(vec![6])], (10, 10), ChromaFormat::C420, size);
        assert!(
            matches!(same, filmcraft_frame::PixelData::Yuv16 { bits: 10, ref planes, .. } if planes[0].as_slice() == [1, 2, 3, 4] && planes[2].as_slice() == [6])
        );
        let eight = hevc_pixel_data([Plane::U8(vec![1, 2, 3, 4]), Plane::U8(vec![5]), Plane::U8(vec![6])], (8, 8), ChromaFormat::C420, size);
        assert!(matches!(eight, filmcraft_frame::PixelData::Yuv8 { .. }));
    }

    /// 4:2:2 pictures become 4:2:2 frames at either depth: the chroma planes keep all their lines
    /// (one per luma line) and the frame says so, so they reach the renderer unsquashed.
    #[test]
    fn a_422_picture_becomes_a_422_frame() {
        // 4 x 3 luma, 2 x 3 chroma, strides with padding
        let size = [4, 3, 2, 3, 5, 3];
        let y: Vec<u16> = (0..15).collect();
        let c: Vec<u16> = (100..109).collect();
        let tight_c = [100, 101, 103, 104, 106, 107];
        match hevc_pixel_data([Plane::U16(y.clone()), Plane::U16(c.clone()), Plane::U16(c.clone())], (10, 10), ChromaFormat::C422, size) {
            filmcraft_frame::PixelData::Yuv16 { planes, chroma, bits, .. } => {
                assert_eq!((chroma, bits), (filmcraft_frame::Chroma::C422, 10));
                assert_eq!(planes[0].as_slice(), [0, 1, 2, 3, 5, 6, 7, 8, 10, 11, 12, 13]);
                assert_eq!((planes[1].as_slice(), planes[2].as_slice()), (&tight_c[..], &tight_c[..]));
            }
            _ => panic!("16-bit planes expected"),
        }
        let y8: Vec<u8> = (0..15).collect();
        let c8: Vec<u8> = (100..109).collect();
        match hevc_pixel_data([Plane::U8(y8), Plane::U8(c8.clone()), Plane::U8(c8)], (8, 8), ChromaFormat::C422, size) {
            filmcraft_frame::PixelData::Yuv8 { planes, chroma, .. } => {
                assert_eq!(chroma, filmcraft_frame::Chroma::C422);
                assert_eq!(planes[1].len(), 6);
            }
            _ => panic!("8-bit planes expected"),
        }
    }

    /// 4:4:4 pictures become 4:4:4 frames (full-size chroma planes, labelled so), at either depth.
    #[test]
    fn a_444_picture_becomes_a_444_frame() {
        // 3 x 2 picture, strides with padding
        let size = [3, 2, 3, 2, 4, 4];
        let y: Vec<u16> = (0..8).collect();
        let c: Vec<u16> = (500..508).collect();
        match hevc_pixel_data([Plane::U16(y), Plane::U16(c.clone()), Plane::U16(c)], (10, 10), ChromaFormat::C444, size) {
            filmcraft_frame::PixelData::Yuv16 { planes, chroma, bits, .. } => {
                assert_eq!((chroma, bits), (filmcraft_frame::Chroma::C444, 10));
                assert_eq!(planes[0].as_slice(), [0, 1, 2, 4, 5, 6]);
                assert_eq!(planes[1].as_slice(), [500, 501, 502, 504, 505, 506]);
            }
            _ => panic!("16-bit planes expected"),
        }
        let p8 = |n: u8| Plane::U8((0..8).map(|i| i + n).collect());
        match hevc_pixel_data([p8(0), p8(50), p8(90)], (8, 8), ChromaFormat::C444, size) {
            filmcraft_frame::PixelData::Yuv8 { planes, chroma, .. } => {
                assert_eq!(chroma, filmcraft_frame::Chroma::C444);
                assert_eq!(planes[2].as_slice(), [90, 91, 92, 94, 95, 96]);
            }
            _ => panic!("8-bit planes expected"),
        }
    }

    /// Monochrome pictures (empty chroma planes) become grey frames: 4:2:0 with neutral chroma at
    /// the luma depth (128 at 8 bits, 512 at 10, 2048 at 12), whatever depth the SPS gave chroma.
    #[test]
    fn a_monochrome_picture_becomes_a_grey_frame() {
        // 5 x 3 luma (odd sizes round the chroma up), stride 6
        let size = [5, 3, 0, 0, 6, 0];
        let luma: Vec<u16> = (0..18).collect();
        for (depth, neutral) in [(10u32, 512u16), (12, 2048)] {
            match hevc_pixel_data([Plane::U16(luma.clone()), Plane::U16(vec![]), Plane::U16(vec![])], (depth, 8), ChromaFormat::C400, size) {
                filmcraft_frame::PixelData::Yuv16 { planes, chroma, bits, .. } => {
                    assert_eq!((chroma, bits), (filmcraft_frame::Chroma::C420, depth));
                    assert_eq!(planes[0].as_slice(), [0, 1, 2, 3, 4, 6, 7, 8, 9, 10, 12, 13, 14, 15, 16]);
                    assert_eq!((planes[1].as_slice(), planes[2].as_slice()), (&[neutral; 6][..], &[neutral; 6][..]));
                }
                _ => panic!("16-bit planes expected"),
            }
        }
        match hevc_pixel_data([Plane::U8(vec![7; 18]), Plane::U8(vec![]), Plane::U8(vec![])], (8, 8), ChromaFormat::C400, size) {
            filmcraft_frame::PixelData::Yuv8 { planes, chroma, .. } => {
                assert_eq!(chroma, filmcraft_frame::Chroma::C420);
                assert_eq!((planes[0].len(), planes[1].as_slice(), planes[2].as_slice()), (15, &[128u8; 6][..], &[128u8; 6][..]));
            }
            _ => panic!("8-bit planes expected"),
        }
    }
}

#[cfg(test)]
mod h264_depth_tests {
    use super::*;
    use filmcraft_h264::{ChromaFormat, Plane};

    /// High 10 and High 4:2:2 pictures become 10-bit and 4:2:2 frames (they were all labelled
    /// 8-bit 4:2:0); 8-bit 4:2:0 stays an 8-bit 4:2:0 frame, and mixed depths share the deeper.
    #[test]
    fn high10_and_422_pictures_keep_their_depth_and_sampling() {
        // 4 x 3 luma, 2 x 3 chroma (4:2:2), strides with padding
        let size = [4, 3, 2, 3, 5, 3];
        let y: Vec<u16> = (1000..1015).collect();
        let c: Vec<u16> = (100..109).collect();
        match h264_pixel_data([Plane::U16(y), Plane::U16(c.clone()), Plane::U16(c)], (10, 10), ChromaFormat::C422, size) {
            filmcraft_frame::PixelData::Yuv16 { planes, chroma, bits, .. } => {
                assert_eq!((chroma, bits), (filmcraft_frame::Chroma::C422, 10));
                assert_eq!(planes[0].as_slice(), [1000, 1001, 1002, 1003, 1005, 1006, 1007, 1008, 1010, 1011, 1012, 1013]);
                assert_eq!(planes[1].as_slice(), [100, 101, 103, 104, 106, 107]);
            }
            _ => panic!("16-bit planes expected"),
        }
        let size = [2, 2, 1, 1, 2, 1];
        match h264_pixel_data([Plane::U16(vec![4, 5, 6, 7]), Plane::U16(vec![512]), Plane::U16(vec![9])], (10, 10), ChromaFormat::C420, size) {
            filmcraft_frame::PixelData::Yuv16 { chroma, bits, .. } => assert_eq!((chroma, bits), (filmcraft_frame::Chroma::C420, 10)),
            _ => panic!("16-bit planes expected"),
        }
        match h264_pixel_data([Plane::U16(vec![16, 235, 128, 1]), Plane::U16(vec![512]), Plane::U16(vec![9])], (8, 10), ChromaFormat::C420, size) {
            filmcraft_frame::PixelData::Yuv16 { planes, bits, .. } => {
                assert_eq!(bits, 10);
                assert_eq!(planes[0].as_slice(), [64, 940, 512, 4], "8-bit luma scaled to the 10-bit chroma");
            }
            _ => panic!("16-bit planes expected"),
        }
        let eight = h264_pixel_data([Plane::U8(vec![1, 2, 3, 4]), Plane::U8(vec![5]), Plane::U8(vec![6])], (8, 8), ChromaFormat::C420, size);
        assert!(matches!(eight, filmcraft_frame::PixelData::Yuv8 { chroma: filmcraft_frame::Chroma::C420, .. }));
    }
}

#[cfg(test)]
mod raw_format_tests {
    use super::*;

    fn rgba(format: RawFormat, w: u32, h: u32, s: &[u8]) -> Result<Vec<u8>> {
        Ok(RawVideoDecoder::new(format, w, h, false)?.picture(s)?.to_rgba8())
    }

    /// QuickTime `raw ` 24-bit rows start on an even byte: an odd width carries a pad byte a row
    /// (only the last row's may be missing), so rows read as unpadded came out sheared.
    #[test]
    fn quicktime_rgb24_rows_are_padded_to_even_bytes() -> Result<()> {
        assert_eq!(rgba(RawFormat::Rgb24, 1, 1, &[1, 2, 3])?, [1, 2, 3, 255]);
        assert_eq!(rgba(RawFormat::Rgb24, 1, 2, &[1, 2, 3, 0, 4, 5, 6, 0])?, [1, 2, 3, 255, 4, 5, 6, 255]);
        // the last row's pad byte may be missing, but earlier rows are still padded
        assert_eq!(rgba(RawFormat::Rgb24, 1, 2, &[1, 2, 3, 0, 4, 5, 6])?, [1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(rgba(RawFormat::Rgb24, 1, 2, &[1, 2, 3, 4, 5, 6]).is_err(), "unpadded rows are too short");
        // an even row length has no pad
        assert_eq!(rgba(RawFormat::Rgb24, 2, 1, &[1, 2, 3, 4, 5, 6])?, [1, 2, 3, 255, 4, 5, 6, 255]);
        Ok(())
    }

    /// QuickTime `raw ` at depth 32 is A, R, G, B: the alpha is kept as it is, and rows need no
    /// padding at any width. A short frame is an error.
    #[test]
    fn quicktime_argb32_keeps_its_alpha() -> Result<()> {
        assert_eq!(RawFormat::from_mov(*b"raw ", 32), Some(RawFormat::Argb32));
        assert_eq!(RawFormat::from_mov(*b"raw ", 16), None);
        let s = [0, 1, 2, 3, 128, 4, 5, 6, 255, 7, 8, 9];
        let want = [1, 2, 3, 0, 4, 5, 6, 128, 7, 8, 9, 255];
        assert_eq!(rgba(RawFormat::Argb32, 3, 1, &s)?, want);
        assert_eq!(rgba(RawFormat::Argb32, 1, 3, &s)?, want);
        assert!(rgba(RawFormat::Argb32, 3, 1, &s[..11]).is_err(), "a short frame");
        assert!(RawFormat::Argb32.has_alpha() && !RawFormat::Bgrx32.has_alpha());
        Ok(())
    }

    #[test]
    fn bitfields_need_their_masks() {
        assert_eq!(RawFormat::from_avi(3u32.to_le_bytes(), 32), None);
        assert_eq!(RawFormat::from_avi(0u32.to_le_bytes(), 32), Some(RawFormat::Bgrx32));
        assert_eq!(RawFormat::from_avi_bitfields(32, [0x00ff_0000, 0x0000_ff00, 0x0000_00ff]), Some(RawFormat::Bgrx32));
        assert_eq!(RawFormat::from_avi_bitfields(32, [0x0000_00ff, 0x0000_ff00, 0x00ff_0000]), None);
        assert_eq!(RawFormat::from_avi_bitfields(24, [0x00ff_0000, 0x0000_ff00, 0x0000_00ff]), None);
    }
}

/// Uncompressed frames (each sample one picture of a [`RawFormat`]).
pub struct RawVideoDecoder {
    format: RawFormat,
    width: u32,
    height: u32,
    /// RGB rows are stored bottom-up (a positive `BITMAPINFOHEADER` height).
    bottom_up: bool,
}

impl RawVideoDecoder {
    pub fn new(format: RawFormat, width: u32, height: u32, bottom_up: bool) -> Result<Self> {
        if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
            return Err(CodecError::Unsupported(format!("{width}x{height} uncompressed video")));
        }
        Ok(Self { format, width, height, bottom_up })
    }

    fn yuv(&self, planes: [Vec<u8>; 3], chroma: filmcraft_frame::Chroma) -> VideoFrame {
        use std::sync::Arc;
        let [y, u, v] = planes;
        VideoFrame {
            width: self.width,
            height: self.height,
            data: filmcraft_frame::PixelData::Yuv8 { planes: [Arc::new(y), Arc::new(u), Arc::new(v)], chroma, alpha: None },
            color: vui_color(self.width, self.height, 2, 2, 2, false),
            par: (1, 1),
            pts: filmcraft_time::Tick::ZERO,
        }
    }

    fn picture(&self, s: &[u8]) -> Result<VideoFrame> {
        let (w, h) = (self.width as usize, self.height as usize);
        let short = || CodecError::Decode(format!("{} frame of {} bytes is too short for {w}x{h}", self.format.label(), s.len()));
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        Ok(match self.format {
            RawFormat::Bgr24 | RawFormat::Bgrx32 => {
                let bpp = if self.format == RawFormat::Bgr24 { 3 } else { 4 };
                let stride = (w * bpp).div_ceil(4) * 4;
                if s.len() < stride * h {
                    return Err(short());
                }
                let mut rgba = Vec::with_capacity(w * h * 4);
                for row in 0..h {
                    let src = if self.bottom_up { h - 1 - row } else { row };
                    for px in s.get(src * stride..src * stride + w * bpp).unwrap_or_default().chunks_exact(bpp) {
                        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                    }
                }
                VideoFrame::rgba8(self.width, self.height, rgba)
            }
            RawFormat::Rgb24 => {
                // QuickTime starts each scanline on an even byte, so odd widths carry one pad
                // byte a row; only the last row's may be missing
                let (row_len, stride) = (w * 3, (w * 3).next_multiple_of(2));
                if h > 0 && s.len() < stride * (h - 1) + row_len {
                    return Err(short());
                }
                let mut rgba = Vec::with_capacity(w * h * 4);
                for r in 0..h {
                    let row = s.get(r * stride..r * stride + row_len).ok_or_else(short)?;
                    for px in row.as_chunks::<3>().0 {
                        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                    }
                }
                VideoFrame::rgba8(self.width, self.height, rgba)
            }
            RawFormat::Argb32 => {
                let px = s.get(..w * h * 4).ok_or_else(short)?;
                let rgba = px.as_chunks::<4>().0.iter().flat_map(|&[a, r, g, b]| [r, g, b, a]).collect();
                VideoFrame::rgba8(self.width, self.height, rgba)
            }
            RawFormat::V210 => {
                // 6 pixels per 16 bytes; each row padded to a multiple of 128 bytes (48 pixels)
                let stride = w.div_ceil(48) * 128;
                if s.len() < stride * h {
                    return Err(short());
                }
                let (mut y, mut u, mut v) = (Vec::with_capacity(w * h), Vec::with_capacity(cw * h), Vec::with_capacity(cw * h));
                for row in s.chunks_exact(stride).take(h) {
                    // the row's 10-bit samples in order: Cb Y Cr Y Cb Y Cr Y …, kept at 8 bits
                    let mut comps = row.as_chunks::<4>().0.iter().flat_map(|b| {
                        let word = u32::from_le_bytes(*b);
                        [word & 0x3ff, (word >> 10) & 0x3ff, (word >> 20) & 0x3ff].map(|c| (c >> 2) as u8)
                    });
                    for x in 0..cw {
                        let (Some(cb), Some(y0), Some(cr), Some(y1)) = (comps.next(), comps.next(), comps.next(), comps.next()) else { break };
                        u.push(cb);
                        v.push(cr);
                        y.push(y0);
                        if 2 * x + 1 < w {
                            y.push(y1);
                        }
                    }
                }
                self.yuv([y, u, v], filmcraft_frame::Chroma::C422)
            }
            RawFormat::Yuy2 | RawFormat::Uyvy => {
                let stride = cw * 4;
                if s.len() < stride * h {
                    return Err(short());
                }
                let (yo, uo, vo, y2) = if self.format == RawFormat::Yuy2 { (0, 1, 3, 2) } else { (1, 0, 2, 3) };
                let (mut y, mut u, mut v) = (Vec::with_capacity(w * h), Vec::with_capacity(cw * h), Vec::with_capacity(cw * h));
                for row in s.chunks_exact(stride).take(h) {
                    for (k, q) in row.as_chunks::<4>().0.iter().enumerate() {
                        y.push(q[yo]);
                        if 2 * k + 1 < w {
                            y.push(q[y2]);
                        }
                        u.push(q[uo]);
                        v.push(q[vo]);
                    }
                }
                self.yuv([y, u, v], filmcraft_frame::Chroma::C422)
            }
            RawFormat::I420 | RawFormat::Yv12 | RawFormat::Nv12 | RawFormat::Gray8 => {
                let luma = w * h;
                let need = if self.format == RawFormat::Gray8 { luma } else { luma + 2 * cw * ch };
                if s.len() < need {
                    return Err(short());
                }
                let y = s.get(..luma).unwrap_or_default().to_vec();
                let (u, v) = match self.format {
                    RawFormat::Gray8 => (vec![128; cw * ch], vec![128; cw * ch]),
                    RawFormat::Nv12 => s.get(luma..luma + 2 * cw * ch).unwrap_or_default().as_chunks::<2>().0.iter().map(|p| (p[0], p[1])).unzip(),
                    _ => {
                        let a = s.get(luma..luma + cw * ch).unwrap_or_default().to_vec();
                        let b = s.get(luma + cw * ch..luma + 2 * cw * ch).unwrap_or_default().to_vec();
                        if self.format == RawFormat::Yv12 { (b, a) } else { (a, b) }
                    }
                };
                self.yuv([y, u, v], filmcraft_frame::Chroma::C420)
            }
        })
    }
}

impl VideoDecoder for RawVideoDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        Ok(vec![DecodedFrame { pts, frame: self.picture(sample)?, draft: false }])
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        Vec::new()
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        self.format.label()
    }
    fn intra_only(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod prores_color_tests {
    use super::*;
    use filmcraft_color::{Matrix, Primaries};

    /// One black ProRes 422 HQ frame of `w`×`h` whose header signals `color`.
    fn frame_with(w: u32, h: u32, color: filmcraft_prores::ColorInfo) -> Vec<u8> {
        use filmcraft_prores::{ChromaFormat, Encoder, EncoderConfig, Frame, Profile};
        let picture = Frame::new(w, h, ChromaFormat::Yuv422, 10, false);
        let mut cfg = EncoderConfig::new(Profile::Hq, w, h);
        cfg.color = color;
        Encoder::with_config(cfg).encode(&picture).expect("encode")
    }

    /// One black ProRes 422 HQ frame of `w`×`h` whose header signals the matrix `matrix` (ITU-T
    /// H.273 code point; 2 is unspecified) and leaves primaries and transfer unspecified.
    fn frame(w: u32, h: u32, matrix: u8) -> Vec<u8> {
        frame_with(w, h, filmcraft_prores::ColorInfo { primaries: 2, transfer: 2, matrix })
    }

    /// A frame header that leaves the matrix unspecified (ffmpeg's `prores_ks` without colour
    /// options) gets the matrix the stream info assumes for the frame's size, so an SD frame is
    /// BT.601 like its stream. A matrix the header states is kept at any size.
    #[test]
    fn unspecified_matrix_follows_the_frame_size() {
        for (w, h, code, want) in [
            (720, 480, 2, Matrix::Bt601),
            (720, 576, 2, Matrix::Bt601),
            (1280, 720, 2, Matrix::Bt709),
            (720, 480, 1, Matrix::Bt709),
            (1280, 720, 6, Matrix::Bt601),
        ] {
            let decoded = ProResDecoder::new().decode(&frame(w, h, code), 0).expect("decode");
            let color = decoded.first().map(|d| d.frame.color).expect("one frame");
            assert_eq!(color.matrix, want, "{w}x{h}, matrix code {code}");
            if code == 2 {
                assert_eq!(color.matrix, crate::stream_color::resolve(w, h, &[]).matrix, "{w}x{h}: the frame agrees with the stream info");
            }
        }
    }

    /// The primaries a frame header states reach the frame: without a container colour tag they
    /// are all the renderer has to tell BT.2020 or P3 D65 SDR from Rec. 709.
    #[test]
    fn stated_primaries_are_kept() {
        // DCI-P3 (11) reads as P3 D65 and SMPTE 240M (7) as the SMPTE 170M primaries it shares
        // (craft-libs 0032a5003, d7ffc5d12); both used to fall back to the default
        for (primaries, want) in
            [(9, Primaries::Bt2020), (12, Primaries::P3D65), (11, Primaries::P3D65), (7, Primaries::Bt601_525), (1, Primaries::Bt709), (2, Primaries::Bt709)]
        {
            let color = filmcraft_prores::ColorInfo { primaries, transfer: 1, matrix: 1 };
            let decoded = ProResDecoder::new().decode(&frame_with(1280, 720, color), 0).expect("decode");
            let color = decoded.first().map(|d| d.frame.color).expect("one frame");
            assert_eq!(color.primaries, want, "primaries code {primaries}");
        }
    }
}

#[cfg(test)]
mod prores_error_tests {
    use super::*;

    fn sample(w: u32, h: u32) -> Vec<u8> {
        let frame = filmcraft_prores::Frame::new(w, h, filmcraft_prores::ChromaFormat::Yuv422, 10, false);
        let mut enc = filmcraft_prores::Encoder::new(filmcraft_prores::Profile::Standard, w, h);
        enc.encode(&frame).unwrap()
    }

    #[test]
    fn a_frame_over_the_size_limit_is_unsupported_not_a_decode_error() {
        let data = sample(64, 48);
        let mut fits = ProResDecoder::with_limits(crate::DecoderLimits { max_luma_samples: Some(64 * 48), memory_budget: None });
        assert_eq!(fits.decode(&data, 0).unwrap().len(), 1);
        let mut over = ProResDecoder::with_limits(crate::DecoderLimits { max_luma_samples: Some(64 * 48 - 1), memory_budget: None });
        match over.decode(&data, 0) {
            Err(CodecError::Unsupported(s)) => assert!(s.starts_with("ProRes"), "{s}"),
            Err(e) => panic!("expected unsupported, got {e:?}"),
            Ok(_) => panic!("a frame over the limit decoded"),
        }
        // damaged data stays a decode error
        let mut dec = ProResDecoder::with_limits(crate::DecoderLimits::default());
        assert!(matches!(dec.decode(data.get(..12).unwrap(), 0), Err(CodecError::Decode(_))));
    }
}
