//! Clean-room ISO Base Media File Format (MP4, ISO/IEC 14496-12/14/15) and QuickTime (MOV) support.
//!
//! - **Demux:** [`open`] parses box headers plus `moov` (and `moof` for fragmented files) from a
//!   [`ByteSource`] and builds per-track [`Sample`] tables; media data is read on demand with
//!   [`Mp4File::read_sample`].
//! - **Mux:** [`Mp4Writer`] writes progressive MP4/MOV (optionally faststart);
//!   [`FragmentedWriter`] writes fragmented MP4. Both can write a chapter list ([`chapters`]).
//!
//! See the crate README for supported boxes and limitations.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

mod bytes;
pub mod chapters;
mod codec;
mod demux;
mod dolby_vision;
mod error;
pub mod insta360;
mod mux;
mod source;
pub mod spherical;

pub use bytes::FourCc;
pub use chapters::{Chapter, MAX_CHAPTER_TITLE_BYTES, MAX_CHAPTERS};
pub use codec::{
    AacConfig, ApvConfig, AudioParams, Av1Config, AvcConfig, BitRate, CleanAperture, CodecConfig, ColorInfo, FieldInfo, FlacConfig, HevcConfig, HevcNalArray,
    MasteringDisplay, OpusConfig, PcmConfig, SampleEntry, TimecodeConfig, VideoParams, VpcConfig, avc_sps_format, dec3_channels, parse_asc,
};
pub use demux::{Edit, Metadata, Mp4File, SECONDS_FROM_1904_TO_1970, Sample, SampleGroup, Track, TrackKind, open};
pub use dolby_vision::DolbyVisionConfig;
pub use error::{Error, Result};
pub use mux::{Brand, FragmentedWriter, MAX_EXTRA_BRANDS, MAX_TRACK_TITLE_BYTES, Mp4Writer, TrackConfig, WriteSample, WriterOptions};
pub use source::ByteSource;
