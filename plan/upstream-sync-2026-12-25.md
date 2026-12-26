# Upstream sync, 2026-12-25

This sync covers upstream FilmCraft `d51c43883..f34bf1353` (13 non-merge commits) and craft-libs
`07dd1bc067..0c561ca9c9` (1,595; 91 of them in crates AutoCut has a counterpart of). As so little was new, it also
took the smaller upstream features that earlier syncs had left open.
- The maintainer asked for it on 2026-12-25: take everything up to the newest version, use no CPU or GPU, run the
  checks later. **So nothing here has been compiled or tested.** Only `rustfmt` ran.
- AutoCut merges nothing from upstream and sends nothing back. Changes are ported by hand; upstream's interface
  changes go into AutoCut's egui panels, as upstream has moved to another framework.
- Tables: [upstream-sync-2026-12-25-filmcraft.tsv](upstream-sync-2026-12-25-filmcraft.tsv) (the range, then the older
  commits taken now, class `older`) and
  [upstream-sync-2026-12-25-craft-libs.tsv](upstream-sync-2026-12-25-craft-libs.tsv).

**The next upstream review starts at `f34bf1353`; the next craft-libs review starts at `0c561ca9c9`.**
(Done: [upstream-sync-2026-12-26.md](upstream-sync-2026-12-26.md) says where the one after starts.)

## Taken

| Id | What | From |
|---|---|---|
| AV581 | A failed read before an audio seek is tried again instead of being kept as wrong sound | #5014, #5018 |
| AV582 | Clip ▸ Multi-Camera ▸ Enable shows its checkmark | #4642 |
| AV583 | A custom Dock icon stays while the app runs | #4790 |
| AV584 | A HEIC or AVIF tile used in many cells is decoded once | craft-libs `7da8983433`, `df35973904` |
| AV585 | A crash that repeats is logged once a minute | craft-libs `b718de1305`, `2a413f3e6d`, `9e1fe082b7` |
| AV586 | A control request that timed out in the queue never runs later | craft-libs `dce48125a0` |
| AV587 | A new file never replaces what another program just wrote there | craft-libs `d68f007a68` |
| AV588 | Lint fixes for Rust 1.101 | #7144 |
| AV589 | Ripple Delete the clip under the playhead | #5544 |
| AV590 | "Legacy" labels in the Effects panel | #6221 |
| AV591 | Numbered AVIF files as an image sequence | #6591 |
| AV592 | Send every clip of a bin to the export queue | #5464 |
| AV593 | `perf.stats` says why a clip was decoded in software | #6449 |
| AV594 | Gradient Position in graphic layers | #5019 |
| AV595 | A plain title template (Title – Basic) | 2707 |
| AV596 | `interpolation` when a keyframe is made | #5317 |
| AV597 | Tape Name from a MOV's timecode track | #4092 |
| AV598 | Remove Pauses button, image sequences from the Project menu, more effect search names | #5614, #5692, #6205 |
| AV599 | Caption import and export say what the file could not hold | #4155, #4156, #5773 |
| AV600 | Alt-drag copies keyframes | #2582 |
| AV601 | Shift-wheel over the track headers sets the track height | #6066 |
| AV602 | Clip ▸ Edit Metadata… for several clips | #6308 |
| AV603 | Shift-drag a volume line to change every selected clip | #6164 |
| AV604 | Outline controls for captions; a slow style drag no longer jumps back | #5542, #6267 |
| AV605 | Find a marker anywhere in the project and go to it | #5566 |
| AV606 | One Add Marker command per colour, each with its own key | #5567 |
| AV607 | Attach the proxies of several clips at once, paired by name | #2280 |
| AV608 | New, Open, Demo and Import keep a copy of the unsaved changes they replace | #3621, #5449 |
| AV609 | A file transcribed in one project is not transcribed again in another | #5558 |
| AV610 | Search the words of every transcribed clip | #5580 |
| AV611 | Apply a preset to one effect, and reset it, from its menu | #5812 |
| AV612 | Transcribe one channel, a range or In to Out, and merge it in | #5560 |
| AV613 | Centering grids over the monitors | #5813 (its grid part) |

### Behaviour changes to know

- **Captions in Malayalam and other scripts SCC, MCC and STL cannot hold** were dropped or replaced without a word.
  Exports still do that, but now list the lines (AV599).
- `transcript.generate` reuses a transcript kept in the media cache; `reuse: false` transcribes again (AV609). A
  channel, a range or a merge is never kept or reused.
