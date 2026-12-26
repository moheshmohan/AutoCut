//! Export: render a sequence range and encode it to a file.
//!
//! Frames are rendered in parallel batches (one frame per core, each frame itself row-parallel),
//! then encoded and muxed in order; audio is mixed per batch and interleaved. Progress and cancel
//! are shared atomics so the UI (Export mode, header progress) and MCP can observe/cancel jobs.
//!
//! Video encoders implement [`VideoEncoder`]; codec crates register theirs with
//! [`register_encoder`] (H.264, ProRes …). Built in: Motion-JPEG and uncompressed video (MOV), PNG / TIFF / BMP / JPEG /
//! Targa / DPX / OpenEXR sequences, GIF, WAV and AIFF.
//!
//! [`ExportSettings`] carries every Export-mode setting (frame size, rate, bitrate encoding, audio
//! format, multiplexer, captions, effects, metadata) as serde data; [`presets`] defines the
//! built-in presets.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

use std::io::Write;

mod aac_out;
pub use aac_out::encode_m4a;
mod ahead;
mod audio_out;
mod background;
pub use background::{on_own_threads, register_background_thread_start};
mod captions_out;
mod chapters_out;
mod deflate;
mod job;
mod mix_store;
mod mp3_out;
mod mxf_out;
mod pace;
mod pcm;
mod pipeline;
pub mod presets;
mod raster;
pub mod settings;
pub mod still;
pub use audio_out::LoudnessReport;
pub use job::{Exporter, Step, stepped};
pub use mxf_out::opatom_audio_paths;
pub use pcm::{image_sequence_path, write_aiff, write_wav};
pub use pipeline::limit_rgba8;
pub use presets::{ExportPreset, builtin_presets};
pub use settings::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use filmcraft_isobmff::SampleEntry;
use filmcraft_project::{ItemId, Project};
use filmcraft_render::SourceProvider;
use filmcraft_time::{FrameRate, Tick, TimeRange};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("no such sequence")]
    NoSequence,
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("I/O: {0}")]
    Io(String),
    #[error("encode: {0}")]
    Encode(String),
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, ExportError>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Format {
    /// MPEG-4 (or QuickTime, see [`Multiplexer`]), H.264 video + AAC audio.
    #[default]
    #[serde(rename = "h264", alias = "H264")]
    H264,
    /// MPEG-4 (or QuickTime, see [`Multiplexer`]), H.265 / HEVC Main (8-bit) video + AAC audio. There is no
    /// built-in encoder: a platform hardware encoder registers one ([`register_encoder`]) and says so
    /// with [`register_format_probe`]; [`available`] is false without it. HDR sequences export as HDR
    /// (Main 10, PQ / HLG) only where an encoder also says so with [`register_hdr_probe`]
    /// ([`hdr_available`]); elsewhere they are tone-mapped to SDR.
    #[serde(rename = "hevc", alias = "Hevc")]
    Hevc,
    /// MPEG-4, AV1 Main (8-bit) video + AAC audio. Like H.265 it has no built-in encoder: offered
    /// where a hardware encoder registers one.
    #[serde(rename = "av1", alias = "Av1")]
    Av1,
    /// QuickTime, Apple ProRes 422 (HQ unless the settings pick another flavour) + PCM.
    #[serde(rename = "prores", alias = "ProRes")]
    ProRes,
    /// QuickTime, Avid DNxHR (HQ unless the settings pick another profile) + PCM.
    #[serde(rename = "dnxhr", alias = "DnxHr")]
    DnxHr,
    /// QuickTime, APV (Advanced Professional Video, RFC 9924; 422-10 unless the settings pick
    /// another profile) + PCM.
    #[serde(rename = "apv", alias = "Apv")]
    Apv,
    /// QuickTime, Motion-JPEG + PCM.
    #[serde(rename = "mjpeg", alias = "Mjpeg")]
    Mjpeg,
    /// QuickTime, uncompressed video ([`ExportSettings::uncompressed_pixel_format`]: 8-bit 4:2:2
    /// `2vuy`, 10-bit 4:2:2 `v210`, or 24-bit RGB `raw `) + PCM. All three are made from an 8-bit
    /// SDR render (an HDR sequence is tone-mapped). The sample entry's `colr` box signals
    /// limited-range BT.709 for `2vuy` and `v210`, or full-range sRGB for RGB: uncompressed video
    /// has no colour description of its own.
    #[serde(rename = "uncompressed", alias = "Uncompressed")]
    Uncompressed,
    /// Numbered PNG stills ([`image_sequence_path`]).
    #[serde(rename = "png", alias = "PngSequence")]
    PngSequence,
    /// Numbered TIFF stills.
    #[serde(rename = "tiff", alias = "TiffSequence")]
    TiffSequence,
    /// Numbered BMP stills.
    #[serde(rename = "bmp", alias = "BmpSequence")]
    BmpSequence,
    /// Numbered JPEG stills (baseline, [`ExportSettings::quality`]).
    #[serde(rename = "jpg", alias = "JpegSequence")]
    JpegSequence,
    /// Numbered Targa stills (uncompressed, 24-bit, or 32-bit with [`ExportSettings::alpha`]).
    #[serde(rename = "tga", alias = "TgaSequence")]
    TgaSequence,
    /// Numbered DPX stills (SMPTE ST 268, 10-bit RGB, BT.709).
    #[serde(rename = "dpx", alias = "DpxSequence")]
    DpxSequence,
    /// Numbered OpenEXR stills (half-float scene-linear RGB, RGBA with [`ExportSettings::alpha`]).
    #[serde(rename = "exr", alias = "ExrSequence")]
    ExrSequence,
    #[serde(rename = "gif", alias = "Gif")]
    Gif,
    #[serde(rename = "wav", alias = "Wav")]
    Wav,
    #[serde(rename = "aiff", alias = "Aiff")]
    Aiff,
    /// AAC Audio: the mix alone, AAC-LC in an MPEG-4 audio file (`.m4a`), or a raw ADTS stream when
    /// the path ends in `.aac`.
    #[serde(rename = "aac", alias = "Aac")]
    Aac,
    /// FLAC (RFC 9639): lossless compressed audio.
    #[serde(rename = "flac", alias = "Flac")]
    Flac,
    /// MP3: the mix alone, MPEG-1 (or, at 16-24 kHz, MPEG-2) Audio Layer III at a constant bit
    /// rate in a plain `.mp3` stream, from our own encoder (`filmcraft-mp3enc`).
    #[serde(rename = "mp3", alias = "Mp3")]
    Mp3,
    /// MXF OP1a (SMPTE ST 378): frame-wrapped DNxHR, ProRes or H.264 ([`MxfVideoCodec`]) + PCM.
    #[serde(rename = "mxf-op1a", alias = "MxfOp1a")]
    MxfOp1a,
    /// MXF OP-Atom (SMPTE ST 390, Avid style): the picture in one file, one mono PCM file per
    /// audio channel ([`opatom_audio_paths`]).
    #[serde(rename = "mxf-opatom", alias = "MxfOpAtom")]
    MxfOpAtom,
}

impl Format {
    pub fn from_name(s: &str) -> Option<Format> {
        Some(match s.to_ascii_lowercase().replace([' ', '-', '_', '.'], "").as_str() {
            "h264" | "mp4" | "avc" | "m4v" => Format::H264,
            "hevc" | "h265" | "hvc1" | "hev1" | "x265" => Format::Hevc,
            "av1" | "av01" => Format::Av1,
            "prores" | "mov" | "appleprores" => Format::ProRes,
            "dnxhr" | "dnxhd" | "dnx" | "avid" | "aviddnxhr" | "aviddnxhd" | "vc3" => Format::DnxHr,
            "apv" | "apv1" => Format::Apv,
            "mxf" | "mxfop1a" | "op1a" => Format::MxfOp1a,
            "mxfopatom" | "opatom" | "mxfatom" | "avidmxf" => Format::MxfOpAtom,
            "mjpeg" | "motionjpeg" | "jpeg" => Format::Mjpeg,
            // `v210` is not an alias: it names a pixel layout, which a format name cannot set, so it
            // would export 8-bit `2vuy`; ask for `uncompressed` with `uncompressedPixelFormat`
            "uncompressed" | "rawvideo" | "2vuy" | "uyvy" => Format::Uncompressed,
            "png" | "pngsequence" => Format::PngSequence,
            "tif" | "tiff" | "tiffsequence" => Format::TiffSequence,
            "bmp" | "bmpsequence" => Format::BmpSequence,
            // "jpeg" alone stays Motion-JPEG (QuickTime), as it always was
            "jpg" | "jpgsequence" | "jpegsequence" => Format::JpegSequence,
            "tga" | "targa" | "tgasequence" | "targasequence" => Format::TgaSequence,
            "dpx" | "dpxsequence" => Format::DpxSequence,
            "exr" | "openexr" | "exrsequence" | "openexrsequence" => Format::ExrSequence,
            "gif" | "animatedgif" => Format::Gif,
            "wav" | "waveform" | "waveformaudio" => Format::Wav,
            "aif" | "aiff" | "aifc" => Format::Aiff,
            "aac" | "aacaudio" | "m4a" | "adts" => Format::Aac,
            "flac" | "fla" => Format::Flac,
            "mp3" | "mp3audio" | "mpeg3" | "mpeglayer3" => Format::Mp3,
            _ => return None,
        })
    }
    /// Stable id, as accepted by [`Format::from_name`] and used in serialized settings.
    pub fn id(self) -> &'static str {
        match self {
            Format::H264 => "h264",
            Format::Hevc => "hevc",
            Format::Av1 => "av1",
            Format::ProRes => "prores",
            Format::DnxHr => "dnxhr",
            Format::Apv => "apv",
            Format::Mjpeg => "mjpeg",
            Format::Uncompressed => "uncompressed",
            Format::PngSequence => "png",
            Format::TiffSequence => "tiff",
            Format::BmpSequence => "bmp",
            Format::JpegSequence => "jpg",
            Format::TgaSequence => "tga",
            Format::DpxSequence => "dpx",
            Format::ExrSequence => "exr",
            Format::Gif => "gif",
            Format::Wav => "wav",
            Format::Aiff => "aiff",
            Format::Aac => "aac",
            Format::Flac => "flac",
            Format::Mp3 => "mp3",
            Format::MxfOp1a => "mxf-op1a",
            Format::MxfOpAtom => "mxf-opatom",
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            Format::H264 | Format::Hevc | Format::Av1 => "mp4",
            Format::ProRes | Format::DnxHr | Format::Apv | Format::Mjpeg | Format::Uncompressed => "mov",
            Format::PngSequence => "png",
            Format::TiffSequence => "tif",
            Format::BmpSequence => "bmp",
            Format::JpegSequence => "jpg",
            Format::TgaSequence => "tga",
            Format::DpxSequence => "dpx",
            Format::ExrSequence => "exr",
            Format::Gif => "gif",
            Format::Wav => "wav",
            Format::Aiff => "aif",
            Format::Aac => "m4a",
            Format::Flac => "flac",
            Format::Mp3 => "mp3",
            Format::MxfOp1a | Format::MxfOpAtom => "mxf",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Format::H264 => "H.264",
            Format::Hevc => "H.265 (HEVC)",
            Format::Av1 => "AV1",
            Format::ProRes => "Apple ProRes",
            Format::DnxHr => "Avid DNxHR",
            Format::Apv => "APV",
            Format::Mjpeg => "QuickTime (Motion JPEG)",
            Format::Uncompressed => "QuickTime (Uncompressed)",
            Format::PngSequence => "PNG",
            Format::TiffSequence => "TIFF",
            Format::BmpSequence => "BMP",
            Format::JpegSequence => "JPEG",
            Format::TgaSequence => "Targa",
            Format::DpxSequence => "DPX",
            Format::ExrSequence => "OpenEXR",
            Format::Gif => "Animated GIF",
            Format::Wav => "Waveform Audio",
            Format::Aiff => "AIFF",
            Format::Aac => "AAC Audio",
            Format::Flac => "FLAC",
            Format::Mp3 => "MP3",
            Format::MxfOp1a => "MXF OP1a",
            Format::MxfOpAtom => "MXF OP-Atom",
        }
    }
    /// Numbered stills, one per frame ([`image_sequence_path`]).
    pub fn is_image_sequence(self) -> bool {
        matches!(
            self,
            Format::PngSequence
                | Format::TiffSequence
                | Format::BmpSequence
                | Format::JpegSequence
                | Format::TgaSequence
                | Format::DpxSequence
                | Format::ExrSequence
        )
    }
    /// An MXF container format.
    pub fn is_mxf(self) -> bool {
        matches!(self, Format::MxfOp1a | Format::MxfOpAtom)
    }
    /// Whether the crate carries an encoder for the format; the others need one registered at runtime
    /// ([`register_format_probe`]).
    pub fn has_builtin_encoder(self) -> bool {
        !matches!(self, Format::Hevc | Format::Av1)
    }
    /// Sound without picture: Waveform Audio, AIFF, AAC Audio, FLAC and MP3.
    pub fn is_audio_only(self) -> bool {
        matches!(self, Format::Wav | Format::Aiff | Format::Aac | Format::Flac | Format::Mp3)
    }
    /// H.264 or H.265: MPEG-4 (or QuickTime) with AAC audio, set up with the same bitrate controls.
    pub fn is_h26x(self) -> bool {
        matches!(self, Format::H264 | Format::Hevc)
    }
    /// A bitrate-controlled MPEG-4 video format with AAC audio: H.264, H.265 or AV1 (MPEG-4 only).
    pub fn is_mp4_video(self) -> bool {
        matches!(self, Format::H264 | Format::Hevc | Format::Av1)
    }
    /// Whether the file is MPEG-4 rather than QuickTime for `mux`.
    pub fn is_mp4_with(self, mux: Multiplexer) -> bool {
        self == Format::Av1 || (self.is_h26x() && mux == Multiplexer::Mp4)
    }
    pub const ALL: [Format; 23] = [
        Format::H264,
        Format::Hevc,
        Format::Av1,
        Format::ProRes,
        Format::DnxHr,
        Format::Apv,
        Format::Mjpeg,
        Format::Uncompressed,
        Format::PngSequence,
        Format::TiffSequence,
        Format::BmpSequence,
        Format::JpegSequence,
        Format::TgaSequence,
        Format::DpxSequence,
        Format::ExrSequence,
        Format::Gif,
        Format::Wav,
        Format::Aiff,
        Format::Aac,
        Format::Flac,
        Format::Mp3,
        Format::MxfOp1a,
        Format::MxfOpAtom,
    ];
}

/// Two-pass state of an H.264 export (set by the exporter, not by callers).
#[derive(Clone, Debug, Default)]
pub enum H264Pass {
    #[default]
    Single,
    First,
    Second(filmcraft_h264enc::PassStats),
}

