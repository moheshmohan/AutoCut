# Upstream sync, 2026-12-16 (review)

This review covers upstream FilmCraft `6e6812107..27a505393` (323 non-merge commits, 13–16 December) and
craft-libs `6f26f71ad..9f723494b` (1,010; 134 of them in crates AutoCut shares).
- Five read-only reviewers checked every commit against AutoCut's own code: effects, engine, codecs and
  media, UI, and craft-libs.
- As before, AutoCut merges nothing from upstream and sends nothing back. Fixes are cherry-picked or
  ported, and every AutoCut function, command, test and behaviour is kept.
- The per-commit tables are [upstream-sync-2026-12-16-filmcraft.tsv](upstream-sync-2026-12-16-filmcraft.tsv)
  and [upstream-sync-2026-12-16-craft-libs.tsv](upstream-sync-2026-12-16-craft-libs.tsv). They use the same
  columns as the 12-13 tables, and their notes cite AutoCut's `file:line`.
- Ids AV450–AV529 are reserved for this sync; AV450 is this record.

## Decided (the user, 2026-12-16, question tool)

- **Port all the fixes** (take and port rows), in lanes, with one full check before pushing.
- **Features taken:**
  - Editing and playback: reverse shuttle sound, Paste Attributes by category, timeline setup
    remembered, and the Edit key preset (A B T, F9 F10).
  - Effects and transitions:
    - the new controls on 14 transitions;
    - effects acting like the reference on new instances;
    - the new effect defaults and looks, including Light Leaks;
    - VR Color Gradients with 1–8 points, and the Fill effect.
  - Export: a creation time and track titles in MP4/MOV, uncompressed QuickTime export, and the
    every-frame MCC export option.
- **Not taken:** the Traditional Chinese interface.
- **Not offered, so still asks:** Batch Edit Metadata, `effects.setVolumes` and Shift-drag of volume
  lines, partial proxy attach, effects search aliases, display formats, Highpass and Lowpass at 1495 Hz,
  `perf.stats` hardware-decode reasons, exact-decoder routing, and in-band colour.

**The next upstream review starts at `27a505393`; the next craft-libs review starts at `9f723494b`.**

## Counts

| | take | port | ask | skip | with another row |
|---|---|---|---|---|---|
| FilmCraft (323) | 31 | 102 | 92 | 91 | 7 (docs) |
| craft-libs (134) | — | 24 | 7 | 103 | — |

Most skips are UI work on upstream's new craft framework, the project-folder format (1049), craft-libs
parts AutoCut doesn't have (document and drawing apps, NEF raw, the develop module, the AAF turnover
reader), and upstream CI and docs.

## The serious ones

These were found in AutoCut's own code, not only upstream's; the three marked ✓ were confirmed again by
reading the code after the review.