- `transcript.generate {channel}` reads the original file, never its proxy (AV612).
- A control request nobody picked up in time answers with an error and will not run afterwards (AV586).

### Where AutoCut differs from upstream

- AV592 is much smaller than upstream's: AutoCut's queue already keeps two exports off one file.
- AV609 also keys the kept transcript by the support models used (voice activity and speaker embedding).
- AV611 refuses graphic layers instead of remapping their ids.
- AV612 works with AutoCut's reading in pieces, its chunked Malayalam models and its speaker embedding.

## Left for the maintainer to choose

Each is large, or changes a default, or needs a build to develop.

| Feature | Upstream | Why it waits |
|---|---|---|
| Transcription in the background, and of long files in segments | #5573, #5502, #5373 | large; the app waits less, long recordings survive a stop |
| Monitor picture independent of the playback resolution; more media-pool caching; stale proxies noticed | #5670, #5825, #5823, #5786, #5838, #5850 | large; touches playback |
| Warp Stabilizer as jobs | #5811 | large |
| Subclips at their own frame rate | #5820 | changes edit math |
| Matroska export | #5810 | new writer |
| Dolby Vision base layers and in-band colour | #6041, #6170 | needs samples and picture checks |
| Import of `.prproj` projects | #5785 | large |
| Transcript export as a script document | #5957 | needs new craft-libs crates |
| Home page, New Project window | #5744, #5875 | better with the interface upgrade (U1) |
| Full screen on a chosen display | #5813 (the rest) | new dependency; needs two displays to test |
| Open files from Finder; drag preview from the system | #5852, #5776 | needs the Mac's window layer |
| Drop-frame display, mask colour range | #4096, #5654 | AutoCut's own versions differ |
| Alt to scrub without sound; fit oversized clips by default | #5970, #6064 | changed defaults |
| Hindi and Traditional Chinese interface | — | translations only |

## Not taken

- `ebfb0eb40`, `2352ce7ee`, `c7a6aac8a`, `e8ee56713`: never take these (clean-room, see the sync of 22 December).
- #5482 (GPU frames straight to the encoder): NVIDIA on Linux only. Cinepak: rare files. Halftone Wipe (#5550):
  AutoCut has Halftone Dots. Encoder ids in files (#4339): the readable name is already there.
- Highpass and Lowpass at 1495 Hz: AutoCut keeps its own starting values.
- "Exact" decoders for exports (`d3e8c112c`), and `c97bdf22a` (#6142), of which AV527 did part.
- craft-libs: 1,504 commits are in crates AutoCut has no counterpart of (the interface framework, drawing, fonts, the
  craft apps' account and timeline widgets). `937d73b613` (H.264) does not apply: AutoCut's decoder has one entry
  point. The caption fixes `fdbb9c2471`, `093ce5ff0d`, `aa0d73944d` and `afaf5f4f91` were already here.

## Checks still to run

Since 26 December steps 1 to 3 run on GitHub ([how](upstream-open-prs-2026-12-26.md#checks-on-github)). What is left for the
Mac is what needs its GPU or hardware video, and steps 4 and 5.

On the maintainer's word, in this order. The branch is `freeze-fix`: the fixes AV572–AV579, AV536, AV537 and
AV544–AV546 of 22 December, then this sync, then what a read through all of it found (AV547, AV554–AV557),
`audio.enhanceFile` as a job (AV566), and the sync of 26 December (AV615–AV617).
The computer is needed for other work, so they run at the lowest priority with few jobs, one at a time, and stop when
memory runs short.

1. Compile and `clippy -D warnings` the changed crates and their dependents (AV581–AV613, the five review fixes, AV566 and AV615–AV617 were never compiled).
2. The new tests: about 175, none of which has run except those of AV572–AV574.
3. One full `cargo xtask ci`, which also covers wasm, layers and assets (new AVIF fixtures).
4. In a separate copy of the app with the demo project: the eight tools that froze the window, Find Marker, the Text
   panel's Search tab, Edit Metadata, the outline controls, the centering grids, and an export with Upscale. Also: in a
   sequence with a transition after the first hour, zoom in fully at the start (AV615); switch sequences and projects
   with the scopes open (AV617).
5. Speed: a second project that uses a transcribed file, with and without the media cache.

Ids AV580–AV613 are used by this sync; AV580 is this record. The review fixes are AV547 and AV554–AV557; AV566 is the audio file job. AV619 on: [upstream-open-prs-2026-12-26.md](upstream-open-prs-2026-12-26.md).