/// Every Export-mode setting. Serialized in camelCase; every field is optional on input.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExportSettings {
    pub format: Format,
    pub path: String,
    /// Timeline range (default: In/Out if set, else the whole sequence).
    pub range: Option<TimeRange>,
    /// Output scale (1.0 = sequence frame size).
    pub scale: f32,
    pub include_audio: bool,
    /// Quality 0–100 for lossy codecs (Motion-JPEG, JPEG sequences).
    pub quality: u8,
    /// Target video bitrate (kbps) for bitrate-driven encoders.
    pub bitrate_kbps: u32,
    /// Burn the visible caption tracks into the picture (Export ▸ Captions ▸ Burn Captions Into
    /// Video).
    pub burn_captions: bool,
    /// This export is one part of a larger job (render previews): the caller owns
    /// `progress.total`, `finished` and the final status; this call only adds to `done`.
    #[serde(default)]
    pub part_of_batch: bool,
    /// Most CPU threads the export may use (0 = all of them, as before). Rendering, the software
    /// encoders and the rest of the export's parallel work run on a pool of this size; a number
    /// above what the machine has (or above the pool the export already runs in) changes nothing.
    /// The output does not depend on it. Hardware encoders and the decoders' own threads are not
    /// counted.
    #[serde(default)]
    pub max_threads: u32,
    /// ProRes flavour: `proxy`, `lt`, `standard`, `hq`, `4444` or `4444xq` (empty = HQ).
    #[serde(default)]
    pub prores_profile: String,
    /// DNxHR profile: `lb`, `sq`, `hq` or `hqx` (empty = HQ).
    #[serde(default)]
    pub dnx_profile: String,
    /// APV profile: `422-10`, `422-12`, `444-10` or `444-12` (empty = `422-10`).
    #[serde(default)]
    pub apv_profile: String,
    /// Pixel layout of uncompressed QuickTime ([`Format::Uncompressed`]); other formats ignore it.
    #[serde(default)]
    pub uncompressed_pixel_format: UncompressedPixelFormat,
    /// Video codec of the MXF formats (DNxHR unless set; the ProRes / DNxHR profile fields apply).
    #[serde(default)]
    pub mxf_video_codec: MxfVideoCodec,
    /// Encode display-referred SDR (Rec. 709, tone mapped) even when the sequence works in
    /// Rec. 2100 PQ/HLG. Otherwise H.264 and ProRes exports of an HDR sequence are encoded in the
    /// sequence's HDR space and signal it (VUI / `colr` / `mdcv` / `clli` / SEI).
    #[serde(default)]
    pub sdr: bool,
    /// Keep the alpha channel in PNG, TIFF, Targa and OpenEXR sequences and ProRes 4444 / 4444 XQ
    /// QuickTime movies (straight alpha, Premiere's "Include Alpha Channel"; OpenEXR stores it
    /// premultiplied, as the format defines). Off, every frame is flattened over black (#160).
    /// Other formats ignore it.
    #[serde(default)]
    pub alpha: bool,
    /// Compression of OpenEXR sequences (uncompressed unless set); other formats ignore it.
    #[serde(default)]
    pub exr_compression: ExrCompression,
    /// Sample type of OpenEXR sequences (half float unless set). Their frames are the
    /// compositor's float pictures, in the sequence's working space unless `sdr` is set (an HDR
    /// sequence's linear BT.2020, its primaries in the file's chromaticities); other formats
    /// ignore it.
    #[serde(default)]
    pub exr_depth: ExrDepth,
    /// Output frame size (None = Match Source: the sequence size times `scale`).
    pub frame_size: Option<(u32, u32)>,
    /// Output frame rate (None = Match Source).
    pub frame_rate: Option<FrameRate>,
    /// How the picture fills a frame of another aspect ratio.
    pub scaling: Scaling,
    /// Pixel aspect ratio (None = square pixels). Signalled in the H.264 VUI.
    pub pixel_aspect: Option<(u32, u32)>,
    pub field_order: FieldOrder,
    pub h264_profile: H264Profile,
    #[serde(default)]
    pub h264_intra_only: bool,
    /// H.264 level × 10 (41 = 4.1); None = the lowest level that fits. A level below what the
    /// stream needs is raised.
    pub h264_level: Option<u8>,
    pub bitrate_mode: BitrateMode,
    /// Constant rate factor of [`BitrateMode::Crf`], 0 (best) to 51 (smallest); 23 by default,
    /// 18 is visually near-lossless.
    #[serde(default = "default_crf")]
    pub crf: f32,
    /// May H.264 be encoded by the system's hardware encoder (VideoToolbox on macOS, NVENC on
    /// Windows)? Off unless asked for (or a Web & Social delivery preset asks): hardware output
    /// depends on the machine, so it is not byte-reproducible like the built-in encoder's
    /// (`determinism_tests`).
    #[serde(default)]
    pub hardware_encoding: HardwareEncoding,
    /// Composite the exported frames on the GPU instead of the CPU reference renderer (Export ▸
    /// GPU rendering: Auto / Off, Auto by default, also for settings saved without the field).
    /// Off = the CPU reference renderer exactly.
    #[serde(default)]
    pub gpu_rendering: GpuRendering,
    /// VBR maximum bitrate (None = 1.5 × target).
    pub max_bitrate_kbps: Option<u32>,
    /// Adaptive bitrate (the Match Source presets): bits per pixel per frame; replaces
    /// `bitrate_kbps` with `width × height × fps × bpp / 1000`.
    pub adaptive_bitrate: Option<f32>,
    /// Frames between keyframes (None = 2 seconds).
    pub keyframe_distance: Option<u32>,
    /// Render at Maximum Depth. FilmCraft always composites in 32-bit float, so this changes
    /// nothing; it is kept so presets round-trip.
    pub render_at_max_depth: bool,
    /// Use Maximum Render Quality: render at full size and scale with an area filter.
    pub max_render_quality: bool,
    pub audio: AudioSettings,
    pub multiplexer: Multiplexer,
    /// Captions ▸ Create Sidecar File: a caption file next to the output, in a format
    /// `filmcraft_captions` writes (`srt`, `vtt`, `scc`, `mcc`, `stl`, `ttml`, `dfxp`, `ass`;
    /// written by the engine).
    pub caption_sidecar: Option<String>,
    /// An MCC sidecar has a packet on every frame of the export, as SDI and frame-wrapped MXF
    /// carry them, rather than only on the frames with caption data (needs 29.97 fps output;
    /// the engine refuses it otherwise, and without an MCC `caption_sidecar`).
    #[serde(default)]
    pub caption_sidecar_every_frame: bool,
    /// Captions ▸ Embed in Output File: the first enabled caption track as CEA-608 / CEA-708
    /// closed captions in the H.264 / H.265 stream (ATSC A/53 `cc_data` SEI in every frame,
    /// [`filmcraft_captions::embed`]). H.264 and H.265 (MP4 or QuickTime) only.
    #[serde(default)]
    pub embed_captions: bool,
    pub effects: ExportEffects,
    pub metadata: ExportMetadata,
    /// Video is VR: the picture is a whole-sphere monoscopic equirectangular panorama (a 2:1
    /// frame), and an MP4 or QuickTime movie says so — Spherical Video V2 (`st3d`, `sv3d`) in its
    /// sample entry and V1 (`uuid` XML) in its track — so players and video sites show it as 360°
    /// video. Unset: on for a 360° sequence exported at 2:1 ([`Project::is_360_sequence`]).
    #[serde(default)]
    pub vr: Option<bool>,
    /// Two-pass state (set by the exporter).
    #[serde(skip)]
    pub h264_pass: H264Pass,
    /// Colour signalling chosen by [`export`] for the encoders (not set by callers).
    #[serde(skip)]
    pub signal: ColorSignal,
    /// Encode into memory and hand each finished file (path, bytes) to this sink instead of
    /// writing `path` (hosts without a filesystem: the web app offers the file as a download).
    #[serde(skip)]
    pub sink: Option<OutputSink>,
    /// An already-created primary output file. Internal callers use this to retain an exclusive
    /// reservation made while choosing an output name, rather than reopening that path later.
    /// MP4 video outputs require read and write access for fast-start finalization.
    #[serde(skip)]
    pub output_file: Option<Arc<std::fs::File>>,
}

/// Receives in-memory export output: `(path, bytes)` per finished file.
#[derive(Clone)]
pub struct OutputSink(pub Arc<dyn Fn(&str, Vec<u8>) -> std::io::Result<()> + Send + Sync>);

impl std::fmt::Debug for OutputSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OutputSink")
    }
}

/// How an audio-only export codes its samples.
enum AudioWriter {
    Pcm(pcm::PcmContainer),
    Flac(Box<filmcraft_flac::Encoder>),
}

/// An export's output file: on disk, or in memory for an [`OutputSink`].
enum Out {
    File(std::io::BufWriter<std::fs::File>),
    Mem(std::io::Cursor<Vec<u8>>),
}

impl Out {
    fn create(settings: &ExportSettings) -> Result<Out> {
        if let Some(file) = &settings.output_file {
            let file = file.try_clone().map_err(|e| ExportError::Io(e.to_string()))?;
            return Ok(Out::File(std::io::BufWriter::new(file)));
        }
        Out::create_path(settings, &settings.path)
    }

    /// An output file at `path` (OP-Atom exports write several).
    fn create_path(settings: &ExportSettings, path: &str) -> Result<Out> {
        if settings.sink.is_some() {
            return Ok(Out::Mem(std::io::Cursor::new(Vec::new())));
        }
        if path == settings.path
            && let Some(file) = &settings.output_file
        {
            let file = file.try_clone().map_err(|e| ExportError::Io(e.to_string()))?;
            return Ok(Out::File(std::io::BufWriter::new(file)));
        }
        let f = std::fs::OpenOptions::new()
            .read(settings.format.is_mp4_with(settings.multiplexer))
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .map_err(|e| ExportError::Io(format!("{path}: {e}")))?;
        Ok(Out::File(std::io::BufWriter::new(f)))
    }

    /// Flush (and hand in-memory output to the sink); returns the file size.
    fn finish(self, settings: &ExportSettings) -> Result<u64> {
        self.finish_path(settings, &settings.path)
    }

    fn finish_path(self, settings: &ExportSettings, path: &str) -> Result<u64> {
        match self {
            Out::File(mut w) => {
                w.flush().map_err(|e| ExportError::Io(e.to_string()))?;
                Ok(std::fs::metadata(path).map(|m| m.len()).unwrap_or(0))
            }
            Out::Mem(c) => write_output(settings, path, c.into_inner()),
        }
    }
}

/// Whether the path still names its reserved output handle.
pub fn path_is_file(path: &str, file: &std::fs::File) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(path), file.metadata()) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, file);
        true
    }
}

/// The time now in Unix seconds, for the creation time an export job writes
/// ([`ExportMetadata::creation_time`]); `None` when the clock reads before 1970.
pub fn unix_now() -> Option<i64> {
    let since = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_secs()).ok()
}

/// Write a finished output through its reserved handle when one exists.
fn write_output(settings: &ExportSettings, path: &str, data: Vec<u8>) -> Result<u64> {
    let n = data.len() as u64;
    match (&settings.sink, &settings.output_file) {
        (Some(sink), _) => (sink.0)(path, data),
        // the primary file was reserved and opened by the caller: write through that handle, as
        // reopening the path would follow whatever replaced the entry in the meantime
        (None, Some(file)) if path == settings.path => (|| {
            let mut f = file.try_clone()?;
            f.set_len(0)?;
            std::io::Seek::rewind(&mut f)?;
            f.write_all(&data)?;
            f.flush()?;
            if path_is_file(path, &f) {
                Ok(())
            } else {
                Err(std::io::Error::other(format!("{path} was replaced while the export was written; the export was not saved there")))
            }
        })(),
        (None, _) => std::fs::write(path, &data),
    }
    .map_err(|e| ExportError::Io(e.to_string()))?;
    Ok(n)
}

impl std::io::Read for Out {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Out::File(w) => {
                // Fast-start muxing reads media back to shift it in place. Commit buffered
                // writes before reading through the same file handle and cursor.
                w.flush()?;
                std::io::Read::read(w.get_mut(), buf)
            }
            Out::Mem(w) => std::io::Read::read(w, buf),
        }
    }
}

impl Write for Out {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Out::File(w) => w.write(buf),
            Out::Mem(w) => w.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Out::File(w) => w.flush(),
            Out::Mem(w) => w.flush(),
        }
    }
}

impl std::io::Seek for Out {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        match self {
            Out::File(w) => w.seek(pos),
            Out::Mem(w) => w.seek(pos),
        }
    }
}

/// Colour description of the encoded stream (ITU-T H.273 code points).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorSignal {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
}

impl Default for ColorSignal {
    fn default() -> Self {
        ColorSignal { primaries: 1, transfer: 1, matrix: 1 }
    }
}

impl ColorSignal {
    pub const PQ: ColorSignal = ColorSignal { primaries: 9, transfer: 16, matrix: 9 };
    pub const HLG: ColorSignal = ColorSignal { primaries: 9, transfer: 18, matrix: 9 };
    pub fn is_hdr(&self) -> bool {
        matches!(self.transfer, 16 | 18)
    }
    /// (Kr, Kb) of the matrix.
    pub fn kr_kb(&self) -> (f32, f32) {
        if self.matrix == 9 { (0.2627, 0.0593) } else { (0.2126, 0.0722) }
    }
    /// Sample-entry boxes: `colr` (nclx for MP4, nclc for MOV) plus `mdcv`/`clli` for PQ
    /// (mastering display BT.2020/D65, 1000/0.0001 cd/m²; MaxCLL/MaxFALL 0 = unknown). SDR gets
    /// its `colr` too: Apple's media stack (QuickTime Player, Final Cut Pro) reads the colour of
    /// ProRes, DNxHR and APV only from this box, not from their frame headers (#2142).
    pub fn apply_to(&self, e: &mut SampleEntry, mov: bool) {
        if let Some(v) = e.video.as_mut() {
            let (p, t, m) = (self.primaries as u16, self.transfer as u16, self.matrix as u16);
            v.color = Some(if mov {
                filmcraft_isobmff::ColorInfo::Nclc { primaries: p, transfer: t, matrix: m }
            } else {
                filmcraft_isobmff::ColorInfo::Nclx { primaries: p, transfer: t, matrix: m, full_range: false }
            });
            if let Some((md, cll)) = self.static_metadata() {
                v.mastering_display = Some(md);
                v.content_light = Some(cll);
            }
        }
    }
    /// HDR10 static metadata of a PQ signal: the mastering display (BT.2020/D65, 1000 / 0.0001 cd/m²)
    /// and (MaxCLL, MaxFALL) = (0, 0), unknown. `None` for HLG and SDR. The one definition of these
    /// values: the `mdcv` / `clli` boxes and the SEI messages of every encoder come from here.
    pub fn static_metadata(&self) -> Option<(filmcraft_isobmff::MasteringDisplay, (u16, u16))> {
        (self.transfer == 16).then(|| (filmcraft_isobmff::MasteringDisplay::bt2020(1000.0, 0.0001), (0, 0)))
    }
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            format: Format::H264,
            path: String::new(),
            range: None,
            scale: 1.0,
            include_audio: true,
            quality: 90,
            bitrate_kbps: 20_000,
            burn_captions: false,
            part_of_batch: false,
            max_threads: 0,
            prores_profile: String::new(),
            dnx_profile: String::new(),
            apv_profile: String::new(),
            uncompressed_pixel_format: UncompressedPixelFormat::default(),
            mxf_video_codec: MxfVideoCodec::default(),
            sdr: false,
            alpha: false,
            exr_compression: ExrCompression::None,
            exr_depth: ExrDepth::Half,
            frame_size: None,
            frame_rate: None,
            scaling: Scaling::default(),
            pixel_aspect: None,
            field_order: FieldOrder::Progressive,
            h264_profile: H264Profile::High,
            h264_intra_only: false,
            h264_level: None,
            bitrate_mode: BitrateMode::default(),
            crf: DEFAULT_CRF,
            hardware_encoding: HardwareEncoding::default(),
            gpu_rendering: GpuRendering::Auto,
            max_bitrate_kbps: None,
            adaptive_bitrate: None,
            keyframe_distance: None,
            render_at_max_depth: false,
            max_render_quality: false,
            audio: AudioSettings::default(),
            multiplexer: Multiplexer::Mp4,
            caption_sidecar: None,
            caption_sidecar_every_frame: false,
            embed_captions: false,
            effects: ExportEffects::default(),
            metadata: ExportMetadata::default(),
            vr: None,
            h264_pass: H264Pass::Single,
            signal: ColorSignal::default(),
            sink: None,
            output_file: None,
        }
    }
}

/// [`ExportSettings::crf`] of new settings and of settings saved before it existed.
pub const DEFAULT_CRF: f32 = 23.0;

fn default_crf() -> f32 {
    DEFAULT_CRF
}

impl ExportSettings {
    /// Reject settings the encoders cannot honour.
    pub fn validate(&self) -> Result<()> {
        if let Some(range) = self.range {
            validate_range(range)?;
        }
        if !self.scale.is_finite() || self.scale <= 0.0 {
            return Err(ExportError::Unsupported("output scale must be finite and positive".into()));
        }
        if let Some((width, height)) = self.frame_size {
            filmcraft_project::validate_frame_size(width, height).map_err(ExportError::Unsupported)?;
        }
        if let Some(rate) = self.frame_rate
            && (rate.num <= 0
                || rate.den <= 0
                || rate.as_f64() > 1000.0
                || rate.num > i64::from(u32::MAX)
                || rate.den > i64::from(u32::MAX)
                || (i128::from(filmcraft_time::TICKS_PER_SECOND) * i128::from(rate.den) / i128::from(rate.num.max(1))) > i128::from(Tick::MAX.0))
        {
            return Err(ExportError::Unsupported("output frame rate must be positive and at most 1000 fps".into()));
        }
        if self.audio.sample_rate.is_some_and(|rate| rate == 0 || rate > 384_000) {
            return Err(ExportError::Unsupported("output sample rate must be between 1 and 384000 Hz".into()));
        }
        if self.audio.float && self.audio.bits != 32 {
            return Err(ExportError::Unsupported("floating-point audio is 32-bit: set the sample size to 32".into()));
        }
        let sample_format = self.audio.sample_format();
        if (self.has_audio() || self.format.is_audio_only())
            && !matches!(self.audio_codec(), AudioCodec::Aac | AudioCodec::Mp3)
            && !self.supports_sample_format(sample_format)
        {
            let codec = if self.audio_codec() == AudioCodec::Flac { "FLAC" } else { self.format.label() };
            return Err(ExportError::Unsupported(format!("{codec} audio has no {} samples: choose 16, 24 or 32 bit", sample_format.label())));
        }
        if self.field_order != FieldOrder::Progressive && self.has_video() {
            return Err(ExportError::Unsupported(format!("{} field order: FilmCraft's encoders write progressive frames", self.field_order.label())));
        }
        if self.effects.image_overlay.enabled && self.effects.image_overlay.path.trim().is_empty() {
            return Err(ExportError::Unsupported("image overlay: no image file chosen".into()));
        }
        if self.embed_captions && !self.format.is_h26x() {
            return Err(ExportError::Unsupported(format!(
                "{}: embedded captions (CEA-608/708) need H.264 or H.265; choose a sidecar file or burn them in",
                self.format.label()
            )));
        }
        if self.format == Format::Hevc && self.bitrate_mode == BitrateMode::Vbr2Pass {
            return Err(ExportError::Unsupported("H.265 export has no two-pass mode: choose CBR or VBR, 1 pass".into()));
        }
        if self.format == Format::Av1 && self.bitrate_mode == BitrateMode::Vbr2Pass {
            return Err(ExportError::Unsupported("AV1 export has no two-pass mode: choose CBR or VBR, 1 pass".into()));
        }
        if self.bitrate_mode == BitrateMode::Crf {
            if self.format == Format::Hevc {
                return Err(ExportError::Unsupported("H.265 export has no CRF mode: choose CBR or VBR, 1 pass".into()));
            }
            if self.format == Format::Av1 {
                return Err(ExportError::Unsupported("AV1 export has no CRF mode: choose CBR or VBR, 1 pass".into()));
            }
            if !self.crf.is_finite() || !(0.0..=51.0).contains(&self.crf) {
                return Err(ExportError::Unsupported("CRF must be between 0 and 51".into()));
            }
        }
        Ok(())
    }
}

