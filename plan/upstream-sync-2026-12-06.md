# Upstream sync, 2026-12-06

Upstream FilmCraft `d69e50cb1..8a88f5472` (11 non-merge commits) and craft-libs
`446a96ade..64453af77`, reviewed and ported in the upkeep lane from `6c87ef6e6`. As before, AutoCut
merges nothing from upstream and sends nothing back: fixes and features are cherry-picked or
ported, and every AutoCut function, command, test and behaviour is kept (upstream's tests are
adjusted to the fork's code, not the other way round).

**The next upstream review starts at `8a88f5472`; the next craft-libs review starts at `64453af77`.**

## Upstream FilmCraft (`d69e50cb1..8a88f5472`)

| Commits | What | Taken |
|---|---|---|
| `cd2ccadcd` | Apply Video / Audio Transition (Cmd+D / Shift+Cmd+D) on a selection that includes a locked track refuses the whole command instead of half-applying it (#1124) | Cherry-picked cleanly, AV271 |
| `1ed21f1ca`, `2aa5d8527`, `b74f110ae` | Unlink from Cmd+L, Clip ▸ Link or the clip menu keeps only the clicked clip of each broken link selected (in the UI, not in `clip.link`), without bringing back grouped partners or dropping selected captions; Clip ▸ Link says Unlink when any selected clip is linked (`commands::link_unlinks`) | Ported as one net change, AV272 |
| `e648f55bb`, `a317665f5`, `241bdf53a`, `fa0463e6d`, `2ba70d006` | #4296: on macOS the drop point of a Finder drag comes from Quartz (`CGEventGetLocation`) in points, divided by the UI zoom, so files land on the timeline at the cursor | Ported, AV273 |
| `4a24e2004`, `59bde741c` | Project-folder converter (#1049): recover historical cuts from schema 19 project folders | Skipped: the fork does not have the converter (it depends on `craft-fcproj-format` in craft-libs) |

How the conflicts were resolved:

- AV272: the fork's Timeline clip menu is in `crates/ui-egui/src/panels/timeline.rs` (upstream:
  `panels/timeline/interact.rs`), and its menu dispatcher is `menus::invoke` (upstream:
  `invoke_command`). Upstream's UI tests live in `tests/it/unlink_ui.rs`; the fork keeps its own
  `tests/unlink_ui.rs` binary, so the six new tests went there, with `exec`, `click` and `sorted`
  added to its `Driver`. The menu-label test went into `menus.rs`'s `parse_shortcut_tests`, as
  upstream. The fork has no group selection (`timeline.select` expands links only), so the
  grouped-pair tests guard the narrowing against it rather than exercise a difference today.
- AV273: the fork's drop code is in `crates/ui-egui/src/lib.rs` (upstream: `app/input.rs`,
  `hooks.rs`) and has no native secondary windows, so `os_drop_pointer` takes no `last` position;
  the fallback to egui's last pointer is unchanged. The unsafe block stays in
  `crates/platform/src/cursor.rs` with a SAFETY comment; no new dependency. A UI test was added
  (`os_cursor_hook_in_points_places_the_drop_on_a_2x_display`).
- Fork-only code: for every conflicted file, the `fn` and `#[test]` names before and after the
  port were compared. None was removed.

## craft-libs (`446a96ade..64453af77`)

46 non-merge commits touch the paths reviewed: `crates/video`, `audio`, `media`, `captions` and
`timeline` (25), plus `text`, `font-catalog` and `geom` (21). The full table is
[upstream-sync-2026-12-06-craft-libs.tsv](upstream-sync-2026-12-06-craft-libs.tsv).

**How the diffs were read.** The read-only clone (`target/craft-libs-ro`) is a `blob:none` partial
clone: its commits and trees are local, the file contents at `446a96ade` are local, but the file
contents these 46 commits wrote were not, and the lane ran without network. (The lane read the
clone through a bare local copy in its own target folder, because its sandbox refuses `git -C`
outside the worktree; the clone itself was not changed.) The first pass (AV294–AV297) was
therefore judged from commit messages, craft's code before each change and the fork's code. The
main session then fetched the contents and wrote the 25 commits on `crates/video`, `audio`,
`media`, `captions` and `timeline` as `git format-patch` files into the lane's target folder; the
lane read every diff, checked AV294–AV297 against them in follow-up commits under the same ids,
and ported the three that were waiting for their diffs (AV298–AV300). The 21 `text`,
`font-catalog` and `geom` commits were judged by the files they touch.

### Ported

| craft-libs | Crate | Fix | Fork file | Id |
|---|---|---|---|---|
| `1df87f3a2c` | mpegts | An `MPEG_program_end_code` that ends the file exactly is read as one. Checked: the fork's `packet_len` needed six bytes, so it counted a resync and every such program stream warned "resynchronised 1 time(s)". The diff makes the same change; its three tests were taken too. | `crates/mpegts/src/ps.rs` | AV294 |
| `449d85a785`, `a874d57f45` | interchange | An FCPXML asset with neither `hasVideo` nor `hasAudio` and an audio extension is audio (it had no kind, and its clips left the timeline); an explicit `hasAudio="0"` stays authoritative; `ac3`, `eac3`, `ec3` are audio extensions (FCP7 import too). Checked: the fork's `asset()` set only `has_video` from the extension. The diffs match; their FCPXML and FCP7 tests were taken too. | `crates/interchange/src/fcpxml.rs`, `common.rs` | AV295 |
| `d221844ece` (Opus part) | ogg, codecs | A granule position jump past what the file can hold is damage, not silence: after `OpusTiming::of`, `bound_gaps` lets the gaps hold one longest packet's samples per byte of the file; a larger jump moves the packets from it on back to follow the packet before, and the end trimming behind it is kept. `OggSource` applies it with the file's size and logs a warning. Checked: the fork's `OpusTiming` trusted any forward discontinuity, so one damaged granule could make a few-KiB file hundreds of days long. The first AV296 commit, written without the diff, put a budget per byte of the stream's packets inside `OpusTiming` and lost the end trimming behind a jump; the follow-up takes craft's design. | `crates/ogg/src/lib.rs`, `crates/codecs/src/ogg.rs` | AV296 |
| after `cf836e46e8`, `3f757e6d9d` | ogg | The fork's own bug, found while checking these: one raised first-page granule made a whole Ogg Opus file zero-length (every later packet fell before the start). The second page with a granule now shows a raised first one, which is placed to end where the second page starts (before a last page: from 0). Checked against the diffs: the same two rules as craft's Vorbis `granule_starts`; craft's Opus timing does not have them. | `crates/ogg/src/lib.rs` | AV297 |
| `b032f1734a` | mxf | Avid's camera DNxHD picture element (`06 0E 2B 34 01 02 01 01 0E 04 03 01 15 01 06 01`) is essence, so camera-original DNxHD OP-Atom files open with their picture; neighbouring private keys still are not. Checked: the fork's `classify` was craft's before the fix. | `crates/mxf/src/klv.rs` | AV298 |
| `d275d3ac6b` | opus | A packet whose TOC reads but whose framing is malformed is concealed at its TOC's length (capped at 120 ms), not at the last packet's. Checked: the fork's multistream `packet_duration` was craft's before the fix, and the fork's `PacketDecoder` conceals every failed Opus packet through it (Ogg, MP4, Matroska). | `crates/opus/src/multistream.rs` | AV299 |
| `bdf0d5a9c2` (Opus parts) | ogg, codecs | `OpusTiming::of_with_durations` takes each packet's duration from the reader: `OggSource` gives a packet with no TOC duration the previous packet's (20 ms before any), the length it is concealed at, so the packets before it on its page no longer move late. `bound_gaps` moves a packet that falls before the end of the one before it forward to that end, so no two packets overlap. The rest (an end-of-stream check after a seek, Vorbis tests) is craft-audio's reader. | `crates/ogg/src/lib.rs`, `crates/codecs/src/ogg.rs` | AV300 |

### Already in the fork, or not applicable

- ProRes terminal alpha differences (`990c3c9f84`, #4653): checked against the diff. craft's
  decoder demanded a run flag after the difference that fills a slice, and the fix stops once the
  slice is full; the fork's `decode_alpha` already stops there (and fills a short stream with the
  last value), so it never had that check.
- Lost Ogg page (`802bddbb24`), Opus half: checked against the diff. craft's reader advanced by
  the decoded frames; the fork's `OggSource::audio` writes each packet at `OpusTiming::starts`
  into a zeroed window, so a lost page was already silence with the audio after it in place.
- Captions (`912cbcc821`, `7351114bf3`, `56c2c50e33`): the fork has no MPL2 or VPlayer writer, and
  its millisecond (SRT, VTT) and centisecond (ASS) clocks already round half-up in i128 from a
  tick clamped at 0.
- The Ogg Vorbis series (`d7f0024c30`, `f738f32642`, `a850991872`, `cf836e46e8`, `3f757e6d9d`,
  `ef1324bc0b`, `78f8987e00`, and the Vorbis halves of `d221844ece` and `802bddbb24`): it is built
  on craft-audio's new native Vorbis decoder and `VorbisTiming`, which places packets from each
  mode's block size. The fork decodes Ogg Vorbis whole with the bootstrap decoder and trims by the
  first and last granules only, so seeks are exact and a raised first-page granule cannot empty a
  file. Taking the series needs a native Vorbis decoder and block-size timing: the redesign
  already deferred with the streaming Ogg probe (`dca152c77e`). Skipped.
- Test-only: `1c4afa8597`, `8ba42e96f5`, `c7a4e347e2`, `af4d5ccf50`, `ca41537930`, `ed38aa2785`.
- `crates/text`: every change is in craft-text's `ui` module (Character, Paragraph and Format
  Text controls, editor Page keys, the spelling language label); the fork's `crates/text` has no
  UI. `font-catalog`: a craft crate the fork does not use (its fonts are `crates/text/src/fonts.rs`).
