# filmcraft-flac

A clean-room FLAC encoder (Free Lossless Audio Codec, [RFC 9639](https://www.rfc-editor.org/rfc/rfc9639)),
written from the RFC. Layer L0: it depends only on `filmcraft-bitstream` and `thiserror`, has no
`unsafe`, and builds for `wasm32-unknown-unknown`.

No libFLAC, FFmpeg or other FLAC implementation was read or ported. ffmpeg is used only as an
external **test oracle** (decoding our streams). Decoding FLAC in FilmCraft is still done by the
symphonia bootstrap decoder in `filmcraft-codecs`.

## API

```rust
use filmcraft_flac::{Encoder, EncoderConfig, STREAMINFO_OFFSET};

let mut cfg = EncoderConfig::new(48_000, 2, 24);   // rate, channels (1–8), bits (8–32)
cfg.level = 8;                                     // 0 fastest … 8 smallest; 5 by default
let mut enc = Encoder::new(cfg)?;
let mut file = enc.header();                       // fLaC + STREAMINFO + VORBIS_COMMENT (vendor)
// or with the speaker layout, when decoders would assume another (5.1 with back surrounds here)
let mask = filmcraft_flac::channel_mask_comment(6, 0x3F);  // Some("WAVEFORMATEXTENSIBLE_CHANNEL_MASK=0x003F")
file.extend(enc.encode(&[&left, &right])?);        // planar i32 samples, any chunk size → whole frames
file.extend(enc.finish());                         // the last, shorter frame
// frame sizes, total samples and MD5 are only known now: patch STREAMINFO (or seek back in a file)
let at = STREAMINFO_OFFSET as usize;
file[at..at + 34].copy_from_slice(&enc.streaminfo());

// MP4 / QuickTime (`fLaC` + `dfLa`): one frame per sample, the STREAMINFO body in `dfLa`
let frames: Vec<Vec<u8>> = enc.encode_frames(&[&left, &right])?;   // each a full block
let last_len = enc.pending_samples();                               // duration of the frame finish() writes

// reading, not decoding: how many samples a frame holds (Matroska stamps frames to the millisecond)
let info = filmcraft_flac::StreamInfo::from_stream_header(&codec_private)?;  // `fLaC` + STREAMINFO first
let n = filmcraft_flac::frame_samples(&frame[..16], &info);   // header and CRC-8 checked, and against STREAMINFO
```

`FrameHeader::parse` reads one frame header (RFC 9639 §9.1: block size, rate, channels and sample
size codes, the coded frame number, the CRC-8) and `StreamInfo::parse` a STREAMINFO body (§8.2).
`filmcraft-codecs` uses them to play Matroska FLAC frames back to back; the samples themselves are
still decoded by symphonia.

## What it writes

| Part | |
|---|---|
| Metadata | STREAMINFO (block size, frame sizes, rate, channels, sample size, total samples, MD5 of the audio) and a VORBIS_COMMENT with the vendor string and the caller's comments (`header_with_comments`) |
| Speaker layout | `channel_mask_comment(channels, mask)` gives the `WAVEFORMATEXTENSIBLE_CHANNEL_MASK` comment (RFC 9639 §8.6.2) when the layout differs from what decoders assume (`assumed_channel_mask`: RFC 9639 §9.1.3, with 5 and 6 channels read as side surrounds, as libFLAC and ffmpeg do). FilmCraft's 5.1 FLAC export records the WAV export's back-surround `0x3F` this way |
| Frames | fixed block size (4096 by default), frame numbers, sample rate and size codes, CRC-8 header and CRC-16 frame checksums |
| Subframes | constant, verbatim, fixed predictors (order 0–4) and linear prediction (up to order 12), whichever is smallest |
| Linear prediction | Tukey(0.5) windowed autocorrelation, Levinson–Durbin, 12/15-bit quantised coefficients with error feedback; the orders are ranked by the bits their prediction error promises and only the best are coded (one at levels 3–7, up to five at level 8) |
| Residual | partitioned Rice codes (4- or 5-bit parameters), the partition order chosen per subframe |
| Stereo | independent, left/side, side/right or mid/side per frame, whichever is smallest (32-bit: independent only, a side channel would need 33 bits) |

Not written: variable block sizes, escape-coded partitions, seek tables. (Wasted-bits shifts are:
low bits that are zero in every sample of a subframe are not coded.)

Speed: residuals are folded straight into `u32` by one kernel per predictor order and kept for
writing, the LPC window is cached per block length, the Rice partition order is chosen from
partition sums merged pairwise, and a long batch is consumed by offset (from upstream FilmCraft;
the output bytes are unchanged). 60 s of 24-bit stereo at level 5 encodes in about 0.39 s on an
Apple M3 Max (~150x realtime), 1.7x faster than before. Coding only the best estimated orders
(craft-libs 422e1cf308, 5c172c2afa) makes levels 5 and 8 another 1.6x faster. Speech and music grow by
less than 0.1 % (level 8 by less than 0.001 %); a pure synthetic tone, which one exact low order
predicts almost to nothing, can grow several times over, since the estimates can't tell the orders apart.
32-bit samples (frame headers point at STREAMINFO for the size) decode only in recent decoders (libFLAC 1.4+,
ffmpeg 6+).

| Level | LPC order | Rice partition order | Stereo decorrelation |
|---|---|---|---|
| 0 | fixed only | ≤ 3 | no |
| 1–2 | fixed only | ≤ 3 | yes |
| 3 | ≤ 6 | ≤ 4 | no |
| 4 | ≤ 8 | ≤ 4 | yes |
| 5 (default) | ≤ 8 | ≤ 5 | yes |
| 6 | ≤ 8 | ≤ 6 | yes |
| 7 | ≤ 12 | ≤ 6 | yes |
| 8 | ≤ 12, up to five orders coded | ≤ 6 | yes |

## Tests

`cargo test -p filmcraft-flac`: CRC check values, the RFC 1321 MD5 suite, frame-number coding,
predictor round trips, and `tests/ffmpeg_oracle.rs`, which decodes every stream with ffmpeg and
requires every sample back exactly, no decoder errors, and the STREAMINFO MD5 equal to ffmpeg's
hash of the decoded audio. It covers music-like, sweep, noise, full-scale square, silence and click
signals; 8/16/20/24-bit; mono, stereo and 5.1; common and odd sample rates; block sizes 16 to 65535;
and every level. Skipped (with a `SKIPPED` line) without ffmpeg. `tests/golden_output.rs` pins the
encoded bytes of 64 synthetic cases (FNV-1a hashes), so an encoder change that moves a single byte
fails, and decodes each of them with a small decoder of its own (`tests/support/decode.rs`), so a new
table can only hold streams that give their input back.
