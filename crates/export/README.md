# filmcraft-export

Native Rust sequence rendering, encoding and muxing. Formats, parameters and
presets are described in [architecture](../../docs/architecture.md) and
[agents](../../docs/agents.md). AutoCut's render overlap, decode-ahead pipeline,
GPU compositing and explicit `maxThreads` cap remain available.

## Upstream ports, AV17

- MP4 video exports use the existing muxer's fast-start finalization: metadata
  precedes media data, with sample offsets updated using a bounded copy buffer.
  MOV and audio-only exports retain their existing layout. Disk MP4 output needs
  read/write access, including a caller-supplied `output_file`; I/O failures are
  returned as export errors. Memory sinks remain supported.
- A failed encoder factory lets later factories try the request. If none can
  encode it, the first useful error is returned.
- A nested explicit `settings.bitrateKbps` overrides an adaptive preset unless
  `adaptiveBitrate` is also supplied. Unknown settings still fail clearly.
- TikTok, Instagram Reels and YouTube Shorts presets use 1080×1920, scale to
  fill, AAC at 48 kHz, −14 LUFS and a −1 dBTP ceiling. AutoCut retains automatic
  hardware encoding for these web delivery presets and keeps the existing
  Social Vertical preset.

Regression coverage includes MP4 box order, decoded video/audio for disk,
reserved-file and memory outputs, I/O errors, encoder fallback and preset
settings. See [the integration record](../../plan/upstream-sync-2026-11-08.md)
for validation results and deliberately deferred changes.

## Fast start with progress and Stop, AV397

The fast-start move at the end of an MP4 export (gigabytes for a 4K film) is part of the job's
progress: while the media moves, `total` grows by a twentieth of the frames (at least one step),
`done` crosses that share and the status says how much has moved (`Fast start: moving the media
behind its index (37%)`); when it ends, both are the frame counts again. A part of a batch (render
previews) leaves the progress to its caller. Stop (`progress.cancel`) stops the move between
1 MiB chunks. A stopped MP4 or MOV export, during the move or once its file was begun, leaves
nothing half-written under its name: the file is removed (a caller's reserved `output_file` is
emptied; sink output never reaches the disk). The file written is the same with or without the
progress. Muxer: `Mp4Writer::finish_faststart_with_progress` (craft-libs 96c232d46a's capability).

## Chapters, AV160

The exported sequence's chapter markers become the chapters of an MP4, MOV or M4A file
(`chapters_out`): a QuickTime chapter track and a Nero `chpl` list, which QuickTime Player, Apple
devices, VLC and ffprobe list. Marker names are the titles; an In/Out range counts the chapters
from its start, and the chapter still running there begins the list. A sequence without chapter
markers is exported as before. MXF and ADTS `.aac` files carry no chapters.

## AV1 brand, AV163

An AV1 MP4 export lists `av01` among the `ftyp` compatible brands, as AV1-ISOBMFF §2.1 asks of a
conformant file (`job::compatible_brands`). Other codecs, and MOV files, keep the muxer's list.

## Loudness Normalization mixes the range once, AV190

With Export ▸ Effects ▸ Loudness Normalization on, the measuring pass, up to four limiter
refinement passes and the export each mixed the whole range. The first pass now streams the folded
mix to a temporary file (`mix_store`: interleaved little-endian `f32`, created owner-only on Unix,
removed after delivery or a cancel) and every later pass reads it back. If the file cannot be
created, written or read, that mix is done live (after a failed read every later mix is, so the
export's `MixStream` continues its own state). The exported files are bit-identical
(`settings_tests::loudness_mix_store_leaves_exported_files_bit_identical` hashes WAV, FLAC, AAC,
MP3 and H.264 + AAC exports with and without the store). `examples/bench_loudness.rs` times WAV,
AAC and H.264 exports with loudness on and off and prints a hash of each file.

## Threads: background jobs on their own pool, AV191

`export` runs on the rayon pool it is called in, so the determinism tests can run it on pools of
any size and get the same file; its frames render on a pool of the export's own with as many
threads (`Exporter::render_pool`, see `job.rs`), which leaves the caller's pool to the encoding
side. Background jobs (exports, the export queue, Render Previews and proxies) call it through
`on_own_threads`, which runs them on the background pool: one thread per core, made on first use
and shared by every background job, so an export and Render Previews at once split the cores
rather than each taking them all. A job capped below the cores (`max_threads`) gets a pool of
that many threads of its own and, as before, no render pool or decode-ahead thread. From a plain
thread they would otherwise run on the global pool, where the monitors render their frames, and
those frames would queue behind the export's work for as long as it ran.

Each thread of those pools runs the hook of `register_background_thread_start` as it starts, and
so do the render pool and decode-ahead thread of an export run there: on macOS
`filmcraft-platform` lowers them to the default QoS class at relative priority −15
([ADR 0002](../../docs/adr/0002-background-thread-priority.md)). Render pools stay per export:
frame tasks of two exports on one shared pool could wait on each other's GPU renderers.