- `crates/geom` (the vector kernel, including `d08d5a01b9`'s hostile-input bounds and
  `7f60178e5d`): the fork's `crates/geom` is a small affine crate with none of that code.

### Found in the fork

- Ogg Vorbis after a lost page: `decode_vorbis` appends decoded samples and ignores the granules
  between the first and the last, so the audio after a lost page plays early by the lost length.
  A fix places each page by its granule (silence where a page's granule is ahead of the decoded
  samples, bounded by `bound_gaps`). Not done in this lane.
- An Ogg Vorbis stream whose only audio packet is the first (it decodes to nothing) opens as
  zero-length media instead of failing with "stream contains no audio".

## Results

Lane commits (part 1, written and committed unbuilt; ids AV271–AV274 and AV294–AV309):

| Commit | Id | What | Source |
|---|---|---|---|
| `aa2f847a7` | AV271 | Transitions are not applied when the selection includes a locked track | `cd2ccadcd` |
| `78c8958d1` | AV272 | After Unlink the clicked clip stays selected alone; Clip ▸ Link says Unlink | `1ed21f1ca`, `2aa5d8527`, `b74f110ae` |
| `e30d256ce` | AV273 | Finder drops land on the timeline at the cursor on macOS | `e648f55bb`, `a317665f5`, `241bdf53a`, `fa0463e6d`, `2ba70d006` |
| `c5e2e1186` | AV294 | A program end code at the very end of an MPEG-PS file is not damage | craft-libs `1df87f3a2c` |
| `12fae69e0` | AV295 | FCPXML audio files without media flags import as audio | craft-libs `449d85a785`, `a874d57f45` |
| `4236ff0d9` | AV296 | A damaged Ogg Opus granule cannot make a small file months long | craft-libs `d221844ece` (Opus part) |
| `919996db8` | AV297 | One raised first-page granule no longer silences an Ogg Opus file | the fork's own (after `cf836e46e8`, `3f757e6d9d`) |
| `22636a769` | AV298 | Avid camera DNxHD pictures in MXF count as essence | craft-libs `b032f1734a` |
| `659c6c7db` | AV299 | A malformed Opus packet is concealed at its own TOC length | craft-libs `d275d3ac6b` |
| `295cec3b0` | AV296 | Bound Ogg gaps as craft does: by the file's size, keeping end trimming | craft-libs `d221844ece` (checked against the diff) |
| `e43a7cfda` | AV300 | Ogg Opus packets keep their places around damaged audio | craft-libs `bdf0d5a9c2` (Opus parts) |
| `a1c7954a9` | AV294 | Take craft's tests for the program end code at EOF | craft-libs `1df87f3a2c` (tests) |
| `ce31c4dfa` | AV295 | Take craft's tests for audio files without media flags | craft-libs `449d85a785`, `a874d57f45` (tests) |