/// Shared progress/cancel state of an export job.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    pub finished: AtomicBool,
    pub status: Mutex<String>,
    pub error: Mutex<Option<String>>,
    /// What loudness normalization measured (when it ran).
    pub loudness: Mutex<Option<LoudnessReport>>,
    /// Readings of `done` over time, for [`Progress::eta`].
    pace: Mutex<pace::Pace>,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(Ordering::Relaxed).max(1);
        self.done.load(Ordering::Relaxed) as f32 / t as f32
    }

    /// The estimated time left, from the job's speed over the last 15 seconds. Each call is also a
    /// reading of that speed, so ask regularly (the UI does on every frame it draws the job).
    /// `None` until a second of readings shows progress, and once the job is done or finished.
    pub fn eta(&self) -> Option<std::time::Duration> {
        self.eta_at(web_time::Instant::now())
    }

    /// [`Progress::eta`] at a given time (tests, and hosts with a clock of their own).
    pub fn eta_at(&self, now: web_time::Instant) -> Option<std::time::Duration> {
        let (done, total) = (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed));
        let mut pace = self.pace.lock().unwrap_or_else(|e| e.into_inner());
        pace.observe(now, done);
        if self.finished.load(Ordering::Relaxed) || done >= total {
            return None;
        }
        pace.eta(total - done)
    }
    fn set_status(&self, s: impl Into<String>) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = s.into();
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub path: String,
    pub frames: u64,
    pub seconds: f64,
    pub bytes: u64,
    pub render_fps: f64,
    /// Further files written besides `path` (MXF OP-Atom audio files).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extra_files: Vec<String>,
    /// The video encoder that ran: the hardware encoder's name ("NVENC", "VideoToolbox"), or
    /// "software" for FilmCraft's own. `None` for exports without one (audio, image sequences, GIF).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    /// What the user should know about how the export ran: hardware encoding asked for, but the
    /// software encoder ran instead (and why, when the hardware encoder said).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// A packet produced by a video encoder.
pub struct EncodedPacket {
    pub data: Vec<u8>,
    pub key: bool,
    /// Duration in encoder timescale units.
    pub duration: u32,
    /// pts − dts in encoder timescale units.
    pub composition_offset: i32,
}

/// Input picture for encoders: straight sRGB RGBA8 (encoders convert to their own YUV), or the
/// encoded R'G'B' (3 floats per pixel, 0..1) in `hdr`: PQ/HLG BT.2020 for HDR exports, the sRGB curve
/// and BT.709 for SDR exports to an encoder that codes more than 8 bits. `rgba` is then empty, or
/// with alpha the whole RGBA8 picture, for its alpha.
pub struct EncoderFrame<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
    pub hdr: Option<&'a [f32]>,
    pub index: u64,
}

pub trait VideoEncoder: Send {
    /// MP4/MOV sample entry (codec config) — may only be complete after the first frame.
    fn sample_entry(&self) -> SampleEntry;
    fn timescale(&self) -> u32;
    fn encode(&mut self, frame: &EncoderFrame) -> Result<Vec<EncodedPacket>>;
    fn flush(&mut self) -> Result<Vec<EncodedPacket>>;
    /// Media start offset for an edit list (B-frame delay), in the encoder timescale.
    fn media_start(&self) -> Option<i64> {
        None
    }
    /// First-pass statistics of a two-pass encode (H.264).
    fn pass_stats(&self) -> Option<filmcraft_h264enc::PassStats> {
        None
    }
    /// Whether the encoder's input is [`rgba_to_yuv420_8`] of the picture (the hardware encoders):
    /// an export then converts each frame on its render threads, where frames are drawn in
    /// parallel, and hands the planes to [`Self::encode_yuv420`]; the encoding thread, which feeds
    /// the encoder one frame after the other, no longer converts.
    fn takes_yuv420(&self) -> bool {
        false
    }
    /// Encode a frame as [`rgba_to_yuv420_8`] converted it (`frame.rgba` is then empty); only
    /// called when [`Self::takes_yuv420`] says so. An encoder that does not take it refuses.
    fn encode_yuv420(&mut self, frame: &EncoderFrame, y: &[u8], u: &[u8], v: &[u8]) -> Result<Vec<EncodedPacket>> {
        let _ = (y, u, v);
        if frame.rgba.is_empty() {
            return Err(ExportError::Encode("internal: this encoder takes RGBA pictures, not Y'CbCr".into()));
        }
        self.encode(frame)
    }
    /// The hardware encoder doing the work ("NVENC", "VideoToolbox"), `None` for FilmCraft's own
    /// software encoders: what the export's [`Report::encoder`] names. An encoder that wraps
    /// another (captions, parallel sessions) answers for the one it wraps.
    fn hardware(&self) -> Option<&'static str> {
        None
    }
}

/// Audio encoder (AAC) plugged in by codec crates; PCM is built in.
pub trait AudioEncoder: Send {
    fn sample_entry(&self) -> SampleEntry;
    fn encode(&mut self, planar: &[Vec<f32>]) -> Result<Vec<Vec<u8>>>;
    fn flush(&mut self) -> Result<Vec<Vec<u8>>>;
    /// Encoder delay (priming) in samples.
    fn priming(&self) -> u32;
    /// Samples per access unit (1024 for AAC).
    fn frame_size(&self) -> u32;
    /// [`AudioEncoder::flush`] with each access unit's duration, for codecs whose last unit is
    /// shorter than [`AudioEncoder::frame_size`] (FLAC); by default every unit is a full frame.
    fn flush_timed(&mut self) -> Result<Vec<(Vec<u8>, u32)>> {
        let n = self.frame_size();
        Ok(self.flush()?.into_iter().map(|au| (au, n)).collect())
    }
    /// The sample entry once everything is encoded, when it differs from the first one (the FLAC
    /// STREAMINFO learns its frame sizes and MD5 at the end).
    fn final_sample_entry(&self) -> Option<SampleEntry> {
        None
    }
}

pub type EncoderFactory = fn(format: Format, width: u32, height: u32, rate: FrameRate, settings: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>>;
pub type AudioEncoderFactory = fn(format: Format, sample_rate: u32, channels: u32, settings: &ExportSettings) -> Option<Result<Box<dyn AudioEncoder>>>;

fn video_factories() -> &'static RwLock<Vec<EncoderFactory>> {
    static F: OnceLock<RwLock<Vec<EncoderFactory>>> = OnceLock::new();
    F.get_or_init(|| RwLock::new(vec![h264_factory, prores_factory, dnx_factory, apv_factory, mjpeg_factory, uncompressed_factory]))
}
fn audio_factories() -> &'static RwLock<Vec<AudioEncoderFactory>> {
    static F: OnceLock<RwLock<Vec<AudioEncoderFactory>>> = OnceLock::new();
    F.get_or_init(|| RwLock::new(vec![aac_factory]))
}

/// Hardware encoder counters (`perf.stats` `export.hardware`): pictures encoded by hardware
/// encoders, encoders created, requests a hardware encoder declined (the software encoder
/// took them), and exports encoded by several hardware sessions at once ([`EncodeSessions`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HwEncodeStats {
    pub frames: u64,
    pub sessions: u64,
    pub declined: u64,
    pub parallel: u64,
}

static HW_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static HW_SESSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static HW_DECLINED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static HW_PARALLEL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The hardware encoder counters so far.
pub fn hw_encode_stats() -> HwEncodeStats {
    use std::sync::atomic::Ordering::Relaxed;
    HwEncodeStats {
        frames: HW_FRAMES.load(Relaxed),
        sessions: HW_SESSIONS.load(Relaxed),
        declined: HW_DECLINED.load(Relaxed),
        parallel: HW_PARALLEL.load(Relaxed),
    }
}

/// An export is encoded by several hardware sessions at once.
pub fn note_hw_encode_parallel() {
    HW_PARALLEL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// How many hardware encoding sessions one export may run at once (process-wide).
///
/// Chips with two media engines (Apple's M-series Max and Ultra) encode two streams at once. A
/// hardware encoder may then cut an export into segments of whole closed GOPs, encode them by two
/// sessions side by side and join them into one stream (`filmcraft_platform::parallel_encode`):
/// about 1.6× the frames per second of one session for 4K H.264. `Auto` lets the encoder decide
/// where that helps; `One` is the single-session path as it was before; `Two` asks for two
/// wherever the encoder can (measurements and tests). The `FILMCRAFT_HW_ENCODE_SESSIONS`
/// environment variable (`one` / `1`, `auto`, `two` / `2`) sets the starting value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EncodeSessions {
    One,
    #[default]
    Auto,
    Two,
}

impl EncodeSessions {
    /// From the environment variable's value (`None`: not one of the names).
    pub fn parse(s: &str) -> Option<EncodeSessions> {
        match s.trim().to_ascii_lowercase().as_str() {
            "one" | "1" | "off" | "single" => Some(EncodeSessions::One),
            "auto" | "" => Some(EncodeSessions::Auto),
            "two" | "2" | "on" => Some(EncodeSessions::Two),
            _ => None,
        }
    }
}

/// 0: not set yet (the environment decides), then 1 + the [`EncodeSessions`] index.
static ENCODE_SESSIONS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Set [`EncodeSessions`] for the exports that start from now on.
pub fn set_hw_encode_sessions(s: EncodeSessions) {
    let v = match s {
        EncodeSessions::One => 1,
        EncodeSessions::Auto => 2,
        EncodeSessions::Two => 3,
    };
    ENCODE_SESSIONS.store(v, std::sync::atomic::Ordering::Relaxed);
}

/// The current [`EncodeSessions`]: what [`set_hw_encode_sessions`] set, else
/// `FILMCRAFT_HW_ENCODE_SESSIONS`, else `Auto`.
pub fn hw_encode_sessions() -> EncodeSessions {
    match ENCODE_SESSIONS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => EncodeSessions::One,
        3 => EncodeSessions::Two,
        2 => EncodeSessions::Auto,
        _ => {
            static FROM_ENV: OnceLock<EncodeSessions> = OnceLock::new();
            // (a value that is not one of the names is `Auto`)
            *FROM_ENV.get_or_init(|| std::env::var("FILMCRAFT_HW_ENCODE_SESSIONS").ok().and_then(|v| EncodeSessions::parse(&v)).unwrap_or_default())
        }
    }
}

/// A hardware encoder encoded a picture.
pub fn note_hw_encode_frame() {
    HW_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// A hardware encoder was created.
pub fn note_hw_encode_session() {
    HW_SESSIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// A hardware encoder declined a request (the software encoder takes it).
pub fn note_hw_encode_declined() {
    HW_DECLINED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

thread_local! {
    /// Why a hardware encoder last declined a request on this thread ([`note_hw_encode_declined_by`]).
    static HW_DECLINE: std::cell::Cell<Option<String>> = const { std::cell::Cell::new(None) };
}

/// A hardware encoder (`encoder`: "NVENC", "VideoToolbox") declined a request, and why: counted as
/// [`note_hw_encode_declined`], and kept for the export that asked (factories run on its thread), so
/// its report can say that the software encoder took over and why.
pub fn note_hw_encode_declined_by(encoder: &str, why: &str) {
    note_hw_encode_declined();
    HW_DECLINE.set(Some(format!("{encoder}: {why}")));
}

/// Take the reason [`note_hw_encode_declined_by`] kept on this thread.
pub(crate) fn take_hw_encode_decline() -> Option<String> {
    HW_DECLINE.take()
}

/// The stages of an export whose wall time [`stage_times`] adds up (`perf.stats` `export.stages`). The
/// render of one batch overlaps the encoding of the previous one (`Exporter::overlapping`), so
/// [`Stage::Render`] and [`Stage::Encode`] with its neighbours can sum to more than the export took;
/// [`Stage::Wait`] is the time left waiting for the render.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// [`Exporter::new`]: settings, pipeline, encoder and audio set-up.
    Setup,
    /// The loudness pass before the first frame (normalised audio only).
    Loudness,
    /// Rendering a batch of frames (parallel; includes decoding the sources, effects, colour).
    Render,
    /// Encoding the rendered frames, colour conversion included (serial).
    Encode,
    /// The part of [`Stage::Encode`] spent converting RGB to the encoder's YUV.
    Convert,
    /// Mixing and encoding audio and writing it to the container.
    Audio,
    /// Writing video samples to the container (and creating it).
    Mux,
    /// Flushing the encoders and finishing the file.
    Finish,
    /// Time the encoding side waited, after encoding a batch, for the next batch to finish rendering
    /// (only with overlap: large means the export is render-bound, near zero encode-bound).
    Wait,
    /// Decoding the media pictures of the batch after the next one, on a thread of its own while
    /// that one renders (only with overlap; it runs at the same time as the other stages).
    DecodeAhead,
}

const STAGES: usize = 10;

impl Stage {
    pub const ALL: [Stage; STAGES] =
        [Stage::Setup, Stage::Loudness, Stage::Render, Stage::Encode, Stage::Convert, Stage::Audio, Stage::Mux, Stage::Finish, Stage::Wait, Stage::DecodeAhead];

    /// The name in `perf.stats`.
    pub fn name(self) -> &'static str {
        match self {
            Stage::Setup => "setup",
            Stage::Loudness => "loudness",
            Stage::Render => "render",
            Stage::Encode => "encode",
            Stage::Convert => "convert",
            Stage::Audio => "audio",
            Stage::Mux => "mux",
            Stage::Finish => "finish",
            Stage::Wait => "wait",
            Stage::DecodeAhead => "decodeAhead",
        }
    }
}

static STAGE_NS: [std::sync::atomic::AtomicU64; STAGES] = [const { std::sync::atomic::AtomicU64::new(0) }; STAGES];

/// Wall time each export stage has taken so far in this process, in nanoseconds, summed over every
/// stepped export (they only grow: diff two readings to measure one export). Measuring costs two
/// clock reads per stage per batch; nothing an export does depends on it.
pub fn stage_times() -> Vec<(Stage, u64)> {
    Stage::ALL.iter().map(|s| (*s, STAGE_NS.get(*s as usize).map_or(0, |a| a.load(std::sync::atomic::Ordering::Relaxed)))).collect()
}

/// Add `d` to a stage's wall time (also for encoders outside this crate: [`Stage::Convert`]).
pub fn note_stage(stage: Stage, d: std::time::Duration) {
    if let Some(a) = STAGE_NS.get(stage as usize) {
        a.fetch_add(u64::try_from(d.as_nanos()).unwrap_or(u64::MAX), std::sync::atomic::Ordering::Relaxed);
    }
}

/// Run `f`, adding its wall time to `stage`.
pub fn timed<T>(stage: Stage, f: impl FnOnce() -> T) -> T {
    let t = web_time::Instant::now();
    let r = f();
    note_stage(stage, t.elapsed());
    r
}

/// Register a video encoder factory (tried before the built-in ones and those registered earlier).
/// Registering the same factory twice is harmless.
pub fn register_encoder(f: EncoderFactory) {
    let mut g = video_factories().write().unwrap_or_else(|e| e.into_inner());
    if !g.iter().any(|x| std::ptr::fn_addr_eq(*x, f)) {
        g.insert(0, f);
    }
}

/// Whether `f` is among the registered video encoder factories (startup diagnostics, tests).
pub fn encoder_registered(f: EncoderFactory) -> bool {
    video_factories().read().unwrap_or_else(|e| e.into_inner()).iter().any(|x| std::ptr::fn_addr_eq(*x, f))
}

/// Renders one export frame on something other than the CPU reference renderer — today the GPU
/// compositor (`filmcraft-gpu`), registered by the app or CLI at startup. `render` returns the
/// frame exactly as [`filmcraft_render::render_sequence`] would (same size, premultiplied
/// linear-light RGBA), or `None` to let the CPU render this frame (no adapter, a plan the GPU
/// cannot draw, any internal error): the CPU renderer is the reference and the fallback.
pub trait FrameRenderer: Send {
    fn render(
        &mut self,
        project: &Project,
        seq: ItemId,
        t: Tick,
        opts: filmcraft_render::RenderOptions,
        sources: &dyn SourceProvider,
    ) -> Option<filmcraft_render::Image>;

    /// The frame as [`render`](Self::render) followed by
    /// [`over_black_rgba8`](filmcraft_render::Image::over_black_rgba8) would give it: opaque 8-bit
    /// sRGB RGBA at the render size, `(width, height, pixels)`. The export asks for this instead
    /// when it needs nothing else done to the picture (SDR, no alpha, no resampling or placement,
    /// no overlay), so a renderer can hand over the final bytes without making the float frame.
    /// `None` to let the CPU render this frame.
    fn render_rgba8(
        &mut self,
        project: &Project,
        seq: ItemId,
        t: Tick,
        opts: filmcraft_render::RenderOptions,
        sources: &dyn SourceProvider,
    ) -> Option<(usize, usize, Vec<u8>)> {
        self.render(project, seq, t, opts, sources).map(|img| {
            let rgba = img.over_black_rgba8();
            let (w, h) = (img.w, img.h);
            filmcraft_frame::pool::recycle_f32(img.px);
            (w, h, rgba)
        })
    }
}

/// Builds the frame renderer for one export, or `None` when this host cannot (no adapter).
pub type FrameRendererFactory = fn() -> Option<Box<dyn FrameRenderer>>;

#[cfg(not(test))]
fn frame_renderer_factories() -> &'static RwLock<Vec<FrameRendererFactory>> {
    static F: OnceLock<RwLock<Vec<FrameRendererFactory>>> = OnceLock::new();
    F.get_or_init(|| RwLock::new(Vec::new()))
}

