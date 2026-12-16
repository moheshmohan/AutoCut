# filmcraft-isobmff

A clean-room ISO Base Media File Format (MP4, ISO/IEC 14496-12/14/15) and QuickTime (MOV) demuxer and muxer,
written from the public specifications. Layer L0: it depends only on `filmcraft-bitstream` and `thiserror`,
has no `unsafe`, and builds for `wasm32-unknown-unknown`.

## Demuxing

```rust
use filmcraft_isobmff::{open, TrackKind};

let file = std::fs::File::open("clip.mov")?;
let mp4 = open(&file)?;                        // any ByteSource: &[u8], Vec<u8>, Arc<[u8]>, File, ...
let v = mp4.track_of_kind(TrackKind::Video).unwrap();
let track = &mp4.tracks[v];
let i = track.sample_at_presentation_time(1000).unwrap();   // track timescale, edit-adjusted
let key = track.sync_sample_before(i);          // decode from here
let bytes = mp4.read_sample(&file, v, key)?;    // raw sample (AVCC/HVCC length-prefixed NALs, ...)
```

- `ByteSource` (`len`, `read_at(offset, buf)`) is the input abstraction. Implementations exist for `[u8]`,
  `Vec<u8>`, `&T`, `Arc<T>`, `Box<T>`, and `std::fs::File` on non-wasm targets.
- `open` reads only top-level box headers, `ftyp`, `moov` and every `moof`. It never reads `mdat`.
  The one exception is the first sample of a `tmcd` track, which it reads (4 bytes) to get the timecode
  start frame.
- `Mp4File`: brands, `is_quicktime`, movie `timescale`/`duration`, `creation_time` (`mvhd`, seconds since
  1904; `SECONDS_FROM_1904_TO_1970` to Unix time), `tracks`, `metadata`, `fragmented`,
  `fragment_count`, `chpl_chapters` (Nero `udta/chpl`). `read_chapters(src)` returns the chapter list:
  the QuickTime chapter track (`tref/chap` from an enabled track) when there is one, else `chpl`.
- `Track`: `id`, `kind` (Video/Audio/Timecode/Subtitle/Other), `handler`, `name` (the track title from
  `trak/udta/name`, plain or a QuickTime string atom, UTF-8 or UTF-16BE, or 3GP `tnam`/`titl`, charged
  to a 1 MiB budget per file before it is decoded), `timescale`, `duration`,
  `language`, `tkhd` fields (size, matrix, volume, enabled), `entries: Vec<SampleEntry>`, `samples`,
  `edits`, `edit_offset`, `references` (`tref`), `sdtp`, `sample_groups` (`sbgp`+`sgpd`, raw), `pcm_chunked`.
  Helpers: `codec()`, `video()`, `audio()`, `presentation_pts(i)`, `sample_at_pts(pts)`,
  `sample_at_presentation_time(t)`, `sync_sample_before(i)`, `sync_samples()`.
- `Sample`: `offset`, `size`, `dts`, `pts` (dts + ctts), `duration`, `is_sync` (all samples are sync when
  `stss` is absent), `description_index`. All times are raw media time in the track timescale.
- **Edit lists:** `edits` holds the `elst` entries unchanged. `edit_offset` is
  `leading empty edits (rescaled to media timescale) − first non-empty edit's media_time`, so
  `presentation time = pts + edit_offset`. This matches ffprobe's timestamps for the common cases
  (B-frame delay, AAC priming, empty-edit offsets). Multi-segment edits, dwells and rate changes are exposed
  raw for the caller to interpret.
- **Uncompressed PCM** (`lpcm`, `sowt`, `twos`, `in24`, `in32`, `fl32`, `fl64`, `raw `, `ipcm`, `fpcm`) is
  merged to one `Sample` per chunk (`pcm_chunked = true`), with `duration` in frames. This avoids one
  table entry per audio frame.