Unused ids: AV301–AV309 (AV274 is this record's commits).

Build and tests (part 2, 7 December, at `nice -n 19` with two build jobs in the lane's own target
folder): everything passed as written, so no fix commits were needed.

- `cargo fmt --check`: clean.
- Clippy with `-D warnings`: `filmcraft-ogg`, `-opus`, `-mxf`, `-mpegts`, `-platform`, `-codecs`,
  `-interchange` and `-engine` with `--all-targets`; `filmcraft-ui-egui` in the test profile for
  its library and the `unlink_ui`, `timeline_drop_ui` and `scripted` targets only; the
  `filmcraft` app binary. The one new `unsafe` block (the Quartz cursor read) is in
  `crates/platform/src/cursor.rs` with its SAFETY comment.
- Tests, by name: `filmcraft-ogg` library, all 42 (the timing changes touch all of them);
  `filmcraft-opus` multistream (2); `filmcraft-mxf` `camera_picture_element…` (1);
  `filmcraft-mpegts` program end code (4); `filmcraft-platform` cursor (4); `filmcraft-interchange`
  FCPXML and FCP7 audio guesses (4); `filmcraft-codecs` `ogg::` (1) and the `ogg_oracle` ffmpeg
  oracle (5 of 5, fixture generation ignored as usual: Opus and Vorbis lengths and samples still
  match libopus and ffmpeg after AV296, AV299 and AV300); `filmcraft-engine` locked-track
  transitions and the link tests (84); `filmcraft-ui-egui` library `clip_link_menu_label…` and
  `screen_px_tests` (8), `unlink_ui` (all 8), `timeline_drop_ui` `os_cursor_hook…` (2) and
  `scripted` `cmd_d_refuses…` (1).
- `os_cursor_hook_in_points_places_the_drop_on_a_2x_display` was also run once with the host's
  points flag turned off: it fails, so it does catch points read as pixels.
- Not run here: the full `cargo xtask ci` (the main session's gate after merging), the i18n tests
  (no new strings), and the rest of ui-egui's test binaries.

### Behaviour changes

- Cmd+D / Shift+Cmd+D with a locked track in the selection change nothing and say "locked"
  (before, the unlocked part got its transitions).
- After Unlink from Cmd+L, Clip ▸ Link or the clip menu, only the clicked (or right-clicked) clip
  stays selected; `clip.link` through `engine.execute`, the CLI and MCP still leaves the selection
  alone. Clip ▸ Link reads Unlink when any selected clip is linked.
- macOS: files dragged in from Finder are placed on the timeline where they are dropped, and the
  drop preview follows the cursor (before, they were imported to the bin and placed, if at all,
  at a stale pointer position).
- MPEG-PS files ending in a program end code no longer warn about a resynchronisation.
- FCPXML assets of audio files without media flags import as audio; `.ac3`, `.eac3`, `.ec3`
  count as audio in FCPXML and FCP7 imports.
- Ogg Opus: a granule jump larger than the file can hold is taken out (the packets follow on,
  with a warning in the log), packets no longer overlap when granules come back down, a packet
  with no TOC duration takes the previous packet's length, and a raised first-page granule no
  longer makes the file zero-length.
- Opus (any container): a packet with a readable TOC but malformed framing is concealed at its
  own length.
- MXF: camera-original Avid DNxHD OP-Atom files open with their picture.