/// Unit tests: a registry per test thread. GPU rendering is Auto by default, so a test that
/// registers a stand-in renderer would otherwise hand it to the exports of the tests running
/// beside it (an export builds its renderers on the calling thread).
#[cfg(test)]
fn frame_renderer_factories() -> &'static RwLock<Vec<FrameRendererFactory>> {
    thread_local! {
        static F: &'static RwLock<Vec<FrameRendererFactory>> = Box::leak(Box::new(RwLock::new(Vec::new())));
    }
    F.with(|f| *f)
}

/// Register a frame-renderer factory (tried before those registered earlier). Registering the
/// same factory twice is harmless.
pub fn register_frame_renderer(f: FrameRendererFactory) {
    let mut g = frame_renderer_factories().write().unwrap_or_else(|e| e.into_inner());
    if !g.iter().any(|x| std::ptr::fn_addr_eq(*x, f)) {
        g.insert(0, f);
        // renderers built by the factories before this one are not what a new export would get
        release_idle_renderers();
    }
}

/// Whether `f` is among the registered frame-renderer factories (startup diagnostics, tests).
pub fn frame_renderer_registered(f: FrameRendererFactory) -> bool {
    frame_renderer_factories().read().unwrap_or_else(|e| e.into_inner()).iter().any(|x| std::ptr::fn_addr_eq(*x, f))
}

/// Clear the registered frame-renderer factories. Test-only: registration is a process-wide
/// startup step and tests that register their own must not see each other's.
#[cfg(test)]
pub(crate) fn reset_frame_renderers_for_tests() {
    frame_renderer_factories().write().unwrap_or_else(|e| e.into_inner()).clear();
    release_idle_renderers();
    GPU_FRAMES.store(0, Ordering::Relaxed);
    GPU_FALLBACKS.store(0, Ordering::Relaxed);
}

/// A frame renderer for pictures outside an export (a colour pass measuring a clip): the
/// registered GPU renderer where this host can build one, else `None` (the CPU renders).
pub fn frame_renderer() -> Option<Box<dyn FrameRenderer>> {
    build_frame_renderer()
}

/// Pick the first registered factory that can build a renderer for this host.
pub(crate) fn build_frame_renderer() -> Option<Box<dyn FrameRenderer>> {
    let g = frame_renderer_factories().read().unwrap_or_else(|e| e.into_inner());
    g.iter().filter_map(|f| f()).next()
}

/// The most renderers kept between exports: one export's pool.
const MAX_IDLE_RENDERERS: usize = 4;

/// Frame renderers of finished exports that are parts of a larger job, kept for the next part.
/// Building one (a GPU device, its pipelines and shaders) costs far more than a short part
/// renders: a preview segment of a cut-heavy timeline spent most of its setup on it.
#[cfg(not(test))]
fn idle_renderers() -> &'static std::sync::Mutex<Vec<Box<dyn FrameRenderer>>> {
    static I: OnceLock<std::sync::Mutex<Vec<Box<dyn FrameRenderer>>>> = OnceLock::new();
    I.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// Unit tests: kept renderers per test thread, like the factories they were built by, so a
/// stand-in renderer one test keeps is never handed to the export of the test running beside it.
#[cfg(test)]
fn idle_renderers() -> &'static std::sync::Mutex<Vec<Box<dyn FrameRenderer>>> {
    thread_local! {
        static I: &'static std::sync::Mutex<Vec<Box<dyn FrameRenderer>>> = Box::leak(Box::new(std::sync::Mutex::new(Vec::new())));
    }
    I.with(|i| *i)
}

/// A renderer for an export: one kept from an earlier part of the same job, else a new one.
pub(crate) fn take_frame_renderer() -> Option<Box<dyn FrameRenderer>> {
    let kept = idle_renderers().lock().unwrap_or_else(|e| e.into_inner()).pop();
    kept.or_else(build_frame_renderer)
}

/// Keep `renderers` (a finished part's, all working) for the next part, up to one pool's worth.
pub(crate) fn keep_idle_renderers(renderers: Vec<Box<dyn FrameRenderer>>) {
    let mut idle = idle_renderers().lock().unwrap_or_else(|e| e.into_inner());
    for r in renderers {
        if idle.len() >= MAX_IDLE_RENDERERS {
            break;
        }
        idle.push(r);
    }
}

/// Free the renderers kept between exports (their GPU devices and memory). A standalone export
/// does this when it ends, and so does a job of several parts (render previews, proxies)
/// through the engine's job wrapper; registering a frame renderer factory does it too.
pub fn release_idle_renderers() {
    let idle = std::mem::take(&mut *idle_renderers().lock().unwrap_or_else(|e| e.into_inner()));
    drop(idle);
}

/// How many renderers are kept between exports (tests).
pub fn idle_renderer_count() -> usize {
    idle_renderers().lock().unwrap_or_else(|e| e.into_inner()).len()
}

static GPU_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static GPU_FALLBACKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LOCK_WAIT_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A frame was composited by the registered GPU renderer.
pub fn note_gpu_frame() {
    GPU_FRAMES.fetch_add(1, Ordering::Relaxed);
}

/// The GPU renderer declined a frame (the CPU reference renderer took it).
pub fn note_gpu_fallback() {
    GPU_FALLBACKS.fetch_add(1, Ordering::Relaxed);
}

/// Time an export worker waited for a free GPU renderer (process-wide, for the bench).
pub(crate) fn note_lock_wait(d: std::time::Duration) {
    LOCK_WAIT_NS.fetch_add(u64::try_from(d.as_nanos()).unwrap_or(u64::MAX), Ordering::Relaxed);
}

/// Total time export workers waited for a GPU renderer since [`reset_export_lock_wait`].
pub fn export_lock_wait() -> std::time::Duration {
    std::time::Duration::from_nanos(LOCK_WAIT_NS.load(Ordering::Relaxed))
}

/// Start [`export_lock_wait`] again from zero.
pub fn reset_export_lock_wait() {
    LOCK_WAIT_NS.store(0, Ordering::Relaxed);
}

/// GPU-vs-CPU frame counters of the export renderer (per-process, like the hardware ones).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuRenderStats {
    pub frames: u64,
    pub fallbacks: u64,
}

pub fn gpu_render_stats() -> GpuRenderStats {
    GpuRenderStats { frames: GPU_FRAMES.load(Ordering::Relaxed), fallbacks: GPU_FALLBACKS.load(Ordering::Relaxed) }
}
pub fn register_audio_encoder(f: AudioEncoderFactory) {
    audio_factories().write().unwrap_or_else(|e| e.into_inner()).insert(0, f);
}

type FormatProbe = (Format, fn() -> bool);

fn format_probes() -> &'static RwLock<Vec<FormatProbe>> {
    static P: OnceLock<RwLock<Vec<FormatProbe>>> = OnceLock::new();
    P.get_or_init(|| RwLock::new(Vec::new()))
}

/// Say how to find out whether the encoder of a format without a built-in one ([`Format::has_builtin_encoder`])
/// works on this machine: `probe` runs when [`available`] asks (it should cache its answer).
/// Registering the same probe twice is harmless.
pub fn register_format_probe(format: Format, probe: fn() -> bool) {
    let mut g = format_probes().write().unwrap_or_else(|e| e.into_inner());
    if !g.iter().any(|(f, p)| *f == format && std::ptr::fn_addr_eq(*p, probe)) {
        g.push((format, probe));
    }
}

fn hdr_probes() -> &'static RwLock<Vec<FormatProbe>> {
    static P: OnceLock<RwLock<Vec<FormatProbe>>> = OnceLock::new();
    P.get_or_init(|| RwLock::new(Vec::new()))
}

/// Say how to find out whether the registered encoder of `format` can write HDR (PQ / HLG) on this
/// machine: `probe` runs when [`hdr_available`] asks (it should cache its answer). Only H.265 needs
/// one: its encoders are hardware-only and not all of them take 10-bit pictures, so an HDR sequence
/// exports as tone-mapped SDR unless a probe says otherwise. Registering the same probe twice is harmless.
pub fn register_hdr_probe(format: Format, probe: fn() -> bool) {
    let mut g = hdr_probes().write().unwrap_or_else(|e| e.into_inner());
    if !g.iter().any(|(f, p)| *f == format && std::ptr::fn_addr_eq(*p, probe)) {
        g.push((format, probe));
    }
}

/// Whether a registered probe says the encoder of `format` writes HDR here (false without one).
pub fn hdr_available(format: Format) -> bool {
    // the probes run outside the lock: one may take a while
    let probes: Vec<fn() -> bool> = hdr_probes().read().unwrap_or_else(|e| e.into_inner()).iter().filter(|(f, _)| *f == format).map(|(_, p)| *p).collect();
    probes.into_iter().any(|p| p())
}

/// Whether a format can currently be exported: it has a built-in encoder, or a registered probe
/// says its encoder works here.
pub fn available(format: Format) -> bool {
    if !Format::ALL.contains(&format) {
        return false;
    }
    format.has_builtin_encoder() || format_probes().read().unwrap_or_else(|e| e.into_inner()).iter().any(|(f, probe)| *f == format && probe())
}

struct MjpegEncoder {
    w: u16,
    h: u16,
    quality: u8,
    rate: FrameRate,
}

impl VideoEncoder for MjpegEncoder {
    fn sample_entry(&self) -> SampleEntry {
        SampleEntry::jpeg(self.w, self.h)
    }
    fn timescale(&self) -> u32 {
        self.rate.num as u32
    }
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        let rgb: Vec<u8> = f.rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        let mut out = Vec::new();
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, self.quality);
        enc.encode(&rgb, f.width, f.height, image::ExtendedColorType::Rgb8).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(vec![EncodedPacket { data: out, key: true, duration: self.rate.den as u32, composition_offset: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }
}

fn mjpeg_factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    (format == Format::Mjpeg).then(|| Ok(Box::new(MjpegEncoder { w: w as u16, h: h as u16, quality: s.quality.clamp(1, 100), rate }) as Box<dyn VideoEncoder>))
}

/// Uncompressed QuickTime encoder: straight RGBA8 to the chosen pixel layout, one sample per
/// picture. Nothing is compressed, so every sample is a keyframe and the file is as large as the
/// picture and its rate say ([`UncompressedPixelFormat::frame_bytes`]). An HDR sequence arrives
/// tone-mapped here, like Motion-JPEG's: this format does not signal HDR.
struct UncompressedEncoder {
    layout: UncompressedPixelFormat,
    w: u32,
    h: u32,
    rate: FrameRate,
    /// `v210`'s 10-bit 4:2:2 planes, kept between frames.
    y: Vec<u16>,
    cb: Vec<u16>,
    cr: Vec<u16>,
}

impl VideoEncoder for UncompressedEncoder {
    fn sample_entry(&self) -> SampleEntry {
        let fourcc = filmcraft_isobmff::FourCc(self.layout.fourcc());
        let mut e = SampleEntry::uncompressed(fourcc, u16::try_from(self.w).unwrap_or(u16::MAX), u16::try_from(self.h).unwrap_or(u16::MAX));
        // Uncompressed video carries no colour description of its own: the `colr` box is the only
        // place a decoder learns it. The 4:2:2 layouts are BT.709 limited-range Y'CbCr; RGB holds
        // the render's sRGB bytes as they are (ITU-T H.273 (09/2023), tables 2-4: transfer 13 is
        // the sRGB curve, matrix 0 is RGB).
        let (transfer, matrix, full_range) = if self.layout == UncompressedPixelFormat::Rgb24 { (13, 0, true) } else { (1, 1, false) };
        if let Some(v) = e.video.as_mut() {
            v.color = Some(filmcraft_isobmff::ColorInfo::Nclx { primaries: 1, transfer, matrix, full_range });
        }
        e
    }
    fn timescale(&self) -> u32 {
        u32::try_from(self.rate.num).unwrap_or(u32::MAX)
    }
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        if (f.width, f.height) != (self.w, self.h) {
            return Err(ExportError::Encode(format!("a {}x{} picture for a {}x{} uncompressed movie", f.width, f.height, self.w, self.h)));
        }
        let (w, h) = (f.width as usize, f.height as usize);
        if !covers(f.rgba.len(), w, h, 4) {
            return Err(ExportError::Encode(format!("a {w}x{h} picture needs w*h*4 bytes")));
        }
        let layout = self.layout;
        let mut data = Vec::new();
        timed(Stage::Convert, || match layout {
            UncompressedPixelFormat::Uyvy8 => rgba_to_uyvy8(f.rgba, w, h, &mut data),
            UncompressedPixelFormat::Rgb24 => rgba_to_rgb24(f.rgba, w, h, &mut data),
            UncompressedPixelFormat::V210 => {
                self.y.resize(w * h, 0);
                self.cb.resize(w.div_ceil(2) * h, 0);
                self.cr.resize(w.div_ceil(2) * h, 0);
                // the shared 4:2:2 10-bit conversion, used by the ProRes, DNxHR and APV encoders too
                rgba_to_yuv422_10(f.rgba, w, h, &mut self.y, &mut self.cb, &mut self.cr);
                yuv422_10_to_v210(&self.y, &self.cb, &self.cr, w, h, &mut data);
            }
        });
        let duration = u32::try_from(self.rate.den).unwrap_or(1);
        Ok(vec![EncodedPacket { data, key: true, duration, composition_offset: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }
}

fn uncompressed_factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    (format == Format::Uncompressed).then(|| {
        if w == 0 || h == 0 || w > u32::from(u16::MAX) || h > u32::from(u16::MAX) {
            return Err(ExportError::Unsupported(format!("uncompressed QuickTime: a {w}x{h} frame does not fit a sample entry")));
        }
        Ok(Box::new(UncompressedEncoder { layout: s.uncompressed_pixel_format, w, h, rate, y: Vec::new(), cb: Vec::new(), cr: Vec::new() })
            as Box<dyn VideoEncoder>)
    })
}

/// BT.709 limited-range 8-bit 4:2:2 (`U Y0 V Y1`, QuickTime `2vuy`) from straight RGBA8, rows
/// tight. The last pair of an odd width pairs the last pixel with itself; rows past what `rgba`
/// holds stay black. On the encoding thread, not the pool: the encode side of an overlapping
/// export owns this thread while the pool renders the next batch (`job.rs`), and a 1080p picture
/// converts in a couple of milliseconds against the megabytes it writes.
pub fn rgba_to_uyvy8(rgba: &[u8], w: usize, h: usize, out: &mut Vec<u8>) {
    let cw = w.div_ceil(2);
    out.clear();
    // black: Cb and Cr 128, Y 16
    out.extend(std::iter::repeat_n([128u8, 16, 128, 16], cw.saturating_mul(h)).flatten());
    if w == 0 {
        return;
    }
    let row_bytes = w.saturating_mul(4);
    for (row, dst) in out.chunks_mut(cw * 4).enumerate() {
        let Some(src) = rgba.get(row * row_bytes..(row + 1) * row_bytes) else { break };
        let rgb = |x: usize| match src.get(x * 4..x * 4 + 3) {
            Some(p) => (f32::from(p[0]) / 255.0, f32::from(p[1]) / 255.0, f32::from(p[2]) / 255.0),
            None => (0.0, 0.0, 0.0),
        };
        for (cx, q) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (a, b) = (cx * 2, (cx * 2 + 1).min(w - 1));
            let (r0, g0, b0) = rgb(a);
            let (r1, g1, b1) = rgb(b);
            let (y0, y1) = (0.2126 * r0 + 0.7152 * g0 + 0.0722 * b0, 0.2126 * r1 + 0.7152 * g1 + 0.0722 * b1);
            let u = ((b0 - y0) + (b1 - y1)) * 0.5 / 1.8556;
            let v = ((r0 - y0) + (r1 - y1)) * 0.5 / 1.5748;
            q[0] = (128.0 + 224.0 * u).round().clamp(1.0, 254.0) as u8;
            q[1] = (16.0 + 219.0 * y0).round().clamp(1.0, 254.0) as u8;
            q[2] = (128.0 + 224.0 * v).round().clamp(1.0, 254.0) as u8;
            q[3] = (16.0 + 219.0 * y1).round().clamp(1.0, 254.0) as u8;
        }
    }
}