| What happens in AutoCut | Upstream fix | Where |
|---|---|---|
| ✓ **Data loss.** If one of 12 destructive commands gets a target it can't read (a string, not an id list), it acts on everything or on the selection. `transcript.delete {items: "x"}` deletes every transcript, and `media.makeOffline {items: "5", deleteFiles: true}` deletes the selected items' files from disk. | `1042c981c`, `00b08f003`, `e74a8f57a` (#6492) | `engine/transcript.rs`, `relink.rs`, `commands.rs`, `clip_ops.rs`, `proxies.rs`, `essential_sound.rs`, `captions.rs`, `masks.rs`, `keyboard.rs` (also check AutoCut-only commands) |
| ✓ **Data loss.** An FCPXML time map whose two ends share a time gives the clip an infinite speed. The project then saves it as `null` and cannot be reopened. | craft-libs `d5d4481f4` | `interchange/fcpxml.rs` `time_map` |
| **Data loss.** FCPXML import accepts `NaN` and `inf` filter values, so the saved project can't be read. Export drops the filters of linked audio. Choice, Bool, Text and Color values are lost on import. FCP7's `child_f64` has the same NaN hole; no upstream commit fixes that one. | craft-libs `38b2bd153`, `a0405b1ed` | `interchange/fcpxml.rs`, `xml.rs:139` |
| **Minor data loss.** The quit Save prompt isn't modal, so edits made behind it are thrown away by Don't Save. | `2d7567533` | `ui-egui/panels/clip_dialogs.rs:387` |
| **Surprise deletion (undoable).** With Effect Controls focused, Backspace deletes the selected clip instead of its keyframes. Forward Delete removes the sequence still selected in the Project panel. | `9a2f4f4df`, `432bcb4dc` | `ui-egui/lib.rs`, `panels/effect_controls.rs`, a multi-key delete in the engine |
| ✓ **Hostile input.** Opening a DNx or ProRes MP4 reads the first frame at whatever size the sample table claims, up to 4 GiB. `audio_starts` does the same for audio. | `432f5740d`, `0b7bf63cb` | `codecs/mp4.rs:429`, `:443`, `:185` |
| **Hostile input.** An MXF pixel aspect wider than 32 bits is cut by `as u32` and can give a zero numerator. | `678595326` | `codecs/mxf.rs:399` |
| A job whose thread can't start stays "running" forever, and Cancel can't end it. | `c0a3cacb8`, `c97bdf22a` | 8 job sites in the engine (the `dub.rs` site waits for the dub) |
| On a full disk, auto-save retries and repeats the error on every change. Only the back-off piece is taken; the rest of the commit is 1049. | part of `9376cf85f` | `engine/autosave.rs:1280` |
| MKV and Ogg audio: a packet that fails to decode is cached as empty, and decoding carries on with a half-used decoder. | #5870 `beecb2bfb` and 3 more | `codecs/mkv.rs:688`, `ogg.rs:172`; play silence in place, as MP4 does |
| **Never-crash rule (AutoCut only).** The timeline panel starts threads with `std::thread::spawn`, which panics if the OS refuses a thread. | — | `ui-egui/panels/timeline.rs:120`, `:1275`, `:1370` |

## Other fixes recommended (take or port)

- **Timeline editing:**
  - Fades now follow ripple, roll, slide and rate-stretch resizes (#5904, six takes).
  - Add Edit no longer leaves pieces shorter than a frame.
  - Q/W on empty space close the gap.
  - A non-numeric speed no longer resets the clip to 100 %.
  - A transition dropped onto an existing transition replaces it.
  - Duplicate keeps log metadata and split marks.
  - Consolidate Duplicates respects start timecode.
  - Auto effect points stay put on relink.
  - A mask vertex can be added on a curved edge.
  - Color Match uses the curves at the playhead.
- **Proxies (#6146):** size, pixel aspect and sound now come from the opened file, and one bad item no longer stops the job.
- **Effects and render:**
  - Long blur transitions are no longer striped (#6354).
  - Keyframed Lumetri curves now render.
  - HSL Secondary's range ends are inclusive.
  - Mosaic averages its blocks; this also changes the look of AutoCut's redact mosaic.
  - Amplify and Volume no longer ramp up after a seek.
  - Audio playback gets its own thread pool, so video renders can't make it stutter.
  - Transition centres can't overflow.
  - New Burn Alphas start black.
  - Gaussian Blur (Legacy) keeps its keys above 3000.
  - GuitarSuite, Loudness Meter and the compressors match the reference.
- **GPU:** an internal error from the driver no longer turns off GPU compositing for the whole session (`7db9b2b14`).
- **Codecs, containers and colour (craft-libs):**
  - DCI-P3 and SMPTE 240M primaries no longer fall back to BT.709.
  - AAC in a .mov export gets the sound description QuickTime expects.
  - Anamorphic OpenDML AVIs keep their pixel aspect; this also finishes the 12-13 AVI port.
  - CFB/AAF files whose chains end in a free sector open.
  - Lossless-JPEG DNG tiles from YI cameras decode.
  - A zune-jpeg bump is due once 0.5.16 is out (wrong colours on some subsamplings).
- **FCP7 XML from Premiere and Resolve:** clip edges of -1 next to transitions are resolved (craft-libs `786d17c3f` series).
- **H.264 export:** one-pass VBR (AutoCut's default) starved the opening and the frames after keyframes. Upstream measured files 26 % over target on average, up to 134 %, after a black opening, which is common in AutoCut edits. This changes encoder output, so the pinned encoder tests are re-pinned.
- **Export, text and captions:**
  - An export range starting inside a frame no longer puts the sound a frame early.
  - Outlined burned-in captions sit on their margin.
  - Unicode line separators break lines.
  - A real system bold or italic face is used instead of a synthetic one.
  - The tts crate denies panicking shortcuts.
- **UI:**
  - `playhead.set` during playback sticks (it matters for agents).
  - Shuttle with Maintain Pitch uses WSOLA instead of smearing low voices; the divide-by-zero fix comes with it.
  - Partial or failed waveforms are no longer cached as complete.
  - A nested sequence whose mix fails no longer starts a thread every frame.
  - Waveforms aren't boosted or shrunk.
  - Relinked clips drop their old waveform.
  - Cmd+A in Export mode no longer selects every clip.
  - Source monitor scrubbing seeks.
  - User preset names aren't translated.
  - Grouped tools remember the last one used.
  - The Iris centre is clamped.
  - The macOS menu bar picks up new workspaces.
  - Start-up import failures are shown.
  - Keyframe selection survives undo.
- **Web app:** logs no longer contain file names (privacy, browser console only).

## Asks (the user chooses)

- **Editing:**
  - Paste Attributes by category.
  - An "Edit (A B T, F9 F10)" keyboard preset.
  - Batch Edit Metadata.
  - `effects.setVolumes` and Shift-drag of volume lines.
  - Partial proxy attach.
- **Playback and UI:**
  - Reverse shuttle sound (J is silent today).
  - Timeline setup remembered across restarts.
  - Traditional Chinese interface.
  - Effects search aliases.
  - Frames and Feet+Frames display formats (skipped at 12-13 too).
- **Transitions:** new controls for 14 transitions (Flicker, 3D Roll, Radial Wipe, Plateau Wipe, Legacy Radial/Clock Wipe and Push, Motion Camera, VHS, Liquid Distortion, Kaleidoscope, Stretch Wipe, Earthquake, Glitch, and Mosaic with 21 controls). 97da58b0a's `missing_value` helper is needed by five fixes, so it is ported even if Flicker is declined.
- **Effects:**
  - New instances behave like the reference, with saved projects unchanged: VR Projection pan, 3D Rotate tilt, stereo Convolution Reverb, FFT Filter in octaves, Lens Distortion.
  - New defaults for Lighting Effects, Lens Flare, Camera Blur, Strobe and Brush Strokes.
  - The new Light Leaks look.
  - VR Color Gradients with 1–8 points.
  - A Fill effect.
  - Highpass and Lowpass starting at 1495 Hz. Recommendation: keep AutoCut's defaults, so an agent's rumble filter can't cut speech.
- **Export and media:**
  - Uncompressed QuickTime export (2vuy, v210, RGB).
  - Every-frame MCC on the export sidecar.
  - A creation time written into MP4/MOV exports (AutoCut writes 0 today, so Photos and YouTube can't sort exports by date).
  - MP4/MOV track titles.
  - `perf.stats` saying why a stream fell back to software decoding.
  - Exact-decoder routing for exports (with upstream's decoder-rounding ADR).
  - In-band colour (#6041, already an ask on 12-13).

## Held

- **The Hard Limiter series** (P34 look-ahead from 12-13; parameter ranges `d03053ee3`/`410ee6af8`; Link
  Channels `b3a658abb`, `640251e61`, `e2a08950d`): it changes the limiter the dub mixes use, so it waits for
  the end of the channel dub.
- **The job-thread fix at the `dub.rs` site:** same reason.
- **Drop-frame display in the Media Browser, Timecode panel and Slip Monitor** (`67d5e02ae`, `9148e37df`):
  waits on #4096 `1f9b8ed89`, a 12-13 port not done yet.

## Lanes

The work runs in two waves.
- **Wave 1** is the fixes, in eight lanes that rarely share a file. The few hunks that do overlap are
  resolved at the merge.
- **Wave 2** is the features that cut across files (`engine/commands.rs`, `project/effect.rs`, the XML
  writers). It is built on the merged wave 1.
- Each lane keeps to its own ids.

| Wave | Lane | Ids | Work |
|---|---|---|---|
| 1 | up-engine | AV451–AV458 | #6492 unreadable targets (data loss), Add Edit (`64f12383a`, `d429269df`, `7bb3a6f77`), speed (`4892263a3`), Duplicate (`129e37978`, `505197cf7`), Consolidate (`019754876`), auto points (`d4857a110`, `c5af2c583`), the mask vertex (`d421c823e`, engine half), transition drop (`5a410c7ca`, engine half), transition seed (`6e4a44a40`), MCC on an empty sequence (`6c329362f`), toggling animation on non-animatable params (`7b9453faa`, engine part), the Edit key preset (`af5f988da`, `8a9c97f86`, `78c635e7c`, `e04611852`, `c8232f88c`), Windows marker keys (`80b53aa39`, `43f062126`) |
| 1 | up-jobs-edit | AV459–AV464 | #6146 proxies (`b6a140174`, `395c7af6e`, `28b1a8006`, `c2d7bea33`, `9d701c443`, #6492's proxies hunk), job threads (`c0a3cacb8`, `c97bdf22a`, not `dub.rs`), the auto-save back-off (part of `9376cf85f`), #5904 fades (`7abda4349`, `c8bb45fff`, `ca65f8720`, `0d577655e`, `21894bfa0`, `680c7b164`), Q/W (`6a01767db`, `8d5c7fc23`) |
| 1 | up-render-audio | AV465–AV472 | the `missing_value` helper (from `97da58b0a`), blur taps (#6354), centre overflow (`ad73d580f`, the `Tx::center` hunk), Lumetri curves (`e3a1c27d2`), HSL (`4672545a1`, `b201bcf9b`), Mosaic effect (#6387), Burn Alpha (`adcaaf97a`, `28d1366a0`), Legacy blur (`383899f8c`), Color Match (`2b318f570`), GPU internal errors (`7db9b2b14`), Amplify and Volume preroll (`0f6e9af1e`), the playback pool (`fe39a1b0d`), GuitarSuite, Loudness and compressors (`a422a3302`, `4ab8f85e1`, `0ae17b4af`, `92d2637cb`, `bcc3b30e3`, `c168bdcdd`) |
| 1 | up-media | AV473–AV478 | the MP4 probe cap (`432f5740d`, `0b7bf63cb`, plus `audio_starts`), MXF (`678595326`), MKV and Ogg (#5870), the fixture race (#6137), craft-libs P3 and 240M primaries, AAC in .mov, AVI `vprp` with 12-13's #5816, CFB chains, DNG category 16, and the features creation time (`82521b9c1`) and track titles (craft-libs `c5a90f3d6` series) |
| 1 | up-interchange | AV479–AV482 | craft-libs FCPXML time map (`d5d4481f4`), FCPXML values and linked-audio filters (`38b2bd153`, `a0405b1ed`), FCP7 -1 edges (`786d17c3f` series), `xml.rs` `child_f64` finite only |
| 1 | up-encode-text | AV483–AV488 | craft-libs one-pass VBR (`61e25e8c3` series), the export sound offset (`5f366e56c`), the captions outline (`0dcefa64f`), line separators (`0b7ef666b`), real faces (`89e5b3aed`), tts lints (`79a1e2975`) |
| 1 | up-ui-play | AV489–AV494 | WSOLA shuttle (`f1666235e`, `4a046f3a6`, `9040c14c4`), reverse shuttle sound (`d5f9319d3` series to `9cdc7428d`), `playhead.set` during playback (`0f0131cd1`, `72c5bf8ce`, `d5ae491cf`), Effect Controls Delete (`9a2f4f4df`, `432bcb4dc`) and keyframe selection through undo (`54bbf7803`, `ab799e760`, `79a603683`), the modal quit prompt (`2d7567533`, `52435b76c`), Export Select All (`c4e34fa22`), tools memory (`c94d2d8da`, `fd5d87ff4`), timeline setup remembered (`cae1bd587`, `c15e43bfa`, `cabdc1826`), the native menu (`9323ff4bd`), start-up failures (`0212985de`) |
| 1 | up-ui-panels | AV495–AV499 | waveforms (`e953a3029`, `b729f3fee`, `ea9415fc0`, `a3469ab1d`, `916d571e4`, `34314bef9`, `3f3080fcc`, `620899f6e`, `5e28db45d`), the timeline panel's `thread::spawn`, Source scrub (`2df664589`, `443d4e2f2`, `2c6585400`, `ba5675a1c`), preset names (`cdad0ccd5`), the Iris clamp (`206fba32c`), the mask vertex and transition drop UI halves, web log privacy (`c48c804f7`, `14900ee25`, `97803d1bb`, `ed85352b5`, `b7f55b08a`) |
| 2 | up-transitions | AV500–AV507 | the controls on 14 transitions and their render fixes (the f1 ask rows), Mosaic transition (`c71340ab5`, `9e687afa1`, `95854fa0a`) |
| 2 | up-effects | AV508–AV517 | effects like the reference (VR Projection, 3D Rotate, Convolution Reverb, FFT Filter, Lens Distortion and their XML writers), new defaults and Light Leaks, VR Color Gradients, Fill, Toggle Animation from the rendered value (`a9e78f043`) |
| 2 | up-export-paste | AV518–AV524 | uncompressed QuickTime export (#1827), the every-frame MCC export option (`d7e1c1605`, `51f263519`, `f29b15245`, `e667d21e8`), Paste Attributes by category (`6ed8e4daa`, `9477aeb47`, `1804945bb`, `900d69a87`, `fc57ffdb1`) |

Held until the dub ends: the Hard Limiter series and the `dub.rs` job site. Later: #4096 drop-frame
display (`1f9b8ed89`, then `67d5e02ae`, `9148e37df`).

## Results

Merged on 2026-12-16: 89 commits, AV451–AV521, on this record (AV450). The one full `cargo xtask ci`, plus
engine clippy with `neural-voices,separation`, passed on the merged tree: 8,924 tests, none failed.

| Wave | Lane | Ids used | Commits |
|---|---|---|---|
| 1 | up-engine | AV451–AV457 | 7 |
| 1 | up-jobs-edit | AV459–AV463 | 6 |
| 1 | up-render-audio | AV465–AV472 | 8 |
| 1 | up-media | AV473–AV478 | 10 |
| 1 | up-interchange | AV479–AV482 | 4 |
| 1 | up-encode-text | AV483–AV488 | 9 |
| 1 | up-ui-play | AV489–AV494 | 11 |
| 1 | up-ui-panels | AV495–AV499 | 9 |
| 2 | up-transitions | AV500–AV507 | 11 |
| 2 | up-effects | AV508–AV517 | 10 |
| 2 | up-export-paste | AV518–AV521 | 4 |

Not used: AV458, AV464, AV522–AV529. Still held: the Hard Limiter series and the `dub.rs` job site (until
the dub ends), and #4096 drop-frame display.

Two lanes added the same `target_items_p` helper to `engine/src/commands.rs`; one copy was kept at the merge.
Two lanes translated `Rotation` differently in `uk.tsv`; "Поворот" was kept, as in `ru.tsv`.

### Behaviour changes to know

- **Effects:**
  - New instances of VR Projection, 3D Rotate, Convolution Reverb, FFT Filter and Lens Distortion behave
    like the reference. Pan and tilt turn the other way, the reverb is stereo, and Lens Distortion is
    barrel with white corners. Saved projects render as before.
  - New Light Leaks is a violet and cyan wash at 100% with Screen. Strobe and Camera Blur have new
    defaults. New Flicker, 3D Roll, Radial Wipe, Plateau Wipe and Legacy Radial Wipe instances look
    different. No AutoCut recipe uses those five.
  - `effects.setParam` and the keyframe commands refuse a parameter the effect does not declare; before,
    it was stored silently.
  - Mosaic redaction averages its blocks.
- **Exports:**
  - Exports started by the engine carry their start time as the creation time, so two runs are no longer
    byte-identical; `metadata.creationTime` pins it. AAC in .mov is written differently.
  - One-pass VBR after black frames overshoots by about 1%, down from 5–27%.
- **Editing:**
  - Q and W close the gap they leave.
  - Duplicate puts the copy in its source's bin.
  - Paste Attributes keeps masks unless the source clip has masks to paste; Keyframes default to Stretch
    to Fit.
- **App:**
  - Every Save prompt is modal.
  - The Timeline's setup is kept in `<data>/timeline.json`.
  - Boosting quiet waveforms is an opt-in setting, `timeline.boostQuietWaveforms`.
  - On Windows, Ctrl+Alt+M clears the selected marker.
- **Untested here:** the GPU internal-error fix was verified upstream on DX12 only; its test skips on
  Metal.

## The held items, ported 2026-12-18

The channel dub was paused (its automation set to paused) while these were ported, then resumed. The
dub renders with its own CLI build, so these changes reach it only when that build is remade.

| Id | Upstream | What |
|---|---|---|
| AV522 | `f9acbec3d`, `671bac8ce`, `bd34d1593`, `1d49e7488`, `3ff6c87b7`, `81893f456` (P34) | The Hard Limiter's Look-Ahead Time is honoured (AutoCut had a fixed 5 ms). The delay line is always the longest look-ahead, 30 ms, so the reported latency is fixed and the hosts subtract it |
| AV523 | `d03053ee3`, `410ee6af8` | The whole Input Boost (−30…+30 dB) and Maximum Amplitude (−30…0 dB) ranges; a negative boost attenuates |
| AV524 | `b3a658abb`, `640251e61`, `e2a08950d` | Link Channels, with a gain ramp when it is switched during playback; older limiters get `link: true` when loaded (no schema step) |
| AV527 | `c0a3cacb8`, `c97bdf22a` (the `dub.rs` site) | A dub pack whose thread can't start fails, and no longer blocks every later pack |

Unused: AV525, AV526, AV528, AV529.

What changes:
- **Sync:** a click lands on its sample with the limiter on a clip, track, submix or the Mix, at 0, 5, 7
  and 30 ms look-ahead, and through an export.
- **Limiters AutoCut builds in code** (the dub mix, voice effects, Enhance Voice, the export loudness pass)
  keep the 5 ms look-ahead. The dub's final mix is the same to 1e-6 (−14.6157 LUFS, −1.5000 dBTP).
  Enhance Voice reports 25 ms more latency, compensated like the rest.
- **Project Hard Limiters** honour their saved 7 ms: about 0.03 LU quieter, peaks unchanged. That covers
  narration chains, music beds, the Mix, `audio.normalizeLoudness` and trailer music. The dub measures
  through them, so its loudness target may move by a few hundredths of a dB.
- **Ranges:** a music bed levelled under −35 LUFS, and `normalizeLoudness` with a true peak under about
  −23.7 dBTP, now reach their target instead of stopping at −24 dB.
