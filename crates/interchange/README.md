# filmcraft-interchange

Timeline interchange for FilmCraft: CMX 3600 EDL, Final Cut Pro 7 XML (xmeml), FCPXML,
OpenTimelineIO, AAF and OMF import and export, plus Avid ALE. Layer L2: no file I/O; media
references are strings and audio essence is supplied by the caller (the engine).

## Specifications

Clean-room: written from public specifications only. The AAF SDK, pyaaf2, the OMF Toolkit and
other implementations were not consulted. Where a specification leaves a layout open (how a
nested sequence is written, how several video tracks share a slot), what Premiere Pro does was
read off files it exports, never from the application itself.

| Format | Document | Edition | Used for |
|---|---|---|---|
| AAF | AMWA *AAF Object Specification* | v1.1 (2005) | classes, properties (ids shared with SMPTE ST 377-1 local tags), mob / slot / segment model, sequences and transitions, operation groups, parameters, definitions, descriptors, locators, essence data |
| AAF | AMWA *AAF Low-Level Container Specification* | v1.0.1 | objects as structured storages, `properties` streams, stored forms, strong / weak reference collections and their index streams, `referenced properties` |
| AAF | AMWA *AAF Edit Protocol* | v1.0 (AMWA AS-01) | top-level composition, mob chains (composition → master → file → physical source), operation definitions (dissolve, fade to black, audio gain / dissolve), usage codes |
| AAF | SMPTE registers: Labels (ST 400 / RP 224), Elements (ST 335 / RP 210), Groups (ST 395), Types (ST 2003) | as published 2026-11-02 (via craft-libs) | data definition, class and type labels; the class model in the meta-dictionary (classes, parents, properties, local tags, types) |
| AAF | Microsoft [MS-CFB] | rev. 10.0 | the container, see [`filmcraft-cfb`](../cfb/README.md) |
| OMF | Avid *OMF Interchange Specification* | Version 2.0 (1997) | classes (`HEAD`, `CMOB`, `MMOB`, `SMOB`, `MSLT`, `TRKD`, `SEQU`, `SCLP`, `FILL`, `TRAN`, `EFFE`, `ESLT`, `CVAL`, `VVAL`, `TCCP`, `WAVD`, `AIFD`, `WAVE`, `AIFC`, locators), property and type names |
| OMF | Apple *Bento Specification* | revision 1.0d5 | container label, TOC encoding, objects / properties / types, references |
| WAVE / AIFF | Microsoft RIFF WAVE; Apple AIFF 1.3 | — | embedded and separate audio files |

The other formats' editions are listed in the module docs (`edl`, `fcp7`, `fcpxml`, `otio`, `ale`).

**Invariant — Unicode media URLs:** file URL prefix probes must not panic when their byte boundary
falls inside a UTF-8 character. Timeline importers use the shared converter; `tests/file_urls.rs`
checks expected Unicode paths through the public converter, resolver and EDL importer.

## AAF and OMF

`comp` holds a format-neutral mob-style model (compositions of slots whose sequences of fillers,
source clips and overlapping transitions reference media through master and file source mobs).
`aaf` and `omf` serialise it; both import back into the same model and from there into FilmCraft
sequences and media. Mapping details (what each FilmCraft feature becomes) are in the `aaf` and
`omf` module docs. Times are kept in ticks in the model; compositions use the sequence frame rate
for picture and the sample rate for sound slots, so audio edits are sample-exact.

