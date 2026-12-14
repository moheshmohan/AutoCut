# Upstream sync, 2026-12-13

This sync reviewed upstream FilmCraft `8a88f5472..6e6812107` (1,940 non-merge commits) and craft-libs
`64453af77..6f26f71ad` (3,421; 178 in the crates AutoCut shares, judged one by one).
- The work ran in six lanes from `11cbc7600`, while a channel-wide dub ran on the same Mac, so every
  build ran at the lowest CPU priority.
- As before, AutoCut merges nothing from upstream and sends nothing back. Fixes are cherry-picked or
  ported, and every AutoCut function, command, test and behaviour is kept.
- The per-commit tables are [upstream-sync-2026-12-13-filmcraft.tsv](upstream-sync-2026-12-13-filmcraft.tsv)
  and [upstream-sync-2026-12-13-craft-libs.tsv](upstream-sync-2026-12-13-craft-libs.tsv). In them, T and P
  numbers are FilmCraft takes (applied as they are) and ports (adapted); craft-libs rows are numbered.

**The next upstream review starts at `6e6812107`; the next craft-libs review starts at `6f26f71ad`.**

## What the range was

- **The UI port, #5581 (1,162 of the 1,940 commits).** FilmCraft's whole UI was rebuilt on the shared
  craft framework (series `mp-host`, `M-port`, `sh-*`, `red-app1-*`, `look-fix-*`, `lint-23`, `fix(ui)`).
- **Not taken here.** The user chose a staged adoption: see [ui-upgrade-2026-12.md](ui-upgrade-2026-12.md).
- **The non-UI fixes inside it** were pulled out and ported.

## Ported

| Ids | Upstream | What |
|---|---|---|
| AV302–AV311 | T1, T3, T4, T7, T8, T12, T13–T14 + P40, T15, T16, T17 | Auto-save rotation (data loss), `media.attachProxies` checks, captions follow ripple edits, frame-hold effects, marker CSV and Q/W markers, ducking report, transcript active word and Synchronize, Media Browser hidden files, two speed-ups, tests |
| AV312–AV332 | P2, P8–P10, P12, P14–P16, P18, P29–P31, P35–P37, P43; `d8ff31ff5`, `f3544a40b`, `e8878e439` | `mixer.moveKeyframe` panic. Saves:<br>- through symlinks;<br>- to SMB and exFAT;<br>- Save As rollback;<br>- the CLI lock.<br>Also: export queue and `run`, `jobs.cancel`, transcribing long recordings, frame-hold segments, projects moved away from their media, split points, the full undo history, the subclip cycle bound, NaN recovery in audio effects, gain math, WAV sizes past 4 GiB, Interpret Footage rate for new sequences |
| AV335–AV348 | T9–T11, P6, P7, P11, P17, P38, P39, P41, P42, P44 (part), P32 | Text-to-speech numbers and dates, animated text pixel jump, Lumetri HDR, the export path vs sequence names, macOS file pickers as sheets (a Finder drag aborted the app), the save prompt on New/Open/Demo/Open Recent, subclip Interpret Footage, the Out mark's frame, playback after proxy changes, Auto Reframe effect, an unreadable `active.json` kept aside |
| AV355–AV367 | T5, P3, P4, P19–P22, P26–P28, P33; craft rows 8–9 | AAC 5.1 in MP4, MP2 and DNG budgets, GOP restart, ProRes and full-range colour, HLG gamma, MXF colour labels, 32 H.264 slices, captions past the last clip, 10-bit SDR exports, AAC encoder start/end quality, AAC PCE clicks |
| AV370–AV378 | T6, P23–P25; craft rows 2–6 | Matroska PCM/FLAC/Vorbis timing, cut MP4/MOV and cut fragmented MP4, Matroska long integers, PS/TS resync and split headers, Ogg Vorbis placed by granule. This fixes both Vorbis bugs recorded on 2026-12-06; one Vorbis timing lives in `filmcraft-ogg` |
| AV380–AV395 | T2, P1, P5, P13; craft rows 1, 7, 10–18 | XML escaping, captions burn-in panic, EDL speed overflow, import time limits, font scan FIFO hang, SCC/MCC paint-on, drop-frame labels, ALE, FCP7 links, AAF rates, vendor classes, stereo slots and meta-dictionary, cfb folding. AV395 fixes an FCPXML time overflow the lane found |
| AV396–AV399 | #5010, #5794; craft MP4 fast start and GPU scopes (written from their descriptions; the lane could not read craft-libs) | Approved by the user: a `sequence.inspect` window, MP4 fast start with progress and Stop, a many-file import as one undo step, scopes computed on the GPU with the CPU as fallback |
| AV334 | — | Found while testing AV398: a WAV whose samples repeat the TS sync byte was opened as MPEG-TS |

## Held

- **P34, the Hard Limiter look-ahead.** It changes the limiter that dub mixes use, so it waits for the
  end of the channel dub and the user's OK.
- **Upstream features the user did not choose this round.** See the "Ask the user" list in the FilmCraft
  table: the media-pool generations, the engine snapshot before New/Open, export-queue names, Dolby
  Vision base layers, macOS Finder open, the Home page, transcript and marker search, monitor features.
- **craft-libs capabilities.** `.prproj` import, a DV decoder, Dolby Vision in Matroska, saved waveform
  overviews.

## Skipped

- **The UI port and the UI PRs built on it.**
- **craft-libs pins and moves.** AutoCut has no craft-libs dependency for those crates.
- **Project folders (1049).**
- **Proxy read races built on FileRecord.**
- **Windows/Linux hardware encoders and decoders.**
- **Upstream CI, packaging and docs.**
- **Upstream-only test infrastructure.**
- **Already in AutoCut.**

The tables give the reason per commit.

## Behaviour changes to know

- Saving through a symlink writes the link's target. A dangling link is an error.
- New, Open, Demo and Open Recent ask before dropping unsaved changes in the UI. Over the bridge,
  `command_run` still proceeds but answers `discardedChanges`.
- One `file.import` is one undo step.
- macOS file dialogs no longer block, so `ui.menu.invoke file.open` answers before the user picks.
- Exports:
  - Captions past the last clip no longer lengthen an export.
  - SDR ProRes, APV and DNxHR HQX hold real 10-bit values.
  - MP4 fast start shows progress, and a stopped export leaves no file.
- MXF files with HDR labels, including AutoCut's own, re-import as HDR.
- Imports:
  - AAF imports may come in at the file's own sample rate.
  - Imports clear or shorten anything outside the range a project can hold.
- Typed skipped drop-frame labels are refused.
- Cut MP4/MOV files open up to their last whole sample, and a lost Ogg Vorbis page becomes silence in
  place.
- Voice-over punch-in keeps the Out frame. The Export panel's file name replaces unsafe characters.
