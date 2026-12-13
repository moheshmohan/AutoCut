# filmcraft-ogg

A clean-room Ogg demuxer. Layer L0: no dependencies beyond `std`, no `unsafe`, builds for
`wasm32-unknown-unknown`. No libogg / libopusfile / FFmpeg code was consulted; FFmpeg is used only
as an external fixture generator and test oracle.

## Specifications

| Document | Used for |
|---|---|
| RFC 3533 (2003) | pages, lacing, packet continuation, CRC-32, logical bitstreams |
| RFC 7845 (2016) | Ogg Opus: `OpusHead` / `OpusTags`, granule positions, pre-skip, end trimming (§4) |
| RFC 6716 (2012) §3.1 | Opus TOC byte: packet durations |
| Vorbis I specification (2020-07-04), §4.2.2 and Appendix A | Vorbis identification header (with the block sizes), Ogg mapping |
| Vorbis I specification (2020-07-04), §2.1.4, §3.2.1, §4.2.4, §4.3.1, §4.3.8 | `VorbisModes`: the setup header walked to its modes, each packet's block size and the samples it returns |

## Use

```rust
let bytes = std::fs::read("voice.opus")?;
let ogg = filmcraft_ogg::open(&bytes)?;
let s = ogg.stream_of(filmcraft_ogg::Codec::Opus).unwrap();
let head = &ogg.streams[s].headers[0];                      // OpusHead
let pre_skip = u16::from_le_bytes([head[10], head[11]]) as u32;
let timing = filmcraft_ogg::OpusTiming::of(&ogg.streams[s], pre_skip);
let k = timing.starts.partition_point(|&x| x <= 48_000) - 1; // packet holding sample 48 000
let packet = ogg.read_packet(&bytes, s, k)?;
```

- Every page is read and its CRC checked; damaged pages are dropped and the reader resynchronises
  on the next `OggS`. Packets spanning pages are lists of byte ranges; a continued page whose start
  was lost drops the fragment, and a gap in a stream's page sequence numbers (a lost page) drops
  the packet it was continuing. A beginning-of-stream page for a serial already seen starts the
  next link of a chained file as a new stream (links may reuse a serial; RFC 3533 §4), unless it
  carries on that stream's page sequence before its end-of-stream page (a stray flag).
- `OpusTiming`: packet durations from the TOC; positions anchored on the first page's granule
  (backwards from it), then accumulated forwards, re-anchoring on any granule discontinuity; the
  final (end-of-stream) page's smaller granule trims the end; packets after the last granule
  (a truncated file) continue from it and count in the total. Positions are relative to the first
  sample after the pre-skip (pre-skip samples are negative). `bound_gaps` (also
  `OpusTiming::bound_gaps`) then keeps a forward jump (lost pages) as silence while the gaps hold
  at most one longest packet's samples per byte of the file; a larger jump is damage and the
  packets from it on follow the packet before (the end trimming behind it kept), so a damaged
  granule cannot make a small file months long; a packet placed before the end of the one before
  moves forward to it. `OpusTiming::of_with_durations` takes each packet's duration from the
  reader (`OggSource` gives a packet with no TOC duration the previous packet's, the length it is
  concealed at). A first page whose granule
  ends after the second page starts (or, before a last page, after the stream's end) was raised
  by damage: it is placed to end where the second page starts (from 0 before a last page) instead
  of anchoring the stream.

- `VorbisModes` (from upstream craft-libs' craft-media, ported): the two block sizes from the
  identification header and the block flag of each mode from the end of the setup header, reached
  by passing over the codebooks, floors, residues and mappings without building decoder tables
  (references to codebooks, floors and residues are checked, floor 1 X values must be distinct).
  `blocksize(first byte)` gives an audio packet's block size; a packet returns a quarter of the
  previous packet's block plus a quarter of its own (§4.3.8). `filmcraft-codecs` uses it to play
  Matroska Vorbis packets back to back.
- `VorbisTiming` (also from craft-media): each Ogg Vorbis packet's start and duration from those
  block sizes (`of`, `with_modes`) or from durations a decoder gives (`of_with_durations`), placed
  by the pages' granule positions (Vorbis I §A.2): the first page with audio anchors the stream
  (a negative start is `skip`, at most the first two packets' overlap; a positive one is a time
  offset, `first`), a page holding only the priming packet places nothing, a raised first granule
  is damage (`first_damaged`: the page ends where the next starts, or is placed from 0 before a
  last page), a later jump is trusted (lost pages; `bound_gaps` then bounds the gaps), and the final
  page trims the end. A packet that is not audio, or whose header the packet ends inside, returns
  nothing. `filmcraft-codecs` decodes Ogg Vorbis with symphonia and writes each packet at its place,
  so a lost page is silence and the audio after it keeps its place.

## Tests

`src/tests.rs` writes synthetic pages: timing with pre-skip and end trimming, packets across pages,
a corrupted page (CRC), every truncation and 300 mutations. `src/vorbis_tests.rs` (craft's, with
a few more cases) builds Vorbis setup headers bit by bit for `VorbisModes` and lays out pages of
short and long packets for `VorbisTiming`. `crates/codecs/src/ogg.rs` places a synthetic Vorbis
stream in Ogg pages: whole, with a lost page, with only the priming packet, and with damaged
granule positions. `crates/codecs/tests/ogg_oracle.rs`
compares with FFmpeg's libopus / Vorbis decodes (exact length; SNR ≥ 50 dB CELT, ≥ 10 dB SILK,
Vorbis 139 dB) and checks random seeks against the continuous decode.