AAF source clip starts count edit units of the slot the clip refers to (the master clip's slot,
at the media's own frame or sample rate), as the AAF object specification says; relative
locators are percent-encoded URLs. FilmCraft wrote both differently before AV83 (starts in the
composition slot's units, relative paths raw), as upstream FilmCraft still does: a file whose last
Identification has FilmCraft's product id and whose compositions lack the `FilmCraft Source
Start Rate` tag the writer now adds is read that older way, with an info entry when a start
differs. Unnamed clips take their master clip's name; selectors and nested scopes read as one
input say so in the report.

Embedded / consolidated audio (`essence`): `audio_needs` lists the media ranges an export
references (per media item or per clip, with handles); the engine decodes or renders them and
passes `AudioEssence` (embedded PCM or a written file) back in `MediaOptions`.

Not represented: speed changes and frame holds (exported at 100 % with a report entry),
graphics and synthetic media (gaps), video effects other than transitions, clip
markers (written to the master mob, so they come back as media markers), OMF video and markers.

## FCPXML spatial conform

`adjust-conform` says how a clip's picture is scaled into the sequence frame before its
`adjust-transform` (upstream #2218). A missing element means `fit`, so FCPXML import sets the clip's
scale-to-frame-size flag for `fit` and clears it for `none` (native pixels); `fill` has no
equivalent yet, so it is reported and imported as `fit`. Export writes `<adjust-conform type="none"/>`
for a clip without the flag. `tests/fcpxml_conform.rs` covers each case and a round trip of random flags.

## Nested sequences

For the formats Premiere Pro exports (FCP7 XML, OTIO, EDL, AAF, OMF) a nested sequence is written
the way Premiere Pro 26.5.2 writes it, as seen in the files it exports for a sequence with a nest.
Premiere Pro does not write FCPXML.

| Format | Written as | On import into FilmCraft |
|---|---|---|
| FCP7 XML | a clip item holding the nested `<sequence>` (by id after the first use) | a sequence the clips use |
| FCPXML | a `ref-clip` to a `media` resource holding the sequence | a sequence the clips use |
| OTIO | a `Stack` inside the track | a sequence the clips use |
| EDL | one event: reel `AX` in every reel mode, the nested sequence's name as the clip name, its own time as source timecode (the report says the nest's edit is not in the EDL) | an ordinary clip of that name |
| AAF | a composition mob of its own (not tagged top-level); the nest's clips are source clips that point at it, at its first track of their kind. With embedded or consolidated audio the media inside the nest is prepared too (`NestNeeds::Inside`) | a sequence the clips use, read once however many clips use it |
| OMF | the nested sequence's sound, mixed by the engine with what is on the clip (`NestNeeds::Render`), as one clip named after the sequence. Without that essence: a gap, and the report names the sequence | media in the document |

A sequence that claims to be inside itself (a damaged project or file) is a gap with a report
entry in both directions; nothing recurses without a bound.

The AAF reader also accepts Premiere Pro's layout of a composition: all video tracks in ONE slot
(a nested scope with a segment per track, lowest first), and "top-level" tagged on nested
compositions too (the top-level ones are those no other composition uses).

## Graphics and adjustment layers

No format here has an equivalent of a FilmCraft graphic (title) clip or an adjustment layer, and
none of the exports brings one back. Each such clip is named in the export `Report` as a warning
(`graphic clip "Title" at frame 48 …`, one line per clip), with what was written instead:

| Format | Written as | On import into FilmCraft |
|---|---|---|
| FCP7 XML | a clip item without media (its layers as FilmCraft filter ids) | not read back; the import report names the skipped clip item |
| FCPXML | a clip without media | not read back |
| OTIO | a clip with a `MissingReference` (effects in the `filmcraft` metadata) | offline media |
| EDL | an ordinary event with the reel the reel mode gives | an ordinary clip |
| AAF | a gap | nothing |

OMF carries no video at all.

## Tests

- `src/otio.rs` (unit tests): OTIO repeats a nested sequence for every use, so compound clips that each hold
  several uses of the next are exponential (a 3 KB FCPXML nested 12 deep made the export run for minutes and grow to
  gigabytes). After 25 000 clips written inside nested sequences the rest are gaps, with one warning; an ordinary
  project is far below that and unchanged.
- `tests/aaf_omf.rs`: AAF round trips at 25, 29.97 DF, 23.976 and 59.94 DF (clips, gaps,
  two-sided and one-sided transitions, links, markers, start timecodes, constant and keyframed
  gain, media markers and timecode); 512-byte sectors; breakout to mono; embedded trimmed audio
  (sample data and source offsets); separate consolidated files with a video mixdown; OMF round
  trips with embedded audio, separate AIFF files and breakout; empty sequences; truncation and
  random corruption never panic. Nested sequences: AAF round trips as compositions (nests in
  nests, a nest used twice, another frame and sample rate, breakout to mono), OMF with the
  rendered sound, the audio needs of nests, a sequence inside itself.
- `src/fcpxml.rs` (unit tests): a `<format>` whose `frameDuration` has a zero or negative part (`100/0s`,
  `0/100s`, `-100/2500s`) gets the default frame rate and an `invalid frameDuration` warning in the report
  instead of a zero rate, which made the export divide by zero once the sequence had a start timecode or a marker.
- `tests/uncarried_clips.rs`: every format's export report names each graphic clip and adjustment
  layer once, as a warning; a sequence without them reports nothing; what a re-import gives back
  matches the report; the FCP7 XML import names a clip item whose file is not defined.
- `tests/rates.rs`, `src/common.rs` (`rates`), `tests/fcp7.rs`: importers accept frame rates up to 1 000 000 per
  second (above video rates and OTIO audio sample rates). An FCP7 `timebase` is clamped to it, an OTIO rate beyond it
  uses the default, and a sequence or media rate beyond it (an FCPXML `frameDuration` of `1/9223372036854775807s`)
  is reset to the default with a warning: such a rate overflowed the frame arithmetic of every export. Sequence and
  media start timecodes beyond 360 000 000 000 frames are reset the same way (`absurd_start_timecode_is_bounded`).
  AAF and OMF imports run the same pass.
- `src/lib.rs` (`sequence_time_tests`), `tests/fcpxml.rs` (`clips_past_the_supported_time_range_are_left_out`):
  every import (the text formats, AAF and OMF) keeps its sequences within the time range a saved project can be
  opened with. Marks and a work area outside it are cleared, a clip, transition or caption that runs past it ends
  there, and one that starts outside it is left out (with the transitions into and out of it), with one warning per
  sequence. Before, an FCPXML clip at `offset="10000000s"` imported silently and the saved project no longer opened.
- `src/aaf/tests.rs`: written files checked against the required properties of every class
  (and against the class model the file's meta-dictionary declares: every property written is
  defined on its class or an ancestor, every required one is present, every type, class and weak
  reference target path resolves from the root, and parameter definitions name their values' type)
  written (Header, Identification, Mobs, slots, components, descriptors), weak references
  resolving into the dictionary, source clips resolving to mobs and slots, the Edit Protocol
  transition rules and sequence length arithmetic; every stored form round-trips through the
  container; a file rewritten into Premiere Pro's layout (video tracks as layers of one slot,
  nested compositions tagged top-level) reads back as the same edit; mixed-rate clip starts on
  disk and read back from our own, another application's and an older FilmCraft file; master
  names on unnamed clips; relative locator URLs; flattened selectors and nested scopes reported.
  Audio sample rates: an edit whose sound slots run at the picture rate takes the rate most of its
  sound media play at; a WAVE or AIFC descriptor's summary (RIFF, RF64 or BW64, the format chunk
  alone) gives its media's rate; a whole rate stored unreduced (88200/2) is 44.1 kHz on a slot or
  a descriptor; a picture-rate SampleRate (30000/1001) or a nested sequence's assumed rate does not
  vote; with no rate anywhere 48 kHz is assumed and the report says so (craft-libs, AV389).
- `src/common.rs` (`scaled_saturates`) and `tests/edl.rs`: a duration read from a file times an integral speed saturates
  instead of overflowing (an EDL with a record-out timecode of 2147483647 hours and an `M2` speed change panicked).
- `src/omf/tests.rs`: the Bento label and TOC, the required properties of every OMF class
  written, reference resolution, embedded WAVE data, sequence lengths in samples.
- `tests/fcpxml.rs` (`a_time_map_with_no_time_between_its_ends_imports_at_normal_speed` and its neighbours): an
  FCPXML `timeMap` whose first and last points share a time gave the clip an infinite speed, which the saved project
  wrote as `null` and could not open again. It imports at normal speed with a warning; a speed that rounds to zero is a
  freeze frame (craft-libs d5d4481f4, AV479).
- `tests/fcpxml.rs` (`filter_values_and_linked_audio_filters_survive_fcpxml`, `invalid_filter_values_leave_catalog_defaults`):
  FCPXML filters keep their Choice, Bool, Text and Color values as well as numbers, in the catalog's type for each
  parameter; values the catalog does not declare are not written. Linked audio written in its video clip's element
  keeps its filters (they were dropped). A value that is not of its parameter's type (`NaN` and `inf` numbers, a
  choice past the list, a colour channel outside 0..1) leaves the default; export clamps colour channels to 0..1 so a
  tint a hair out of range still reads back (craft-libs 38b2bd153, a0405b1ed, AV480).
- `tests/fcp7.rs` (`transition_defined_clip_edges_come_from_the_neighbouring_transition` and the four after it): a
  clip item edge of -1 beside a `transitionitem`, as Premiere and Resolve write a clip under a transition, is the
  transition's cut, and the source moves on by the handle (at the clip's speed, against its direction when reversed).
  Before, clips with both edges at -1 were skipped with their dissolves. A source span over the whole transition,
  within a frame plus 1/900 (29.97 in 30), is no change of speed; a clip left with no length is reported as skipped
  (craft-libs 786d17c3f, 3c1599349, f3c1c68e9, f9fa1467f, 6fd80b892, AV481).
- `src/xml.rs` (`child_f64_reads_finite_numbers_only`), `tests/fcp7.rs` (`numbers_that_are_not_finite_do_not_reach_the_project`),
  `tests/fcpxml.rs` (`adjustment_values_that_are_not_finite_do_not_reach_the_project`): numbers read from FCP7 XML
  and FCPXML adjustments are finite or absent. `NaN`, `inf` and `1e309` parse as numbers, so an FCP7 Time Remap speed
  of `NaN` gave the clip a NaN speed and the saved project could not be opened again. A finite value that overflows
  once scaled (a pan of `1e307`, a colour channel of `1e300`) stays finite too (AV482). A parameter's value that is
  not finite takes the parameter's own default and the report says so: read as 0, a scale of `NaN` made the clip
  invisible (AV641).