/// Straight 24-bit RGB from straight RGBA8 (the alpha channel is dropped), rows tight; pixels past
/// what `rgba` holds are black.
pub fn rgba_to_rgb24(rgba: &[u8], w: usize, h: usize, out: &mut Vec<u8>) {
    let n = w.saturating_mul(h);
    out.clear();
    out.reserve(n.saturating_mul(3));
    for p in rgba.as_chunks::<4>().0.iter().take(n) {
        out.extend_from_slice(&p[..3]);
    }
    out.resize(n.saturating_mul(3), 0);
}

/// Pack 10-bit 4:2:2 planes into `v210`: six pixels (three chroma pairs) to a 16-byte group in four
/// little-endian words (`Cb0 Y0 Cr0 | Y1 Cb1 Y2 | Cr1 Y3 Cb2 | Y4 Cr2 Y5`), every row padded to a
/// multiple of 48 pixels (`v210` never stores a row shorter than that). Each row reads its own span
/// of every plane, so pixels past the picture's width and the row's padding are zero, never the
/// next row's samples (upstream FilmCraft ebe4b76f0: a first version repeated row 0 all the way
/// down).
pub fn yuv422_10_to_v210(y: &[u16], cb: &[u16], cr: &[u16], w: usize, h: usize, out: &mut Vec<u8>) {
    let packed = w.div_ceil(48) * 48 / 6 * 16;
    out.clear();
    out.resize(packed.saturating_mul(h), 0);
    if packed == 0 {
        return;
    }
    let cw = w.div_ceil(2);
    let at = |plane: &[u16], i: usize| u32::from(plane.get(i).copied().unwrap_or(0)) & 0x3FF;
    let word = |a: u32, b: u32, e: u32| a | (b << 10) | (e << 20);
    for (row, dst) in out.chunks_mut(packed).enumerate() {
        let y = y.get(row * w..(row + 1) * w).unwrap_or_default();
        let cb = cb.get(row * cw..(row + 1) * cw).unwrap_or_default();
        let cr = cr.get(row * cw..(row + 1) * cw).unwrap_or_default();
        for (g, d) in dst.as_chunks_mut::<16>().0.iter_mut().enumerate() {
            let (x, c) = (g * 6, g * 3);
            let words = [
                word(at(cb, c), at(y, x), at(cr, c)),
                word(at(y, x + 1), at(cb, c + 1), at(y, x + 2)),
                word(at(cr, c + 1), at(y, x + 3), at(cb, c + 2)),
                word(at(y, x + 4), at(cr, c + 2), at(y, x + 5)),
            ];
            for (k, v) in words.iter().enumerate() {
                d[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
    }
}

/// AAC-LC (our encoder), 320 kbps stereo by default.
struct AacEncoder {
    enc: filmcraft_aac::Encoder,
    rate: u32,
    channels: u32,
}

impl AudioEncoder for AacEncoder {
    fn sample_entry(&self) -> SampleEntry {
        SampleEntry::aac(self.enc.audio_specific_config(), self.channels, self.rate)
    }
    fn encode(&mut self, planar: &[Vec<f32>]) -> Result<Vec<Vec<u8>>> {
        let refs: Vec<&[f32]> = if planar.len() == 6 {
            // ours: L, R, C, LFE, Ls, Rs → AAC channel configuration 6: C, L, R, Ls, Rs, LFE
            [2usize, 0, 1, 4, 5, 3].iter().map(|&c| planar[c].as_slice()).collect()
        } else {
            planar.iter().map(Vec::as_slice).collect()
        };
        Ok(self.enc.encode(&refs))
    }
    fn flush(&mut self) -> Result<Vec<Vec<u8>>> {
        Ok(self.enc.flush())
    }
    fn priming(&self) -> u32 {
        self.enc.priming_samples()
    }
    fn frame_size(&self) -> u32 {
        1024
    }
}

/// The speaker layout of `channels` exported channels as a WAV channel mask: 5.1 is L R C LFE Ls Rs
/// with back surrounds, as the WAV export declares (`0x3F`); other counts (mono, stereo) take
/// FLAC's own channel assignment.
fn flac_speaker_mask(channels: u16) -> u32 {
    match channels {
        6 => 0x3F,
        n => u8::try_from(n).map_or(0, filmcraft_flac::assumed_channel_mask),
    }
}

/// FLAC (our encoder) in MP4 / QuickTime: one frame of 4096 samples per access unit.
pub(crate) struct FlacAudio {
    enc: filmcraft_flac::Encoder,
    format: SampleFormat,
    /// Samples of the frame `flush` returns (shorter than a full block).
    tail: u32,
}

impl FlacAudio {
    pub(crate) fn new(sample_rate: u32, channels: u32, s: &ExportSettings) -> Result<Self> {
        let format = s.audio.sample_format();
        let ch = u8::try_from(channels).map_err(|_| ExportError::Unsupported("FLAC: too many audio channels".into()))?;
        let mut cfg = filmcraft_flac::EncoderConfig::new(sample_rate, ch, format.bits() as u8);
        cfg.level = s.audio.flac_level.min(8);
        let enc = filmcraft_flac::Encoder::new(cfg).map_err(|e| ExportError::Unsupported(format!("FLAC: {e}")))?;
        Ok(FlacAudio { enc, format, tail: 0 })
    }
}

impl AudioEncoder for FlacAudio {
    fn sample_entry(&self) -> SampleEntry {
        SampleEntry::flac(&self.enc.streaminfo())
    }
    fn encode(&mut self, planar: &[Vec<f32>]) -> Result<Vec<Vec<u8>>> {
        let ints: Vec<Vec<i32>> = planar.iter().map(|c| c.iter().map(|&s| self.format.quantise(s)).collect()).collect();
        let refs: Vec<&[i32]> = ints.iter().map(Vec::as_slice).collect();
        self.enc.encode_frames(&refs).map_err(|e| ExportError::Encode(format!("FLAC: {e}")))
    }
    fn flush(&mut self) -> Result<Vec<Vec<u8>>> {
        Ok(self.flush_timed()?.into_iter().map(|(au, _)| au).collect())
    }
    fn flush_timed(&mut self) -> Result<Vec<(Vec<u8>, u32)>> {
        self.tail = self.enc.pending_samples() as u32;
        let last = self.enc.finish();
        Ok(if last.is_empty() { Vec::new() } else { vec![(last, self.tail)] })
    }
    fn priming(&self) -> u32 {
        0
    }
    fn frame_size(&self) -> u32 {
        4096
    }
    fn final_sample_entry(&self) -> Option<SampleEntry> {
        Some(SampleEntry::flac(&self.enc.streaminfo()))
    }
}

/// The AAC bit rate an export writes for a setting of `kbps` (all channels together): 32 to 512
/// kbit/s, at least [`aac_floor_per_channel`] per channel, and at most what a frame can hold.
fn aac_bitrate(sample_rate: u32, channels: u32, kbps: u32) -> u32 {
    let channels = u64::from(channels.max(1));
    // AAC caps a frame at 6144 bits per channel (ISO/IEC 14496-3 §4.5.3.2): 6 bits per sample, so
    // 264.6 kbps for stereo at 22.05 kHz; a higher setting is capped instead of refused
    let max = (6 * u64::from(sample_rate) * channels).min(u64::from(u32::MAX));
    let floor = u64::from(aac_floor_per_channel(sample_rate)) * channels;
    let bps = u64::from(kbps.clamp(32, 512)) * 1000;
    u32::try_from(bps.max(floor).min(max)).unwrap_or(u32::MAX)
}

/// The lowest AAC bit rate an export uses, per channel: 6 kbit/s, and a quarter of the sample
/// rate (256 bits a frame). The encoder accepts less, but then has too few bits for anything but
/// silence: 32 kbit/s for 5.1 at 48 kHz, or for stereo at 96 kHz, wrote a silent track.
fn aac_floor_per_channel(sample_rate: u32) -> u32 {
    (sample_rate / 4).max(6000)
}

fn aac_factory(_format: Format, sample_rate: u32, channels: u32, s: &ExportSettings) -> Option<Result<Box<dyn AudioEncoder>>> {
    let bps = aac_bitrate(sample_rate, channels, s.audio.bitrate_kbps);
    Some(
        filmcraft_aac::Encoder::new(filmcraft_aac::EncoderConfig::cbr(sample_rate, channels as usize, bps))
            .map(|enc| Box::new(AacEncoder { enc, rate: sample_rate, channels }) as Box<dyn AudioEncoder>)
            .map_err(|e| ExportError::Encode(e.to_string())),
    )
}

/// ProRes 422 encoder (HQ unless the settings pick another flavour): encoded floats (sRGB/709 for
/// SDR, the signal's for HDR) → 10-bit limited-range 4:2:2.
struct ProResEncoder {
    enc: filmcraft_prores::Encoder,
    profile: filmcraft_prores::Profile,
    /// Code the frames' alpha channel (4444 profiles with Include Alpha Channel).
    alpha: bool,
    w: u32,
    h: u32,
    rate: FrameRate,
    signal: ColorSignal,
}

impl VideoEncoder for ProResEncoder {
    fn sample_entry(&self) -> SampleEntry {
        let mut e = SampleEntry::prores(filmcraft_isobmff::FourCc(self.profile.fourcc()), self.w as u16, self.h as u16);
        self.signal.apply_to(&mut e, true);
        e
    }
    fn timescale(&self) -> u32 {
        self.rate.num as u32
    }
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        let chroma = self.profile.chroma();
        let (w, h) = (f.width as usize, f.height as usize);
        if f.hdr.is_some_and(|rgb| !covers(rgb.len(), w, h, 3)) {
            return Err(ExportError::Encode(format!("a {w}x{h} picture needs w*h*3 floats")));
        }
        let mut fr = filmcraft_prores::Frame::new(f.width, f.height, chroma, 10, self.alpha);
        timed(Stage::Convert, || match (chroma, f.hdr) {
            (filmcraft_prores::ChromaFormat::Yuv444, hdr) => {
                let (kr, kb) = if hdr.is_some() { self.signal.kr_kb() } else { (0.2126, 0.0722) };
                to_yuv444_10(f.rgba, hdr, w, h, kr, kb, &mut fr.y, &mut fr.cb, &mut fr.cr, fr.alpha.as_deref_mut())
            }
            (_, Some(rgb)) => {
                let (kr, kb) = self.signal.kr_kb();
                rgbf_to_yuv422_10(rgb, w, h, kr, kb, &mut fr.y, &mut fr.cb, &mut fr.cr)
            }
            (_, None) => rgba_to_yuv422_10(f.rgba, w, h, &mut fr.y, &mut fr.cb, &mut fr.cr),
        });
        let data = self.enc.encode(&fr).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(vec![EncodedPacket { data, key: true, duration: self.rate.den as u32, composition_offset: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }
}

/// Limited-range 10-bit 4:4:4 with matrix (Kr, Kb) from straight RGBA8, or from encoded R'G'B'
/// floats (3 per pixel) when `hdr` is given. `alpha` (full range, 0 = transparent) takes the
/// RGBA8 alpha; it is opaque where `rgba` holds none (HDR frames, which carry no RGBA8).
#[allow(clippy::too_many_arguments)]
pub fn to_yuv444_10(
    rgba: &[u8],
    hdr: Option<&[f32]>,
    w: usize,
    h: usize,
    kr: f32,
    kb: f32,
    y: &mut [u16],
    cb: &mut [u16],
    cr: &mut [u16],
    alpha: Option<&mut [u16]>,
) {
    let (w, n) = (w.max(1), w.saturating_mul(h));
    let kg = 1.0 - kr - kb;
    let (sb, sr) = (2.0 * (1.0 - kb), 2.0 * (1.0 - kr));
    let rgb_at = |i: usize| -> [f32; 3] {
        match hdr {
            Some(f) => f.get(i * 3..i * 3 + 3).map_or([0.0; 3], |p| [p[0], p[1], p[2]]),
            None => rgba.get(i * 4..i * 4 + 3).map_or([0.0; 3], |p| [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0]),
        }
    };
    y.par_chunks_mut(w).zip(cb.par_chunks_mut(w).zip(cr.par_chunks_mut(w))).enumerate().for_each(|(row, (yr, (cbr, crr)))| {
        for (x, (yv, (cbv, crv))) in yr.iter_mut().zip(cbr.iter_mut().zip(crr.iter_mut())).enumerate() {
            let [r, g, b] = rgb_at(row * w + x);
            let yy = kr * r + kg * g + kb * b;
            *yv = (64.0 + 876.0 * yy).round().clamp(4.0, 1019.0) as u16;
            *cbv = (512.0 + 896.0 * (b - yy) / sb).round().clamp(4.0, 1019.0) as u16;
            *crv = (512.0 + 896.0 * (r - yy) / sr).round().clamp(4.0, 1019.0) as u16;
        }
    });
    if let Some(a) = alpha {
        for (i, dst) in a.iter_mut().enumerate().take(n) {
            *dst = rgba.get(i * 4 + 3).map_or(1023, |&v| ((v as u32 * 1023 + 127) / 255) as u16);
        }
    }
}

/// BT.709 limited-range 10-bit 4:2:2 from straight RGBA8 (chroma averaged horizontally).
pub fn rgba_to_yuv422_10(rgba: &[u8], w: usize, h: usize, y: &mut [u16], cb: &mut [u16], cr: &mut [u16]) {
    let cw = w.div_ceil(2);
    debug_assert!(y.len() >= w * h && rgba.len() >= w * h * 4);
    y.par_chunks_mut(w).zip(cb.par_chunks_mut(cw).zip(cr.par_chunks_mut(cw))).enumerate().for_each(|(row, (yr, (cbr, crr)))| {
        let src = &rgba[row * w * 4..(row + 1) * w * 4];
        let mut us = vec![0f32; w];
        let mut vs = vec![0f32; w];
        for x in 0..w {
            let (r, g, b) = (src[x * 4] as f32 / 255.0, src[x * 4 + 1] as f32 / 255.0, src[x * 4 + 2] as f32 / 255.0);
            let yy = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            yr[x] = (64.0 + 876.0 * yy).round().clamp(4.0, 1019.0) as u16;
            us[x] = (b - yy) / 1.8556;
            vs[x] = (r - yy) / 1.5748;
        }
        for cx in 0..cw {
            let a = cx * 2;
            let b2 = (a + 1).min(w - 1);
            let u = (us[a] + us[b2]) * 0.5;
            let v = (vs[a] + vs[b2]) * 0.5;
            cbr[cx] = (512.0 + 896.0 * u).round().clamp(4.0, 1019.0) as u16;
            crr[cx] = (512.0 + 896.0 * v).round().clamp(4.0, 1019.0) as u16;
        }
    });
}

/// The ProRes profile named by [`ExportSettings::prores_profile`].
pub fn prores_profile(name: &str) -> filmcraft_prores::Profile {
    use filmcraft_prores::Profile;
    match name.to_ascii_lowercase().as_str() {
        "proxy" => Profile::Proxy,
        "lt" => Profile::Lt,
        "standard" | "422" => Profile::Standard,
        "4444" => Profile::P4444,
        "4444xq" | "4444 xq" | "4444-xq" | "xq" => Profile::P4444Xq,
        _ => Profile::Hq,
    }
}

/// Limited-range 10-bit 4:2:2 from encoded R'G'B' floats with matrix (Kr, Kb).
#[allow(clippy::too_many_arguments)]
pub fn rgbf_to_yuv422_10(rgb: &[f32], w: usize, h: usize, kr: f32, kb: f32, y: &mut [u16], cb: &mut [u16], cr: &mut [u16]) {
    let cw = w.div_ceil(2);
    debug_assert!(rgb.len() >= w * h * 3 && y.len() >= w * h);
    let kg = 1.0 - kr - kb;
    let (sb, sr) = (2.0 * (1.0 - kb), 2.0 * (1.0 - kr));
    y.par_chunks_mut(w).zip(cb.par_chunks_mut(cw).zip(cr.par_chunks_mut(cw))).enumerate().for_each(|(row, (yr, (cbr, crr)))| {
        let src = &rgb[row * w * 3..(row + 1) * w * 3];
        let mut us = vec![0f32; w];
        let mut vs = vec![0f32; w];
        for x in 0..w {
            let (r, g, b) = (src[x * 3], src[x * 3 + 1], src[x * 3 + 2]);
            let yy = kr * r + kg * g + kb * b;
            yr[x] = (64.0 + 876.0 * yy).round().clamp(4.0, 1019.0) as u16;
            us[x] = (b - yy) / sb;
            vs[x] = (r - yy) / sr;
        }
        for cx in 0..cw {
            let a = cx * 2;
            let b2 = (a + 1).min(w - 1);
            cbr[cx] = (512.0 + 896.0 * (us[a] + us[b2]) * 0.5).round().clamp(4.0, 1019.0) as u16;
            crr[cx] = (512.0 + 896.0 * (vs[a] + vs[b2]) * 0.5).round().clamp(4.0, 1019.0) as u16;
        }
    });
}

fn prores_factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    (format == Format::ProRes).then(|| {
        let profile = prores_profile(&s.prores_profile);
        let mut cfg = filmcraft_prores::EncoderConfig::new(profile, w, h);
        if s.signal.is_hdr() {
            cfg.color = filmcraft_prores::ColorInfo { primaries: s.signal.primaries, transfer: s.signal.transfer, matrix: s.signal.matrix };
        }
        let alpha = s.keeps_alpha();
        cfg.encode_alpha = alpha;
        let enc = filmcraft_prores::Encoder::with_config(cfg);
        Ok(Box::new(ProResEncoder { enc, profile, alpha, w, h, rate, signal: s.signal }) as Box<dyn VideoEncoder>)
    })
}

/// The DNxHR profile named by [`ExportSettings::dnx_profile`].
pub fn dnx_profile(name: &str) -> filmcraft_dnx::Profile {
    use filmcraft_dnx::Profile;
    match name.to_ascii_lowercase().as_str() {
        "lb" => Profile::Lb,
        "sq" => Profile::Sq,
        "hqx" => Profile::Hqx,
        _ => Profile::Hq,
    }
}

/// DNxHR encoder (RGBA8 or encoded floats → BT.709 / BT.2020 limited-range 4:2:2; 8-bit for
/// LB/SQ/HQ, 10-bit for HQX, which gets floats for SDR too: [`ExportSettings::encodes_above_8_bit`]).
struct DnxEncoder {
    enc: filmcraft_dnx::Encoder,
    w: u32,
    h: u32,
    rate: FrameRate,
    signal: ColorSignal,
}

impl VideoEncoder for DnxEncoder {
    fn sample_entry(&self) -> SampleEntry {
        let mut e = SampleEntry::dnx(filmcraft_isobmff::FourCc(*b"AVdh"), self.w as u16, self.h as u16);
        self.signal.apply_to(&mut e, true);
        e
    }
    fn timescale(&self) -> u32 {
        self.rate.num as u32
    }
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        if f.hdr.is_some_and(|rgb| !covers(rgb.len(), f.width as usize, f.height as usize, 3)) {
            return Err(ExportError::Encode(format!("a {}x{} picture needs w*h*3 floats", f.width, f.height)));
        }
        let mut fr = filmcraft_dnx::Frame::new(f.width, f.height, filmcraft_dnx::ChromaFormat::Yuv422, 10, false);
        match f.hdr {
            Some(rgb) => {
                let (kr, kb) = self.signal.kr_kb();
                rgbf_to_yuv422_10(rgb, f.width as usize, f.height as usize, kr, kb, &mut fr.y, &mut fr.cb, &mut fr.cr)
            }
            None => rgba_to_yuv422_10(f.rgba, f.width as usize, f.height as usize, &mut fr.y, &mut fr.cb, &mut fr.cr),
        }
        // the encoder rescales 10-bit input to its coded depth
        let data = self.enc.encode(&fr).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(vec![EncodedPacket { data, key: true, duration: self.rate.den as u32, composition_offset: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }
}

fn dnx_factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    (format == Format::DnxHr).then(|| {
        let mut cfg = filmcraft_dnx::EncoderConfig::new(dnx_profile(&s.dnx_profile), w, h);
        if s.signal.primaries == 9 {
            cfg.color_volume = filmcraft_dnx::ColorVolume::Bt2020Ncl;
        }
        let enc = filmcraft_dnx::Encoder::with_config(cfg).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(Box::new(DnxEncoder { enc, w, h, rate, signal: s.signal }) as Box<dyn VideoEncoder>)
    })
}

/// The APV profile named by [`ExportSettings::apv_profile`].
pub fn apv_profile(name: &str) -> filmcraft_apv::Profile {
    use filmcraft_apv::Profile;
    match name.to_ascii_lowercase().replace([' ', '_'], "-").trim_start_matches("apv-").trim_start_matches("apv") {
        "422-12" | "42212" => Profile::P422_12,
        "444-10" | "44410" => Profile::P444_10,
        "444-12" | "44412" => Profile::P444_12,
        "4444-10" | "444410" => Profile::P4444_10,
        "4444-12" | "444412" => Profile::P4444_12,
        "400-10" | "40010" => Profile::P400_10,
        _ => Profile::P422_10,
    }
}

/// APV encoder (RFC 9924: 10/12-bit 4:2:2 or 4:4:4 intra).
struct ApvEncoder {
    enc: filmcraft_apv::Encoder,
    chroma: filmcraft_apv::ChromaFormat,
    w: u32,
    h: u32,
    rate: FrameRate,
    signal: ColorSignal,
    /// Scratch chroma planes for the 4:0:0 luma conversion, reused across frames.
    cb422: Vec<u16>,
    cr422: Vec<u16>,
}

/// Whether a source of `len` values holds a non-empty `w` x `h` picture of `per_px` values per pixel.
fn covers(len: usize, w: usize, h: usize, per_px: usize) -> bool {
    w > 0 && h > 0 && w.checked_mul(h).and_then(|n| n.checked_mul(per_px)).is_some_and(|n| len >= n)
}

impl VideoEncoder for ApvEncoder {
    fn sample_entry(&self) -> SampleEntry {
        let apvc = filmcraft_isobmff::ApvConfig::parse(&self.enc.decoder_config_record()).unwrap_or_default();
        let mut e = SampleEntry::apv(apvc, self.w as u16, self.h as u16);
        self.signal.apply_to(&mut e, true);
        e
    }
    fn timescale(&self) -> u32 {
        self.rate.num as u32
    }
    /// Converts `f` into the profile's planes (4:4:4 at full chroma resolution, 4:2:2, or 4:0:0
    /// luma only), BT.709 for SDR and the signal's matrix for HDR, and codes one access unit.
    /// A picture buffer shorter than `width` x `height` is an error.
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        use filmcraft_apv::ChromaFormat as Cf;
        let (w, h) = (f.width as usize, f.height as usize);
        let short = |what: &str, got: usize| ExportError::Encode(format!("a {w}x{h} picture needs {what}, got {got}"));
        match f.hdr {
            Some(rgb) if !covers(rgb.len(), w, h, 3) => return Err(short("w*h*3 floats", rgb.len())),
            None if !covers(f.rgba.len(), w, h, 4) => return Err(short("w*h*4 bytes", f.rgba.len())),
            _ => {}
        }
        let mut fr = filmcraft_apv::Frame::new(f.width, f.height, self.chroma, 10, self.chroma == Cf::Yuv4444);
        let (kr, kb) = if f.hdr.is_some() { self.signal.kr_kb() } else { (0.2126, 0.0722) };
        let chroma = self.chroma;
        let (cb422, cr422) = (&mut self.cb422, &mut self.cr422);
        timed(Stage::Convert, || match chroma {
            // full-resolution chroma (BT.709 for SDR, the signal's matrix for HDR, as ProRes 4444 does)
            Cf::Yuv444 | Cf::Yuv4444 => to_yuv444_10(f.rgba, f.hdr, w, h, kr, kb, &mut fr.y, &mut fr.cb, &mut fr.cr, fr.alpha.as_deref_mut()),
            Cf::Yuv422 => match f.hdr {
                Some(rgb) => rgbf_to_yuv422_10(rgb, w, h, kr, kb, &mut fr.y, &mut fr.cb, &mut fr.cr),
                None => rgba_to_yuv422_10(f.rgba, w, h, &mut fr.y, &mut fr.cb, &mut fr.cr),
            },
            Cf::Monochrome => {
                // the 4:2:2 converters want chroma planes; only the luma is coded
                let n = w.div_ceil(2).saturating_mul(h);
                cb422.resize(n, 0);
                cr422.resize(n, 0);
                match f.hdr {
                    Some(rgb) => rgbf_to_yuv422_10(rgb, w, h, kr, kb, &mut fr.y, cb422, cr422),
                    None => rgba_to_yuv422_10(f.rgba, w, h, &mut fr.y, cb422, cr422),
                }
            }
        });
        let data = self.enc.encode_raw_au(&fr).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(vec![EncodedPacket { data, key: true, duration: self.rate.den as u32, composition_offset: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }
}

fn apv_factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    (format == Format::Apv).then(|| {
        let profile = apv_profile(&s.apv_profile);
        let mut cfg = filmcraft_apv::EncoderConfig::new(profile, w, h);
        if s.signal.is_hdr() {
            cfg.color = filmcraft_apv::ColorInfo { primaries: s.signal.primaries, transfer: s.signal.transfer, matrix: s.signal.matrix, full_range: false };
        }
        let chroma = cfg.chroma;
        let enc = filmcraft_apv::Encoder::with_config(cfg).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(Box::new(ApvEncoder { enc, chroma, w, h, rate, signal: s.signal, cb422: Vec::new(), cr422: Vec::new() }) as Box<dyn VideoEncoder>)
    })
}

/// H.264 High (our encoder): sRGB/709 RGBA8 → 8-bit limited-range BT.709 4:2:0, VBR at the
/// requested bitrate, length-prefixed samples with the `avcC` in the sample entry.
struct H264Encoder {
    enc: filmcraft_h264enc::Encoder,
    w: u32,
    h: u32,
    rate: FrameRate,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    signal: ColorSignal,
    y16: Vec<u16>,
    u16: Vec<u16>,
    v16: Vec<u16>,
    /// Pictures given to the encoder.
    pictures: u64,
}

impl H264Encoder {
    fn packets(&self, ps: Vec<filmcraft_h264enc::Packet>) -> Vec<EncodedPacket> {
        ps.into_iter()
            .map(|p| EncodedPacket { data: p.data, key: p.keyframe, duration: self.rate.den as u32, composition_offset: (p.pts - p.dts) as i32 })
            .collect()
    }
}

impl VideoEncoder for H264Encoder {
    fn sample_entry(&self) -> SampleEntry {
        let cfg = filmcraft_isobmff::AvcConfig::parse(&self.enc.avcc()).unwrap_or_else(|_| {
            let (sps, pps) = self.enc.sps_pps();
            filmcraft_isobmff::AvcConfig::new(vec![sps], vec![pps], 4)
        });
        let mut e = SampleEntry::avc(cfg, self.w as u16, self.h as u16);
        self.signal.apply_to(&mut e, false);
        e
    }
    fn timescale(&self) -> u32 {
        self.rate.num as u32
    }
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        self.pictures += 1;
        if self.enc.config().bit_depth > 8 {
            let (enc, y, u, v) = (&self.enc, &mut self.y16, &mut self.u16, &mut self.v16);
            enc.install(|| match f.hdr {
                Some(rgb) => {
                    let (kr, kb) = self.signal.kr_kb();
                    rgbf_to_yuv420_10(rgb, f.width as usize, f.height as usize, kr, kb, y, u, v)
                }
                None => rgba_to_yuv420_10(f.rgba, f.width as usize, f.height as usize, y, u, v),
            })?;
            let frame = filmcraft_h264enc::YuvFrame16 {
                y: &self.y16,
                u: &self.u16,
                v: &self.v16,
                y_stride: f.width as usize,
                uv_stride: (f.width as usize).div_ceil(2),
            };
            let ps = self.enc.encode16(&frame, f.index as i64 * self.rate.den).map_err(|e| ExportError::Encode(e.to_string()))?;
            return Ok(self.packets(ps));
        }
        timed(Stage::Convert, || match f.hdr {
            Some(rgb) => {
                let (kr, kb) = self.signal.kr_kb();
                rgbf_to_yuv420_8(rgb, f.width as usize, f.height as usize, kr, kb, &mut self.y, &mut self.u, &mut self.v)
            }
            None => rgba_to_yuv420_8(f.rgba, f.width as usize, f.height as usize, &mut self.y, &mut self.u, &mut self.v),
        });
        let cw = (f.width as usize).div_ceil(2);
        let frame = filmcraft_h264enc::YuvFrame { y: &self.y, u: &self.u, v: &self.v, y_stride: f.width as usize, uv_stride: cw };
        let ps = self.enc.try_encode(&frame, f.index as i64 * self.rate.den).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(self.packets(ps))
    }
    /// An SDR picture comes converted from the render threads, which are idle while a batch is
    /// encoded, with the same [`rgba_to_yuv420_8`] [`Self::encode`] runs, so the file is the same
    /// and the encoding thread only encodes (upstream ef4a5f83, on AutoCut's render-side planes).
    /// HDR pictures still come as RGB to [`Self::encode`].
    fn takes_yuv420(&self) -> bool {
        true
    }
    fn encode_yuv420(&mut self, f: &EncoderFrame, y: &[u8], u: &[u8], v: &[u8]) -> Result<Vec<EncodedPacket>> {
        self.pictures += 1;
        let cw = (f.width as usize).div_ceil(2);
        let frame = filmcraft_h264enc::YuvFrame { y, u, v, y_stride: f.width as usize, uv_stride: cw };
        let ps = self.enc.try_encode(&frame, f.index as i64 * self.rate.den).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(self.packets(ps))
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        let ps = self.enc.flush();
        Ok(self.packets(ps))
    }
    fn media_start(&self) -> Option<i64> {
        // With B-frames the first DTS is one frame before the first PTS. A stream of one picture has
        // nothing to reorder: the encoder gives it equal timestamps, and an offset would skip it. The
        // file is opened after the first pictures come out of the encoder, or after the last one of a
        // shorter export.
        (self.enc.delay() > 0 && self.pictures > 1).then_some(self.rate.den)
    }
    fn pass_stats(&self) -> Option<filmcraft_h264enc::PassStats> {
        self.enc.pass_stats()
    }
}

/// BT.709 limited-range 8-bit 4:2:0 from straight RGBA8 (2×2 chroma average).
///
/// The hardware encoders' input, converted for every exported frame on the encoding side (at 4K,
/// with a hardware encoder, the largest cost the encoding side has): each row goes through plain
/// loops over arrays — code values to floats, then luma and the two chroma terms, then the chroma
/// sums — which the compiler runs four lanes at a time, with the arithmetic and the order of the
/// sums of one pixel after the other; the buffers are one set per worker. The result is the same
/// to the bit (`settings_tests::yuv420_conversion_keeps_its_bits`). A picture smaller than
/// `w`×`h` says converts as black where it lacks data.
pub fn rgba_to_yuv420_8(rgba: &[u8], w: usize, h: usize, y: &mut Vec<u8>, u: &mut Vec<u8>, v: &mut Vec<u8>) {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    y.resize(w * h, 0);
    u.resize(cw * ch, 0);
    v.resize(cw * ch, 0);
    if w == 0 || h == 0 {
        return;
    }
    // per worker: the chroma sums of a pair of rows, and a row's normalised R, G, B and chroma
    // terms (each step a plain loop over arrays, which the compiler runs four lanes at a time;
    // the arithmetic and the order of the sums are those of one pixel after the other)
    let bufs = || (vec![0f32; cw], vec![0f32; cw], [vec![0f32; w], vec![0f32; w], vec![0f32; w]], vec![0f32; w], vec![0f32; w]);
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each_init(
        bufs,
        |(us, vs, rgb, tu, tv), (cy, (yr, (ur, vr)))| {
            us.fill(0.0);
            vs.fill(0.0);
            let rows = yr.len() / w;
            for (dy, out) in yr.chunks_exact_mut(w).enumerate() {
                let row = cy * 2 + dy;
                let src = rgba.get(row * w * 4..(row + 1) * w * 4).unwrap_or(&[]);
                let px = src.as_chunks::<4>().0;
                let [rs, gs, bs] = rgb;
                // code value / 255, and black where the picture lacks data
                let have = px.len().min(w);
                for (((p, r), g), b) in px.iter().zip(rs.iter_mut()).zip(gs.iter_mut()).zip(bs.iter_mut()) {
                    (*r, *g, *b) = (f32::from(p[0]) / 255.0, f32::from(p[1]) / 255.0, f32::from(p[2]) / 255.0);
                }
                for c in [&mut *rs, &mut *gs, &mut *bs] {
                    c.get_mut(have..).into_iter().flatten().for_each(|v| *v = 0.0);
                }
                for (((((o, &r), &g), &b), cu), cv) in out.iter_mut().zip(rs.iter()).zip(gs.iter()).zip(bs.iter()).zip(tu.iter_mut()).zip(tv.iter_mut()) {
                    let yy = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    *o = (16.0 + 219.0 * yy).round().clamp(1.0, 254.0) as u8;
                    *cu = (b - yy) / 1.8556;
                    *cv = (r - yy) / 1.5748;
                }
                // each chroma sample sums its pixels left to right, a row at a time
                let ((pu, lu), (pv, lv)) = (tu.as_chunks::<2>(), tv.as_chunks::<2>());
                for (((su, sv), a), b) in us.iter_mut().zip(vs.iter_mut()).zip(pu).zip(pv) {
                    *su += a[0];
                    *su += a[1];
                    *sv += b[0];
                    *sv += b[1];
                }
                // an odd width's last column
                if let (Some(su), Some(sv), Some(a), Some(b)) = (us.get_mut(pu.len()), vs.get_mut(pv.len()), lu.first(), lv.first()) {
                    *su += *a;
                    *sv += *b;
                }
            }
            // samples summed per chroma sample: the rows of the pair, times one or two columns
            let last_single = w % 2 == 1;
            for (cx, (uo, vo)) in ur.iter_mut().zip(vr.iter_mut()).enumerate() {
                let cols = if last_single && cx + 1 == cw { 1 } else { 2 };
                let cnt = (rows * cols) as f32;
                let (su, sv) = (us.get(cx).copied().unwrap_or(0.0), vs.get(cx).copied().unwrap_or(0.0));
                *uo = (128.0 + 224.0 * su / cnt).round().clamp(1.0, 254.0) as u8;
                *vo = (128.0 + 224.0 * sv / cnt).round().clamp(1.0, 254.0) as u8;
            }
        },
    );
}

/// BT.709 limited-range 10-bit 4:2:0 (code values 0..1023) from straight RGBA8, for High 10: the
/// matrix and the 2×2 chroma average keep their precision instead of rounding to 8 bits (Y = 64 +
/// 876·Y', C = 512 + 896·C, codes clamped to 4..1019 like [`rgbf_to_yuv420_10`]). The planes are
/// resized to `w * h` and `ceil(w / 2) * ceil(h / 2)`; an `rgba` slice of the wrong length, a zero
/// size or a size whose arithmetic overflows is an error.
pub fn rgba_to_yuv420_10(rgba: &[u8], w: usize, h: usize, y: &mut Vec<u16>, u: &mut Vec<u16>, v: &mut Vec<u16>) -> Result<()> {
    let bad = || ExportError::Encode(format!("a {w}x{h} picture needs w*h*4 bytes, got {}", rgba.len()));
    let px = w.checked_mul(h).ok_or_else(bad)?;
    if w == 0 || h == 0 || px.checked_mul(4) != Some(rgba.len()) {
        return Err(bad());
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    y.clear();
    y.resize(px, 0);
    u.clear();
    u.resize(cw * ch, 0);
    v.clear();
    v.resize(cw * ch, 0);
    let code = |x: f32| x.round().clamp(4.0, 1019.0) as u16;
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each(|(cy, (yr, (ur, vr)))| {
        let mut us = vec![0f32; cw];
        let mut vs = vec![0f32; cw];
        let mut cnt = vec![0f32; cw];
        for (dy, yrow) in yr.chunks_exact_mut(w).enumerate() {
            let row = cy * 2 + dy;
            let Some(src) = rgba.get(row * w * 4..(row + 1) * w * 4) else { continue };
            for (x, (&[r, g, b, _], yo)) in src.as_chunks::<4>().0.iter().zip(yrow.iter_mut()).enumerate() {
                let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
                let yy = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                *yo = code(64.0 + 876.0 * yy);
                if let (Some(a), Some(c), Some(n)) = (us.get_mut(x / 2), vs.get_mut(x / 2), cnt.get_mut(x / 2)) {
                    *a += (b - yy) / 1.8556;
                    *c += (r - yy) / 1.5748;
                    *n += 1.0;
                }
            }
        }
        for (cx, (uo, vo)) in ur.iter_mut().zip(vr.iter_mut()).enumerate() {
            let n = cnt.get(cx).copied().unwrap_or(1.0).max(1.0);
            *uo = code(512.0 + 896.0 * us.get(cx).copied().unwrap_or(0.0) / n);
            *vo = code(512.0 + 896.0 * vs.get(cx).copied().unwrap_or(0.0) / n);
        }
    });
    Ok(())
}

/// Limited-range 8-bit 4:2:0 from encoded R'G'B' floats with matrix (Kr, Kb).
#[allow(clippy::too_many_arguments)]
pub fn rgbf_to_yuv420_8(rgb: &[f32], w: usize, h: usize, kr: f32, kb: f32, y: &mut Vec<u8>, u: &mut Vec<u8>, v: &mut Vec<u8>) {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let kg = 1.0 - kr - kb;
    let (sb, sr) = (2.0 * (1.0 - kb), 2.0 * (1.0 - kr));
    y.resize(w * h, 0);
    u.resize(cw * ch, 0);
    v.resize(cw * ch, 0);
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each(|(cy, (yr, (ur, vr)))| {
        let rows = yr.len() / w;
        let mut us = vec![0f32; cw];
        let mut vs = vec![0f32; cw];
        let mut cnt = vec![0f32; cw];
        for dy in 0..rows {
            let row = cy * 2 + dy;
            let src = &rgb[row * w * 3..(row + 1) * w * 3];
            for x in 0..w {
                let (r, g, b) = (src[x * 3], src[x * 3 + 1], src[x * 3 + 2]);
                let yy = kr * r + kg * g + kb * b;
                yr[dy * w + x] = (16.0 + 219.0 * yy).round().clamp(1.0, 254.0) as u8;
                us[x / 2] += (b - yy) / sb;
                vs[x / 2] += (r - yy) / sr;
                cnt[x / 2] += 1.0;
            }
        }
        for cx in 0..cw {
            ur[cx] = (128.0 + 224.0 * us[cx] / cnt[cx]).round().clamp(1.0, 254.0) as u8;
            vr[cx] = (128.0 + 224.0 * vs[cx] / cnt[cx]).round().clamp(1.0, 254.0) as u8;
        }
    });
}

/// Limited-range 10-bit 4:2:0 (code values 0..1023, not MSB-aligned) from encoded R'G'B' floats with
/// matrix (Kr, Kb): Y = 64 + 876·Y', C = 512 + 896·C, chroma averaged over each 2x2 block (one pixel
/// or pair at an odd edge). `rgb` is 3 floats per pixel; NaN counts as 0, infinities and
/// out-of-range values clamp to 0..1 first, and codes clamp to 4..1019 like [`rgbf_to_yuv422_10`]
/// (so black is 64, peak white 940 and the chroma of any colour stays within 64..960).
/// The planes are resized to `w * h` and `ceil(w / 2) * ceil(h / 2)`. A `rgb` slice of the wrong
/// length, a zero size or a size whose arithmetic overflows is an error.
#[allow(clippy::too_many_arguments)]
pub fn rgbf_to_yuv420_10(rgb: &[f32], w: usize, h: usize, kr: f32, kb: f32, y: &mut Vec<u16>, u: &mut Vec<u16>, v: &mut Vec<u16>) -> Result<()> {
    let bad = || ExportError::Encode(format!("a {w}x{h} HDR picture needs w*h*3 floats, got {}", rgb.len()));
    let px = w.checked_mul(h).ok_or_else(bad)?;
    if w == 0 || h == 0 || px.checked_mul(3) != Some(rgb.len()) {
        return Err(bad());
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let kg = 1.0 - kr - kb;
    let (sb, sr) = (2.0 * (1.0 - kb), 2.0 * (1.0 - kr));
    y.clear();
    y.resize(px, 0);
    u.clear();
    u.resize(cw * ch, 0);
    v.clear();
    v.resize(cw * ch, 0);
    let unit = |x: f32| if x.is_nan() { 0.0 } else { x.clamp(0.0, 1.0) };
    let code = |x: f32| x.round().clamp(4.0, 1019.0) as u16;
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each(|(cy, (yr, (ur, vr)))| {
        let rows = yr.len() / w;
        let mut us = vec![0f32; cw];
        let mut vs = vec![0f32; cw];
        let mut cnt = vec![0f32; cw];
        for (dy, yrow) in yr.chunks_exact_mut(w).enumerate().take(rows) {
            let row = cy * 2 + dy;
            let Some(src) = rgb.get(row * w * 3..(row + 1) * w * 3) else { continue };
            for (x, (&[r, g, b], yo)) in src.as_chunks::<3>().0.iter().zip(yrow.iter_mut()).enumerate() {
                let (r, g, b) = (unit(r), unit(g), unit(b));
                let yy = kr * r + kg * g + kb * b;
                *yo = code(64.0 + 876.0 * yy);
                if let (Some(a), Some(c), Some(n)) = (us.get_mut(x / 2), vs.get_mut(x / 2), cnt.get_mut(x / 2)) {
                    *a += (b - yy) / sb;
                    *c += (r - yy) / sr;
                    *n += 1.0;
                }
            }
        }
        for (cx, (uo, vo)) in ur.iter_mut().zip(vr.iter_mut()).enumerate() {
            let n = cnt.get(cx).copied().unwrap_or(1.0).max(1.0);
            *uo = code(512.0 + 896.0 * us.get(cx).copied().unwrap_or(0.0) / n);
            *vo = code(512.0 + 896.0 * vs.get(cx).copied().unwrap_or(0.0) / n);
        }
    });
    Ok(())
}

/// The most slices a picture may have. Hardware H.264 decoders reached through FFmpeg's DXVA2 and
/// D3D11VA paths keep at most 32 slices per picture and drop the rest, which shows as a green or
/// rainbow band at the bottom of the frame.
pub(crate) const H264_MAX_SLICES: usize = 32;

/// Slices per H.264 picture: one per four macroblock rows, at most [`H264_MAX_SLICES`]. The
/// encoder's default follows the core count, which would make the stream (and every decoded
/// picture) depend on the machine; this is what it picks on a machine with enough cores. From
/// 2048 lines up the cap leaves fewer slices, so less slice-level parallelism.
pub(crate) fn h264_slices(height: u32) -> usize {
    (height.div_ceil(16) as usize).div_ceil(4).clamp(1, H264_MAX_SLICES)
}

fn h264_factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    if format != Format::H264 {
        return None;
    }
    let mut cfg = filmcraft_h264enc::EncoderConfig::new(w, h, rate.num as u32, rate.den as u32);
    // MXF carries the Annex B byte stream (ST 381-3) with in-band parameter sets
    cfg.format = if s.format.is_mxf() { filmcraft_h264enc::PacketFormat::AnnexB } else { filmcraft_h264enc::PacketFormat::LengthPrefixed };
    cfg.aud = s.format.is_mxf();
    cfg.keyint = s.keyframe_distance.filter(|k| *k > 0).unwrap_or_else(|| (rate.num as f64 / rate.den as f64 * 2.0).round().max(1.0) as u32);
    cfg.slices = h264_slices(h);
    // Respect the export pool cap even though the encoder owns its worker pool.
    cfg.threads = rayon::current_num_threads().clamp(1, 256);
    let kbps = s.bitrate_kbps.max(100);
    let max = s.max_bitrate_kbps.filter(|m| *m >= kbps).unwrap_or_else(|| (u64::from(kbps) * 3 / 2).min(u64::from(u32::MAX)) as u32);
    cfg.rate = match s.bitrate_mode {
        BitrateMode::Cbr => filmcraft_h264enc::RateControl::Cbr { kbps },
        // the encoder clamps to 0..=51; a NaN from a hand-edited preset becomes the default
        BitrateMode::Crf => filmcraft_h264enc::RateControl::Crf(if s.crf.is_finite() { s.crf } else { DEFAULT_CRF }),
        _ => filmcraft_h264enc::RateControl::Vbr { target_kbps: kbps, max_kbps: max },
    };
    cfg.pass = match &s.h264_pass {
        H264Pass::Single => filmcraft_h264enc::Pass::Single,
        H264Pass::First => filmcraft_h264enc::Pass::First,
        H264Pass::Second(st) => filmcraft_h264enc::Pass::Second(st.clone()),
    };
    cfg.profile = match s.h264_profile {
        H264Profile::Baseline => filmcraft_h264enc::Profile::Baseline,
        H264Profile::Main => filmcraft_h264enc::Profile::Main,
        H264Profile::High => filmcraft_h264enc::Profile::High,
        H264Profile::High10 => filmcraft_h264enc::Profile::High10,
    };
    cfg.bit_depth = s.h264_profile.bit_depth();
    cfg.intra_only = s.h264_intra_only;
    cfg.level = s.h264_level;
    if let Some((n, d)) = s.pixel_aspect {
        cfg.sar = (n.clamp(1, 65535) as u16, d.clamp(1, 65535) as u16);
    }
    if s.signal.is_hdr() {
        cfg.color = filmcraft_h264enc::ColorConfig { primaries: s.signal.primaries, transfer: s.signal.transfer, matrix: s.signal.matrix, full_range: false };
        if let Some((md, cll)) = s.signal.static_metadata() {
            let mut b = [0u8; 24];
            b.copy_from_slice(&md.to_bytes());
            cfg.mastering_display = Some(b);
            cfg.content_light = Some(cll);
        }
    }
    Some(
        filmcraft_h264enc::Encoder::new(cfg)
            .map(|enc| {
                Box::new(H264Encoder {
                    enc,
                    w,
                    h,
                    rate,
                    y: Vec::new(),
                    u: Vec::new(),
                    v: Vec::new(),
                    y16: Vec::new(),
                    u16: Vec::new(),
                    v16: Vec::new(),
                    signal: s.signal,
                    pictures: 0,
                }) as Box<dyn VideoEncoder>
            })
            .map_err(|e| ExportError::Encode(e.to_string())),
    )
}

/// The range to export (settings → In/Out → whole sequence).
pub fn export_range(project: &Project, seq: ItemId, settings: &ExportSettings) -> Result<TimeRange> {
    let q = project.sequence(seq).ok_or(ExportError::NoSequence)?;
    q.check_bounds().map_err(ExportError::Unsupported)?;
    if let Some(r) = settings.range {
        validate_range(r)?;
        return Ok(r);
    }
    let fd = q.settings.frame_rate.frame_duration();
    let a = q.mark_in.unwrap_or(Tick::ZERO);
    let minimum_end = a.0.checked_add(fd.0).ok_or_else(|| ExportError::Unsupported("export In point overflows the time range".into()))?;
    let b = match q.mark_out {
        Some(out) => out.0.checked_add(fd.0).ok_or_else(|| ExportError::Unsupported("export Out point overflows the time range".into()))?,
        // captions past the last clip don't add black frames
        None => q.export_end(a).0,
    };
    let duration = b.max(minimum_end).checked_sub(a.0).ok_or_else(|| ExportError::Unsupported("export range duration overflows".into()))?;
    let range = TimeRange::new(a, Tick(duration));
    validate_range(range)?;
    Ok(range)
}

/// Validate input time before frame/sample conversion or any `TimeRange::end` arithmetic.
pub fn validate_range(range: TimeRange) -> Result<()> {
    if range.start.0 < 0 || range.duration.0 <= 0 || range.start.0.checked_add(range.duration.0).is_none_or(|end| end > Tick::MAX.0) {
        return Err(ExportError::Unsupported("export range must start at or after zero, have positive duration and end within supported time bounds".into()));
    }
    Ok(())
}

/// Output frames `[f0, f1)` of `range` at `rate` (frame `f` is at `rate.tick_of(f)`), of a sequence
/// at `seq_rate`. The first is the one `range` starts in. At another rate than the sequence's that
/// frame can fall on a sequence frame before the range, the last one of the shot before an In point
/// on a cut: the export then starts with the frame after it, if the range has one.
pub fn frame_span(rate: FrameRate, seq_rate: FrameRate, range: TimeRange) -> (i64, i64) {
    let f0 = rate.frame_at(range.start);
    let f1 = rate.frame_at(range.end() - Tick(1)) + 1;
    let early = seq_rate.frame_at(rate.tick_of(f0)) < seq_rate.frame_at(range.start);
    let f0 = if early && f0 + 1 < f1 { f0 + 1 } else { f0 };
    (f0, f1.max(f0))
}

/// The part of the sequence the sound of a picture export covers (EXP-2): from the start of its
/// first frame `f0` ([`frame_span`]) to the end of the range. Sound from `range.start` itself would
/// be out of step with the picture by up to a frame when the range does not start on a frame of the
/// output `rate`.
pub(crate) fn sound_span(rate: FrameRate, f0: i64, range: TimeRange) -> TimeRange {
    // (min then max: `clamp` would panic on a negative end, which `export_range` refuses anyway)
    let start = rate.tick_of(f0).min(range.end()).max(Tick::ZERO);
    TimeRange::new(start, Tick(range.end().0.saturating_sub(start.0)))
}

/// The delay of the `i`th GIF frame (from the start of the export) in centiseconds, the unit GIF
/// stores. Each frame runs from its rounded start time to the next frame's, so the delays add up
/// to the exact duration (24 fps: 4, 4, 5, 4, 4, 4 cs …) instead of every frame truncating
/// 4.17 cs to 4 cs and the animation playing 4 % fast (#854).
fn gif_delay_cs(rate: FrameRate, i: i64) -> u16 {
    let num = i128::from(rate.num.max(1));
    let den = i128::from(rate.den.max(0));
    // start of frame `k` in centiseconds, rounded half up
    let at = |k: i64| i128::from(k.max(0)).saturating_mul(200).saturating_mul(den).saturating_add(num) / num.saturating_mul(2);
    let cs = at(i.saturating_add(1)).saturating_sub(at(i));
    u16::try_from(cs.clamp(0, i128::from(u16::MAX))).unwrap_or(u16::MAX)
}

/// An in-memory writer that stays reachable after the encoder that owns a clone is dropped.
#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Encode straight sRGB RGBA8 pixels as a PNG file (thumbnails, previews).
pub fn encode_png(rgba: Vec<u8>, w: u32, h: u32) -> Result<Vec<u8>> {
    encode_still(Format::PngSequence, rgba, w, h, true)
}

/// Encode one still of an image sequence (also Export Frame). `alpha` keeps the alpha channel in
/// PNG, TIFF, Targa and OpenEXR, which are otherwise written as RGB.
/// JPEG uses the default export quality ([`encode_still_with_quality`] picks another).
pub fn encode_still(format: Format, rgba: Vec<u8>, w: u32, h: u32, alpha: bool) -> Result<Vec<u8>> {
    encode_still_with_quality(format, rgba, w, h, alpha, ExportSettings::default().quality)
}

/// [`encode_still`] with the JPEG quality (1–100; ignored by the lossless formats).
pub fn encode_still_with_quality(format: Format, rgba: Vec<u8>, w: u32, h: u32, alpha: bool, quality: u8) -> Result<Vec<u8>> {
    encode_still_with(format, rgba, w, h, alpha, quality, ExrCompression::None)
}

/// [`encode_still_with_quality`] with the OpenEXR compression (ignored by the other formats).
pub fn encode_still_with(format: Format, rgba: Vec<u8>, w: u32, h: u32, alpha: bool, quality: u8, exr: ExrCompression) -> Result<Vec<u8>> {
    let enc = |e: image::ImageError| ExportError::Encode(e.to_string());
    let mut out = std::io::Cursor::new(Vec::new());
    match format {
        Format::JpegSequence => {
            let rgb = raster::rgb(&rgba, w, h)?;
            image::ImageEncoder::write_image(
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100)),
                &rgb,
                w,
                h,
                image::ExtendedColorType::Rgb8,
            )
            .map_err(enc)?
        }
        Format::TgaSequence => return raster::tga(&rgba, w, h, alpha),
        Format::DpxSequence => return raster::dpx(&rgba, w, h),
        Format::ExrSequence => return raster::exr(&rgba, w, h, alpha, exr),
        Format::PngSequence if alpha => {
            image::ImageEncoder::write_image(image::codecs::png::PngEncoder::new(&mut out), &rgba, w, h, image::ExtendedColorType::Rgba8).map_err(enc)?
        }
        Format::PngSequence => {
            let rgb = raster::rgb(&rgba, w, h)?;
            image::ImageEncoder::write_image(image::codecs::png::PngEncoder::new(&mut out), &rgb, w, h, image::ExtendedColorType::Rgb8).map_err(enc)?
        }
        Format::TiffSequence | Format::BmpSequence => {
            let img = image::RgbaImage::from_raw(w, h, rgba).ok_or_else(|| ExportError::Encode("frame size".into()))?;
            let f = if format == Format::TiffSequence { image::ImageFormat::Tiff } else { image::ImageFormat::Bmp };
            if alpha && format == Format::TiffSequence {
                img.write_to(&mut out, f).map_err(enc)?
            } else {
                image::DynamicImage::ImageRgba8(img).to_rgb8().write_to(&mut out, f).map_err(enc)?
            }
        }
        _ => return Err(ExportError::Unsupported(format!("{} is not an image sequence", format.label()))),
    }
    Ok(out.into_inner())
}

/// A pool of `max_threads` threads to run an export on, or `None` when it should run where it is:
/// no cap (0), a cap that is not below the pool the caller is in already, or no threads to spare
/// (the browser). Called from a background job's thread, its threads are the job's too
/// ([`on_own_threads`]).
fn capped_pool(max_threads: u32) -> Option<rayon::ThreadPool> {
    let cap = max_threads as usize;
    if cap == 0 || cap >= rayon::current_num_threads() || cfg!(target_arch = "wasm32") {
        return None;
    }
    let background = background::on_background_thread();
    rayon::ThreadPoolBuilder::new()
        .num_threads(cap)
        .thread_name(|i| format!("filmcraft-export-{i}"))
        .start_handler(move |_| {
            if background {
                background::enter_background_thread();
            }
        })
        .build()
        .ok()
}

/// Run an export (blocking; call from a worker thread). With `settings.max_threads` set it runs on
/// a pool of that many threads, so its rendering and software encoding use at most that many cores.
/// `export` renders on the rayon pool it is called in (the determinism tests run it on pools of any
/// size and get the same file); background jobs call it through [`on_own_threads`].
pub fn export(project: &Arc<Project>, seq: ItemId, settings: &ExportSettings, sources: &dyn SourceProvider, progress: &Progress) -> Result<Report> {
    match capped_pool(settings.max_threads) {
        Some(pool) => pool.install(|| export_here(project, seq, settings, sources, progress)),
        None => export_here(project, seq, settings, sources, progress),
    }
}

/// [`export`] on the threads it is called from.
fn export_here(project: &Arc<Project>, seq: ItemId, settings: &ExportSettings, sources: &dyn SourceProvider, progress: &Progress) -> Result<Report> {
    settings.validate()?;
    if stepped(settings.format) {
        let mut ex = Exporter::new(project.clone(), seq, settings, progress)?;
        loop {
            match ex.step(sources, progress)? {
                Step::Progress => {}
                Step::Done(r) => return Ok(r),
                // only asynchronous (web) sources defer; a blocking export cannot wait for them
                Step::Pending => return Err(ExportError::Io("media data is still loading; run the export as a stepped job".into())),
            }
        }
    }
    let t0 = web_time::Instant::now();
    let range = export_range(project, seq, settings)?;
    let cancelled = || progress.cancel.load(Ordering::Relaxed);
    let batch = rayon::current_num_threads().clamp(2, 16) as i64;
    let (bytes, nframes) = match settings.format {
        Format::Aac => aac_out::export(project, seq, settings, range, sources, progress)?,
        Format::Mp3 => mp3_out::export(project, seq, settings, range, sources, progress)?,
        Format::Wav | Format::Aiff | Format::Flac => {
            let mut a = audio_out::AudioOut::new(project.clone(), seq, settings, range)?;
            let (ch, sr, fmt) = (a.channels as u16, a.sr, settings.audio.sample_format());
            let frames = a.remaining();
            // the sizes are known up front: refuse an AIFF that cannot hold them before measuring
            let mut writer = match settings.format {
                Format::Flac => {
                    let mut cfg = filmcraft_flac::EncoderConfig::new(sr, ch as u8, fmt.bits() as u8);
                    cfg.level = settings.audio.flac_level.min(8);
                    AudioWriter::Flac(Box::new(filmcraft_flac::Encoder::new(cfg).map_err(|e| ExportError::Unsupported(format!("FLAC: {e}")))?))
                }
                Format::Wav => AudioWriter::Pcm(pcm::PcmContainer::Wav),
                _ => AudioWriter::Pcm(pcm::PcmContainer::Aiff),
            };
            let head = match &writer {
                AudioWriter::Pcm(c) => pcm::header(*c, ch, sr, fmt, frames).map_err(ExportError::Unsupported)?,
                AudioWriter::Flac(enc) => {
                    // decoders read 5.1 FLAC as side surrounds: record the layout the WAV export declares
                    let comment = filmcraft_flac::channel_mask_comment(ch as u8, flac_speaker_mask(ch));
                    let comments: Vec<&str> = comment.iter().map(String::as_str).collect();
                    enc.header_with_comments(&comments).map_err(|e| ExportError::Unsupported(format!("FLAC: {e}")))?
                }
            };
            // one second per chunk: memory stays flat however long the range is
            let chunk = i64::from(sr.max(1));
            if !settings.part_of_batch {
                progress.total.store(frames.div_ceil(chunk as u64).max(1), Ordering::Relaxed);
                progress.set_status(format!("Exporting audio ({})", settings.format.label()));
            }
            a.measure(settings, sources, &cancelled)?;
            *progress.loudness.lock().unwrap_or_else(|e| e.into_inner()) = a.loudness;
            let mut out = Out::create(settings)?;
            let io = |e: std::io::Error| ExportError::Io(e.to_string());
            out.write_all(&head).map_err(io)?;
            let mut buf = Vec::new();
            while let Some(planar) = a.pull(a.out.saturating_add(chunk), sources) {
                if cancelled() {
                    return Err(ExportError::Cancelled);
                }
                buf.clear();
                match &mut writer {
                    AudioWriter::Pcm(c) => pcm::encode(*c, &audio_out::interleave(&planar), fmt, &mut buf),
                    AudioWriter::Flac(enc) => {
                        let ints: Vec<Vec<i32>> = planar.iter().map(|c| c.iter().map(|&s| fmt.quantise(s)).collect()).collect();
                        let refs: Vec<&[i32]> = ints.iter().map(Vec::as_slice).collect();
                        buf = enc.encode(&refs).map_err(|e| ExportError::Encode(format!("FLAC: {e}")))?;
                    }
                }
                out.write_all(&buf).map_err(io)?;
                if !settings.part_of_batch {
                    progress.done.fetch_add(1, Ordering::Relaxed);
                }
            }
            match &mut writer {
                AudioWriter::Pcm(_) => out.write_all(pcm::pad(frames, ch, fmt)).map_err(io)?,
                AudioWriter::Flac(enc) => {
                    out.write_all(&enc.finish()).map_err(io)?;
                    // the frame sizes and MD5 are known now: fill them into STREAMINFO
                    use std::io::{Seek, SeekFrom};
                    out.seek(SeekFrom::Start(filmcraft_flac::STREAMINFO_OFFSET)).map_err(io)?;
                    out.write_all(&enc.streaminfo()).map_err(io)?;
                    out.seek(SeekFrom::End(0)).map_err(io)?;
                }
            }
            let n = out.finish(settings)?;
            if settings.part_of_batch {
                progress.done.store(1, Ordering::Relaxed);
            }
            (n, frames)
        }
        f if f.is_image_sequence() || f == Format::Gif => {
            // OpenEXR frames are the compositor's float pictures, in the working space unless SDR
            // is asked for
            let exr = settings.format == Format::ExrSequence;
            let pipe = pipeline::Pipeline::new(project.clone(), seq, settings, false)?.with_working_output(exr && !settings.sdr);
            let chromaticities = raster::chromaticities(pipe.linear_gamut());
            let batch = pipe.render_batch_limit(batch);
            let (f0, f1) = frame_span(pipe.rate, pipe.seq_rate, range);
            let count = (f1 - f0) as u64;
            let (w, h) = (pipe.w, pipe.h);
            if !settings.part_of_batch {
                progress.total.store(count, Ordering::Relaxed);
                progress.set_status(format!("Exporting {count} frames ({})", settings.format.label()));
            }
            let mut total = 0u64;
            let gif_buf = SharedBuf::default();
            let mut gif = if settings.format == Format::Gif {
                let mut enc = image::codecs::gif::GifEncoder::new_with_speed(gif_buf.clone(), 10);
                enc.set_repeat(image::codecs::gif::Repeat::Infinite).map_err(|e| ExportError::Encode(e.to_string()))?;
                Some(enc)
            } else {
                None
            };
            let mut f = f0;
            while f < f1 {
                if cancelled() {
                    return Err(ExportError::Cancelled);
                }
                let end = (f + batch).min(f1);
                if let Some(enc) = gif.as_mut() {
                    let frames: Vec<Vec<u8>> = (f..end).into_par_iter().map(|fi| pipe.frame(fi, sources).0).collect();
                    for (fi, rgba) in (f..end).zip(frames) {
                        let img = image::RgbaImage::from_raw(w, h, rgba).ok_or_else(|| ExportError::Encode("frame".into()))?;
                        let delay = image::Delay::from_numer_denom_ms(u32::from(gif_delay_cs(pipe.rate, fi - f0)) * 10, 1);
                        enc.encode_frame(image::Frame::from_parts(img, 0, 0, delay)).map_err(|e| ExportError::Encode(e.to_string()))?;
                    }
                } else {
                    let written: Vec<Result<u64>> = (f..end)
                        .into_par_iter()
                        .map(|fi| {
                            let data = if exr {
                                let img = pipe.frame_linear(fi, sources);
                                if (img.w, img.h) != (w as usize, h as usize) {
                                    return Err(ExportError::Encode(format!("frame {fi} rendered at {} × {}, not {w} × {h}", img.w, img.h)));
                                }
                                let out = raster::exr_linear(
                                    &img.px,
                                    w,
                                    h,
                                    raster::ExrLayout {
                                        alpha: settings.alpha,
                                        depth: settings.exr_depth,
                                        compression: settings.exr_compression,
                                        chromaticities,
                                    },
                                );
                                filmcraft_frame::pool::recycle_f32(img.px);
                                out?
                            } else {
                                encode_still_with(settings.format, pipe.frame(fi, sources).0, w, h, settings.alpha, settings.quality, settings.exr_compression)?
                            };
                            write_output(settings, &pcm::image_sequence_path(&settings.path, (fi - f0) as u64, count), data)
                        })
                        .collect();
                    for r in written {
                        total += r?;
                    }
                }
                progress.done.fetch_add((end - f) as u64, Ordering::Relaxed);
                f = end;
            }
            if let Some(enc) = gif {
                let buf = gif_buf.clone();
                drop(enc);
                let data = std::mem::take(&mut *buf.0.lock().unwrap_or_else(|e| e.into_inner()));
                total = write_output(settings, &settings.path, data)?;
            }
            (total, count)
        }
        _ => {
            // Handled by the stepped exporter above; reaching here would be a dispatch bug.
            return Err(ExportError::Unsupported(format!("{:?} must run as a stepped export", settings.format)));
        }
    };
    let secs = t0.elapsed().as_secs_f64();
    if !settings.part_of_batch {
        progress.finished.store(true, Ordering::Relaxed);
        progress.set_status(format!("Done in {secs:.1}s"));
    }
    Ok(Report { path: settings.path.clone(), frames: nframes, seconds: secs, bytes, render_fps: nframes as f64 / secs.max(1e-6), ..Default::default() })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod settings_tests;

#[cfg(test)]
mod surround_tests;

#[cfg(test)]
mod mxf_tests;

#[cfg(test)]
mod determinism_tests;

#[cfg(test)]
mod hdr_tests;

#[cfg(test)]
mod ten_bit_tests;

#[cfg(test)]
mod captions_tests;
#[cfg(test)]
mod uncompressed_tests;
#[cfg(test)]
mod vr_tests;
