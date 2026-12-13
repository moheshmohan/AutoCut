# filmcraft-captions

Caption files and caption burn-in for FilmCraft (layer L2: depends on `filmcraft-time`,
`filmcraft-color`, `filmcraft-project`, `filmcraft-text` and `roxmltree` for TTML).

The caption *model* (caption tracks in a sequence, captions, track style) lives in
`filmcraft-project` (`caption.rs`) because it is part of the `.fcproj` document. This crate reads
and writes caption files, converts them to and from caption tracks, and draws captions.

## Formats

| Format | Read | Write | Notes |
|---|---|---|---|
| SubRip `.srt` | yes | yes | BOM, UTF-16, Windows-1252 fallback, CRLF/CR, missing or wrong indexes, `,` or `.` milliseconds, 1–9 fraction digits, missing hours, SSA coordinates, cues not separated by blank lines. Inline tags are kept as text. |
| WebVTT `.vtt` | yes | yes | Cue identifiers, cue settings (verbatim), a leading `<v Speaker>` voice span (as the caption's speaker) and STYLE / REGION / NOTE blocks are kept. A missing `WEBVTT` signature is tolerated. |
| Scenarist SCC `.scc` | yes | yes | CEA-608 at 29.97 fps, drop-frame or not. Reads pop-on, roll-up and paint-on (channel 1); writes pop-on. |
| MacCaption MCC `.mcc` | yes | yes | One SMPTE ST 334-2 caption distribution packet (CDP) per frame carrying caption data, omitting empty frames (or on every frame, on request), in MacCaption's hex text with letter abbreviations. Writes 29.97 fps (`30DF` / `30`) with CEA-608 field 1 (the SCC schedule) **and** CEA-708 service 1 (two-window pop-on emulation). Reads CEA-608 field 1 when present, else CEA-708 service 1; time code rates 30DF, 30, 60DF, 60, 25, 24, 50. |
| EBU STL `.stl` | yes | yes | EBU Tech 3264-E: GSI block + 128-byte TTI blocks, `STL25.01` (25 fps) or `STL30.01` (read/written as 29.97 fps, non-drop labels), ISO/IEC 6937 Latin text (accents as diacritic + letter), italics / underline codes as `<i>` / `<u>`, extension blocks for long subtitles, start-of-programme (TCP) subtracted. |
| TTML `.ttml` (IMSC1) | yes | yes | Writes the IMSC1 Text profile (TTML2 namespaces) with the track's language as `xml:lang` (read back on import): `<p>` per cue, `<br/>`, styled `<span>`s for `<i>` / `<b>` / `<u>`, `ttm:agent` speakers, exact frame times (`123f`) at the sequence rate. Reads any TTML (TTML1, TTML2, the 2006 `ttaf1` drafts): clock / frame / offset / tick times, `dur`, nested time containers (`body` / `div` begins offset and ends clip their contents; `seq` containers are read as `par` with a warning), timed spans, referenced styles. |
| DFXP `.dfxp` | yes | yes | TTML1 with the DFXP presentation profile; clock times in milliseconds (frame-exact after `snap_to_frames`). |
| Advanced SubStation Alpha `.ass`, SubStation Alpha `.ssa` | yes | `.ass` | See [ASS / SSA](#ass--ssa). Times in centiseconds (frame-exact up to 60 fps after `snap_to_frames`). |

### ASS / SSA

Reading maps the script, field by field through each section's `Format` line (the format's
default order when it has none):

- **`[Script Info]`:** `PlayResX` / `PlayResY` (384 × 288 when both are missing; one derived from
  the other when only one is given). Sizes and margins are scaled from the script's height to the
  1080-line units of the track style.
- **`[V4+ Styles]` (ASS) / `[V4 Styles]` (SSA):** the style most dialogue lines use becomes the
  track style: font, size, primary colour (`&HAABBGGRR`, or SSA's decimal; ASS alpha `00` is
  opaque), alignment (numpad 1–9; SSA's legacy 1–3 / 5–7 / 9–11), vertical margin, outline width
  and colour, and the opaque box of `BorderStyle=3` (drawn in the outline colour) as the
  background box. Bold / italic / underline of a line's style become `<b>` / `<i>` / `<u>`.
- **`[Events]`:** `Dialogue` lines (start, end, style, `Name` as the speaker, `MarginV`, text).
  `Comment`, `Picture`, `Sound`, `Movie` and `Command` events and the `[Fonts]` / `[Graphics]` /
  editor sections are skipped. Lines that share both times merge into one caption.
- **Text:** `\N` and `\n` are line breaks, `\h` a no-break space; `{\b1}` / `{\b0}` (and weights),
  `{\i…}`, `{\u…}` become tags and `{\r}` resets them; `{\an8}` / `{\a6}`, another style's
  placement, a line's own `MarginV` and `{\pos(x,y)}` (or the start of `\move`) become WebVTT cue
  settings (`line:N%[,center|end]`, `position:N%`, `align:`), which burn-in and WebVTT export
  honour. Other overrides (colours, fades, `\t`, karaoke, clips) and `{comments}` are removed;
  drawings (`{\p1}` … `{\p0}`) are dropped; an unterminated `{` stays as text.
- **Hostile input:** a BOM, CRLF, missing sections or Format lines, malformed fields and huge
  numbers never panic (play resolutions above 100 000, sizes, outlines, margins and positions are
  bounded); a bad line is skipped with a warning (at most 64 kept, the rest counted); caption text
  is capped at 16 KiB.

Writing produces ASS v4.00+ at 1920 × 1080 with one `Default` style from the track style (its
background box as `BorderStyle=3`), times in centiseconds, `<i>` / `<b>` / `<u>` as overrides,
the speaker as `Name`, and `line` / `position` / `align` cue settings as `\an`, `MarginV` or
`\pos`. Characters the format cannot carry change: `{` `}` become `(` `)`, a backslash before
`N`, `n` or `h` becomes `＼`, commas in font and speaker names become spaces.

All cue times are exact `Tick`s. Milliseconds convert exactly (1 ms = 254 016 000 ticks); SCC
frames map through `FrameRate::FPS_29_97`. `Document::snap_to_frames` snaps cues to a sequence's
frame grid (the engine does this on import) and removes overlaps.

SCC and MCC time codes count from `Document::start_timecode`, the label of time zero read as a
time (`label_time`): the writers start at the 29.97 frame with the same label, so a sequence
starting at 01:00:00:00 at 25 fps writes 01:00:00;00 (drop-frame) or 01:00:00:00. The readers note
the rate and drop-frame mode of a file's labels in `Document::labels`, and `Document::count_from`
counts the cues back from a start time code when every cue is at or after it. The engine passes
the sequence's start timecode (`captions.export`, and the timecode of the range's first frame for
export sidecars) and counts imported files from it (`captions.import` reports
`fromStartTimecode`).

### TTML tick timing

When `ttp:tickRate` is omitted and `ttp:frameRate` is present, tick offsets use the effective
frame rate (`frameRate` times `frameRateMultiplier`) times `subFrameRate`. The rate stays
rational, so a 30-tick offset at 30 times 1000/1001 fps is exactly 1.001 seconds. An explicit
`tickRate` takes precedence; without `frameRate`, the default is one tick per second.
This follows [W3C TTML1, third edition (2018), §6.2.10](https://www.w3.org/TR/2018/REC-ttml1-20181108/#parameter-attribute-tickRate).

### TTML speaker metadata

TTML and DFXP exports define each distinct speaker label once in the document head and refer to
it with a stable, unique `ttm:agent` ID. Names are XML-escaped full-name text with preserved
whitespace; punctuation, Unicode and literal underscores survive a round trip. Agent type is
`other` because a caption's speaker label does not say whether it denotes a person or a group.

On import, agent definitions directly under `head` or `head/metadata` resolve paragraph and timed
span speakers. Speaker metadata uses the standard TTML namespace or the April and October 2006
TTaf1 draft namespaces. Agent IDs use `xml:id`, except in the April draft, which uses unqualified
`id`. Agent definitions from unrelated application metadata are ignored. Recognized `ttm:agent`
attributes take precedence over the legacy local-name `agent` fallback. A full name is preferred,
otherwise the first nonempty name (or an explicitly empty name) is used. Multiple agent references become one display label, joined with `, ` in
reference order; the project does not retain the individual agent identities. Older FilmCraft
files without agent definitions remain readable through the previous underscore-to-space
fallback. Other agent metadata, including actor relationships, is not retained.

This mapping follows [W3C TTML1, third edition (2018), §§12.1.5–12.2.1](https://www.w3.org/TR/2018/REC-ttml1-20181108/#metadata-vocabulary-agent).
The [April 2006 TTaf1 draft, §§7.2.1 and 12.1.5–12.2.1](https://www.w3.org/TR/2006/WD-ttaf1-dfxp-20060427/)
defines its earlier metadata namespace and agent ID form.

### TTML cue identifiers

TTML and DFXP writers keep valid explicit cue IDs verbatim unless a style, region or earlier cue
already uses them. Missing, invalid or repeated IDs receive deterministic replacements that also
avoid valid IDs on later cues. Emitted cue, style, region and speaker IDs are unique across the
document. Unicode spelling is preserved without normalization.

Identifier validation follows the `NCName` production in [Namespaces in XML 1.0, third edition
(2009), §3](https://www.w3.org/TR/2009/REC-xml-names-20091208/#NT-NCName), using the character
ranges in [XML 1.0, fifth edition (2008), §2.3](https://www.w3.org/TR/2008/REC-xml-20081126/#NT-NameStartChar).

### TTML text

The writers drop characters XML 1.0 forbids (C0 controls other than tab, line feed and carriage
return, U+FFFE, U+FFFF) instead of writing an unreadable file. Only a well-formed tag in cue text
is markup (a `>` inside a quoted attribute value does not end it), so `1 < 2 and 3 > 2` keeps its
middle. On import only XML whitespace collapses (a no-break space or U+3000 is content), and a line
break at the start or end of a cue is kept.

### TTML inherited text styles

On import, italic, bold and underline styles from `<body>`, `<p>` and timed `<span>` roots appear in
the cue text as balanced `<i>`, `<b>` and `<u>` tags. Descendant overrides and explicit
`normal` / `noUnderline` resets are kept, and `inherit` restores the parent value. Styling
attributes are read from the TTML styling namespaces (and those of the 2006 drafts), with
unqualified attributes as a compatibility fallback; other namespaces are ignored, and only `style`
elements in a TTML content namespace (by `xml:id`, else an unqualified `id`) and the unqualified
`style` attribute count. Named-style chaining and `xml:space="preserve"` are not supported. The
inline text collector does not recurse. Content style inheritance follows [W3C TTML1, second edition
(2013)](https://www.w3.org/TR/2013/REC-ttml1-20130924/#semantics-style-inheritance-content).

### Literal text and style markup

Cue text combines style tags with character entities, as WebVTT does. The TTML and EBU STL
readers keep a literal `<` as `&lt;` (TTML also a literal `&` that would read as an entity, STL
every `&`, as `&amp;`), so it never turns into a tag. The TTML and STL writers decode the eight
entities `filmcraft_project::entity_at` knows: `&amp;`, `&lt;`, `&gt;`, `&nbsp;`, `&quot;`,
`&apos;`, `&lrm;` and `&rlm;`; other named entities and numeric references stay literal. The SRT
writer keeps stored entities next to real style tags, so a reimport does not turn a literal
bracket into markup. `plain_text` (burn-in, CEA-608) decodes them.

### SRT and WebVTT text

An SRT text line that reads as a timing line (`9:00 --> 10:00`) is written with a leading
zero-width space, which the reader removes, so the cue is not split. In WebVTT a literal `-->` in
cue text is written `--&gt;`, and a literal `--&gt;` gains one `amp;` level, so the escape is
reversible. A speaker name is written with `›` (U+203A) for `>` and a space for a line break, and
a name ending in `-` gets a space before the voice tag's `>`.

### SCC writer

Each caption is sent as a pop-on load (RCL, ENM, then per row a preamble address code and tab
offset for centring, then text; control codes doubled) into non-displayed memory, followed by End
Of Caption exactly on the caption's first frame. The load is placed in the latest run of free
frames before the caption, so back-to-back captions load while the previous one is on screen; the
load may pause around the previous caption's erase (doubled control codes stay adjacent), so a
caption that closely follows another is not delayed. An
Erase Displayed Memory clears the caption at its out point unless the next caption replaces it.
Text is wrapped at 32 columns, bottom-aligned (last row 15) and centred. Characters come from the
608 basic, special and extended sets (extended characters are preceded by a basic fallback
character, as the standard requires); others are dropped. If there is no room to load a caption
before its in point (for example a caption at 00:00:00:00), it appears as soon as it is loaded.

The reader ends a cue at every End of Caption, so neighbours with the same text stay separate
cues. Paint-on (Resume Direct Captioning) text arrives two characters a frame: text added after
the text shown, and an extended character replacing its fallback, stay one cue from the first
characters; a correction (backspace, delete to end of row) starts a new cue. A code word must be exactly four hex digits and an MCC time code field ASCII digits (a sign
is refused).

### MCC writer

The writer merges the scheduled CEA-608 and CEA-708 frames in timestamp order. Frames without
caption data are omitted, including during a displayed caption; its explicit erase/hide command
still lands at its out point. CDP sequence counters advance per emitted packet, wrapping at 16 bits.
Export work and output size therefore follow the scheduled caption data, not the time between
cues or their duration (#2811).

For consumers that need a packet on every video frame (SDI, frame-wrapped MXF with a SMPTE 436M
track), `WriteOptions::every_frame_until` also writes one on every frame without caption data,
from the start to that time: CEA-608 null pairs and CEA-708 padding; caption data after it (the
last caption's erase at its out point) is written as usual. The packets are 29.97 fps, so they
line up with the video only at that rate. It is off by default, covers at most 24 hours
(`mcc::MAX_PADDED_FRAMES`), and can be streamed (`write_to`, `mcc::write_padded_to`). Such a
file has no frames before frame 0 to load a caption in, so a first caption that starts too soon
to be loaded before it is painted on (RDC) from its start frame when that shows it sooner: it
used to show about 33 frames late for 46 characters (`tests/mcc_padded_start.rs`).
`captions.export {everyFrame: true}` pads an MCC export to the sequence's end and warns when the
sequence is not at 29.97 fps.

Each CEA-708 window load deletes the window and defines it anew (DeleteWindows before
DefineWindow, in place of a ClearWindows after it): a window made anew is empty with the pen at
its top left in any decoder, for the same number of bytes, so cue timing is unchanged.

Regression tests cover sparse output, both caption streams individually and together, drop-frame
and non-drop timecodes, exact cue round trips, and timestamps near the tick storage limit.
An external FFmpeg 9.0.2 decode of the two-cue regression fixture preserved text and all four
timestamps (2.002–4.004 s and 120.120–122.122 s); the combined-stream export has 29 data lines,
down from 3,614. No media fixtures are committed.

## Burn-in

`burn::render_caption` lays out a caption with the track style (font size relative to a 1080-line
frame, colour, background box, outline, alignment, top/middle/bottom anchor and margin; WebVTT
`line:N%` (with the `,start` / `,center` / `,end` line alignment), `position:N%` and `align:`
settings override them), wraps lines to 90% of the frame width and
rasterises it to a small premultiplied linear-light RGBA overlay. `filmcraft-render` composites the
overlays of visible caption tracks over the finished frame (Program monitor and export burn-in).

Text is set in **Inter SemiBold** (`assets/fonts/Inter-SemiBold.ttf`, SIL OFL 1.1, attributed in
`ATTRIBUTION.md`) by the `filmcraft-text` engine: shaped with kerning and ligatures, bidi-ordered,
and drawn from its sub-pixel positioned glyph cache.

Specifications used: SMPTE ST 334-2 (CDP structure), CEA-608 / CEA-708 (public descriptions of
the caption commands), the MacCaption MCC format description (line syntax and abbreviations),
EBU Tech 3264-E (1991), ISO/IEC 6937, W3C TTML1 (2nd ed.), TTML2 and IMSC 1.1, the public
SubStation Alpha v4.00+ script format description (sections, Format lines, styles, events,
colours, alignment) and the published override-tag reference. No other implementation's code
(libass, VSFilter, Aegisub…) was consulted.

## Tests

- Unit tests per module (timestamps, decoding, sloppy SRT, WebVTT blocks and voices, CEA-608
  tables, PAC round trips, known SCC pop-on, paint-on and roll-up streams, layout).
- `tests/roundtrip.rs`: property tests — SRT (also with BOM + CRLF), WebVTT (ids, speakers,
  settings, STYLE blocks), SCC and MCC (drop-frame and non-drop, gaps and back-to-back captions;
  MCC also through CEA-708 alone), EBU STL (25 and 29.97 fps, accents, extension blocks), TTML
  (23.976 / 25 / 29.97 / 59.94, ids, speakers) round-trip frame-exactly; DFXP round-trips after
  snapping to frames; ASS round-trips frame-exactly at 25 fps with speakers, italics, placements
  and the track style; readers never panic on random bytes (also a valid STL header followed by
  random blocks, random MCC lines and random ASS dialogue text); SRT → VTT → SCC keeps text and
  frames; a tight pop-on load crosses the previous caption's end; back-to-back one-frame CEA-708
  captions keep their frames.
- `tests/ttml_cue_ids.rs`, `tests/ttml_text.rs`, `tests/ttml_styles.rs`, `tests/literal_text.rs`:
  TTML cue IDs, forbidden characters and literal brackets, inherited styles and namespaces, and
  literal text beside style tags in TTML, SRT and STL (ported with craft-libs 86e59ebc08 and
  fdbb9c2471).
- `ass.rs` unit tests: real-world-shaped ASS and SSA scripts written in the test (styles, BOM +
  CRLF, editor sections, comments, overrides, drawings, simultaneous lines), missing sections and
  Format lines, hostile input (huge numbers, unterminated braces and parentheses, 1 MB lines,
  10 000 bad lines) under `catch_unwind`, and the writer.