- **Fragmented files cut short** (a crashed recording, a browser's `MediaRecorder`, a camera that
  lost power) open with the samples they hold: a `moof` the file ends inside is left out, each track
  ends at the last sample of the last `moof` whose bytes are in the file, and in that `moof` a run of
  default-size samples lists only those the file holds. A file that ends inside a box or a box header,
  or lacks media data of its last fragment, counts as cut: each track then lasts from its first
  sample's decode time until the last sample it holds stops being shown (a cut that loses B-frames
  can hold a picture shown after them), and the movie as long as its longest track, not as long as
  `mdhd` and `mvhd` declare. Four zero bytes after the last box are the QuickTime terminator, not a
  cut; any other trailer shorter than a box header is. A box that claims to run past the end of the
  file ends the scan. (From craft-libs' craft-media, 4ad95c1765 to 93d2a48bba.)

### Parsed boxes
`ftyp`, `moov/mvhd`, `trak/tkhd`, `edts/elst` (v0/v1), `tref`, `mdia/mdhd` (v0/v1, ISO and Mac language
codes), `hdlr` (ISO and Pascal names), `minf/stbl`: `stsd`, `stts`, `ctts` (v0/v1, read as signed), `stss`,
`stsc`, `stsz`/`stz2` (4/8/16-bit), `stco`/`co64`, `sdtp`, `sbgp`/`sgpd`, `udta/chpl`. Also `mvex/trex`, `moof/traf/tfhd/tfdt/trun`
(every `tfhd` base-offset mode and multiple `moof`s), and `udta` metadata (QuickTime `©xxx` atoms,
`meta/ilst`, and `meta/keys` (mdta)). `uuid`, `free`, `skip`, `wide`, `sidx` and `mfra` are skipped.
Boxes with 64-bit sizes and with size 0 (runs to the end of the file) are supported.

### Sample entries → `CodecConfig`
| Format | Config |
|---|---|
| `avc1`/`avc3` + `avcC` | `Avc(AvcConfig)`: profile, level, length size, SPS/PPS, extension bytes (`AvcConfig::new` builds the High-profile chroma format and bit depths from the SPS, as ffmpeg writes them) |
| `hvc1`/`hev1` + `hvcC` | `Hevc(HevcConfig)`: all header fields plus NAL arrays (`vps()/sps()/pps()`) |
| `av01` + `av1C` | `Av1(Av1Config)` |
| Dolby Vision `dvh1`/`dvhe`, `dva1`/`dvav`, `dav1` | the base layer's `Hevc`, `Avc` or `Av1` (the entry keeps its own type) |
| `vp09` + `vpcC` | `Vp9(VpcConfig)` |
| `apch apcn apcs apco ap4h ap4x` | `ProRes { fourcc }` |
| `jpeg mjpa mjpb` | `Jpeg { fourcc }` |
| `AVdn AVdh` | `Dnx { fourcc }` |
| `mp4a` + `esds` (in `wave` too) | `Aac(AacConfig)`: ASC bytes + decoded object type/rate/channels; `Mp3` for OTI 0x69/0x6B |
| `.mp3`/`.mp2` | `Mp3`: MPEG-1/2 audio of any layer (each frame header names it) |
| PCM fourccs | `Pcm(PcmConfig)`: bits, float, endianness (`enda`, lpcm flags, `pcmC`), channels, rate |
| `alac` | `Alac { cookie }` |
| `Opus` + `dOps` | `Opus(OpusConfig)` |
| `fLaC` + `dfLa` | `Flac(FlacConfig)` (STREAMINFO decoded) |
| `ac-3`/`ec-3` | `Ac3 { dac3 }` / `Eac3 { dec3 }` |
| `tmcd` | `Timecode(TimecodeConfig)`: flags (drop frame), timescale, frame duration, fps, start frame, reel name; `format_frame()` |
| anything else | `Unknown { fourcc, raw }` |

Video entries also parse `colr` (`nclx`/`nclc`/ICC), `pasp`, `clap`, `fiel`, `gama` and `btrt` into
`VideoParams`, and QuickTime's `logs` box into `VideoParams::log_transfer_function`: the CoreMedia log
transfer-function identifier (`com.apple.rec2020.apple-log` for Apple Log), kept as text whatever curve
it names. It is non-empty UTF-8 without NUL of at most 255 bytes; anything else, or a second `logs`
box, reads as unknown, and the writer refuses an identifier the reader would not accept (at
`add_track`, before any sample is written). A `dvcC`, `dvvC` or `dvwC` box under any video entry
(iPhone recordings have `hvc1` + `dvvC`) is kept byte for byte in `VideoParams::dolby_vision`
(`DolbyVisionConfig`: version, profile, level, RPU/EL/BL flags, base-layer compatibility ID; a
record outside 5–24 bytes or a second box reads as `None`) and written back right after the codec
configuration. `filmcraft-codecs` lists a stream whose base layer is not a picture without Dolby
Vision processing (profile 5) as unsupported. Nothing maps it to a colour space yet. The MP4 source in `filmcraft-codecs` crops every frame to `clap`'s clean aperture
before the track's display rotation, and reports that size. Audio entries parse QuickTime sound description v0/v1/v2 into `AudioParams`.

### Robustness
The parser does not panic on malformed input; every error comes back as an `Error`. Table counts are
checked against the bytes in their box before anything is allocated. A constant-size `stsz` count is
clamped to what fits in the file. `trun` counts are checked, and each track is capped at 2²⁶ samples.
`moov`/`moof` are capped at 1 GiB. Compressed movie headers (`cmov`) are rejected with
`Error::Unsupported`.

## Muxing

```rust
use filmcraft_isobmff::*;
let mut w = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4))?;
let v = w.add_track(TrackConfig::new(SampleEntry::avc(avcc, 1920, 1080), 90_000))?;
let mut acfg = TrackConfig::new(SampleEntry::aac(asc, 2, 48_000), 48_000);
acfg.media_start = Some(1024);                 // AAC encoder delay → edit list
let a = w.add_track(acfg)?;
w.write_sample(v, WriteSample { data: &au, duration: 3000, composition_offset: 6000, is_sync: true })?;
// ... interleave samples in decode order ...
let bytes = w.finish_faststart()?.into_inner(); // or finish() for moov-at-end
```

- `Mp4Writer<W: Write + Seek>` streams samples into a single `mdat`. `finish()` appends `moov`.
  `finish_faststart()` (needs `W: Read + Write + Seek`) moves the media data forward in place and writes
  `moov` before it; `finish_faststart_with_progress(|moved, total| keep_going)` reports that move in
  bytes (1 MiB at a time) and stops with `Error::Stopped` when told to, leaving a file the caller
  discards. If `mdat` goes past 4 GiB the header becomes a large-size header, and chunk offsets
  switch to `co64` when needed. A file begins at the writer's position when `Mp4Writer::new` is called,
  and its chunk offsets count from there, so a file written after other data in the same stream is a
  valid file from its first byte. Every position sum is checked: a writer positioned too close to
  `u64::MAX` for the header, a sample, or the `moov` is an error, and a refused sample is not written.
- Brands: `Brand::Mp4` writes `isom` with `isom iso2 avc1 mp41 mp42`. `Brand::Mov` writes `qt  `, uses
  QuickTime `hdlr`/Pascal names, and sets `wide` as the placeholder box. `WriterOptions::compatible_brands`
  adds more after those (each brand once, at most `MAX_EXTRA_BRANDS` = 256 distinct ones, more is an
  error), for example `av01`, which `filmcraft-export` adds for an AV1 MP4 (AV1-ISOBMFF §2.1).
- Tables written: `stts`, `ctts` (v1 when an offset is negative), `stss` (omitted when every sample is
  sync), `stsc`, `stsz` (constant or table), `stco`/`co64`. Consecutive samples of one track share a chunk.
- Sample entries come from `SampleEntry` (`avc`, `hevc`, `prores`, `jpeg`, `aac`, `pcm`, or any demuxed
  entry). Remuxing copies codec config, the Dolby Vision configuration, `colr`, `logs`, `pasp`, `clap`, `fiel`, `gama` and `btrt`.
  PCM is written as `sowt`/`twos` (16-bit) or `raw ` (8-bit) or sound description v2 `lpcm` in MOV, and as
  `ipcm`/`fpcm` + `pcmC` in MP4. A PCM `write_sample` call can hold any whole number of frames, and the
  track timescale must equal the sample rate.
- Edit lists: set `TrackConfig::edits` explicitly, or use `media_start` to get a single edit.
- Timecode: `add_timecode_track(video, TimecodeConfig, start_frame)` adds a `tmcd` track (with `gmhd`)
  and a `tref/tmcd` link from the video track.
- `WriterOptions::metadata` writes `©xxx` text atoms to `udta`.
- `WriterOptions::creation_time` (seconds since 1904) is written as the creation and modification time of
  `mvhd`, `tkhd` and `mdhd` (version 1 headers past 2040); `None` writes 0, unknown.
- `TrackConfig::name` writes a track title to `trak/udta/name` (plain UTF-8, control characters dropped,
  cut to `MAX_TRACK_TITLE_BYTES` = 255 at a character boundary).
- `WriterOptions::chapters` (`Chapter { start, title }`, starts in the movie timescale) writes a chapter
  list in both forms players read: a QuickTime chapter track (a disabled `text` track with `gmhd`,
  one length-prefixed UTF-8 sample plus `encd` atom per chapter, referenced by `tref/chap` from the first
  video or audio track; Apple's QuickTime File Format Specification, "Chapter lists" and "Text media")
  for Apple players, and a Nero `udta/chpl` list (version 1, 100 ns units; there is no official
  specification, this is the publicly documented layout) for VLC and ffprobe. Chapters are sorted, one
  per start time, cut to the movie duration, at most 255 (`MAX_CHAPTERS`) with titles of at most 255
  bytes (`MAX_CHAPTER_TITLE_BYTES`, cut at a character boundary, control characters replaced). A first
  chapter after the start is placed with an empty edit. The fragmented writer writes only `chpl`.
  `filmcraft-export` fills it from the exported sequence's chapter markers.
- `FragmentedWriter<W: Write>` writes fMP4. The init segment is `ftyp` + `moov` with `mvex/trex`. Each
  `flush_fragment()` then writes `moof` (`mfhd`, `traf` with default-base-is-moof `tfhd`, `tfdt` v1,
  `trun` with per-sample duration, size, flags and composition offset) followed by `mdat`.

## Tests
- Unit tests cover the box reader and hand-built `stbl` edge cases (stz2, co64, ctts v1, empty edits,
  64-bit and size-0 boxes, uuid/wide/skip), codec config round-trips, and allocation guards.
- Property tests (`tests/roundtrip.rs`) write random multi-track files, both progressive (MP4/MOV,
  faststart, PCM, edits) and fragmented, then read them back and compare sample tables and bytes.
- ffprobe oracle tests (`tests/oracle_demux.rs`) run on ffmpeg-generated fixtures in
  `target/fixtures/isobmff/`: H.264 with B-frames (MP4 and MOV), HEVC, ProRes 422/4444, MJPEG, DNxHR, PCM
  s16le/s16be/s24le/f32le, AAC, ALAC, FLAC, Opus, AC-3, VP9, AV1, fragmented (with and without
  default-base-is-moof), faststart, an edit-list cut, `tmcd` at 29.97 DF and 23.976, and colr/pasp. They
  compare packet offsets, sizes, pts/dts, durations and key flags, plus stream parameters. Tests skip
  with a message when ffmpeg or an encoder is missing.
- Muxer oracle tests (`tests/oracle_mux.rs`) remux fixtures with our writers. They check that
  `ffmpeg -v error -f null` reports nothing, that ffprobe packets and stream parameters match the source,
  and that timecode, the AAC priming edit, ipcm and fMP4 output are correct. `chapters_are_listed_by_ffprobe`
  checks that `ffprobe -show_chapters` lists the chapters the muxer writes (count, starts, ends, UTF-8
  titles) in MP4 and MOV.
- Cut fragmented files (`tests/fragment_cut.rs`): a fragmented file cut at every length after its
  `moov` lists the samples it holds and lasts as long as they are shown (with B-frames, a `uuid` box,
  and a last fragment of default-size runs); damage before the end still fails; the QuickTime
  terminator is not a cut; a box sized to the top of the range ends the scan.
- Mutation fuzzing (`tests/fuzz.rs`) uses a deterministic seed to mutate and truncate synthetic and
  ffmpeg files, and checks that nothing panics.

## Limitations / not yet supported
- `presentation time = pts + edit_offset` only applies the leading empty edits and the first media
  edit. Multi-segment edit lists, dwell edits and non-unity rates are exposed raw. ffmpeg handles an edit
  that starts mid-frame differently: it snaps to the frame.
- Other data references (external `alis`/`url ` files), encrypted entries (`encv`/`enca`, `sinf`,
  `senc`), `cmov`, and QuickTime reference movies are not supported.
- `sidx`/`mfra` are ignored, because the demuxer scans every top-level box. `stsd` entries with a
  QuickTime colour table are not decoded.
- Subtitle and text tracks (`tx3g`, `c608`, `wvtt`) and `mp4v` show up as `Unknown`.
- Muxer: one `mdat`, no chunk-size or duration limits (the caller controls interleaving), no `sdtp`,
  `sgpd`/`sbgp` or `cslg` output, ISO-style `meta/ilst` metadata is not written, and the fragmented
  writer has no PCM, `sidx` or `mfra`.
- Chapters: at most 255 per file and 255 bytes per title (the `chpl` count and length fields are one
  byte each); chapters past the end of the movie are dropped. Only the first `tref/chap` reference is
  read, and chapter-track samples are read as titles only (`styl`/`hlit` atoms and per-chapter URLs or
  images are ignored). ffprobe ends the last chapter early by the empty edit when the first chapter
  starts after zero.
