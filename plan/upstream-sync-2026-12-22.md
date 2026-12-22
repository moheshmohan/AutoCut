# Upstream sync, 2026-12-22 (review)

This review covers upstream FilmCraft `27a505393..d51c43883` (286 non-merge commits, merged 16–22 December)
and craft-libs `9f723494b..07dd1bc067` (1,964; 115 of them in crates AutoCut shares).
- 101 FilmCraft commits were set aside by the files they touch: 84 Windows or Linux hardware code, 17 docs,
  CI and packaging. Four read-only reviewers checked the other 185, and the 115 craft-libs commits, against
  AutoCut's own code.
- AutoCut merges nothing from upstream and sends nothing back. Fixes are cherry-picked or ported, and every
  AutoCut function, command, test and behaviour is kept.
- The per-commit tables are [upstream-sync-2026-12-22-filmcraft.tsv](upstream-sync-2026-12-22-filmcraft.tsv)
  and [upstream-sync-2026-12-22-craft-libs.tsv](upstream-sync-2026-12-22-craft-libs.tsv), with the same
  columns as before. Their notes cite AutoCut's `file:line`.

**The next upstream review starts at `d51c43883`; the next craft-libs review starts at `07dd1bc067`.**

## Counts

| | take | port | ask | already | skip |
|---|---|---|---|---|---|
| FilmCraft (286) | 3 | 58 | 39 | 7 | 179 |
| craft-libs (115) | — | 3 | 3 | 2 | 107 |

Many rows are steps of one pull request: the take and port rows are about 15 pieces of work.

## The serious ones

✓ marks what was confirmed again by reading AutoCut's code after the review.

| What happens in AutoCut | Upstream fix | Where |
|---|---|---|
| ✓ **A command can run twice.** After any error on the first try, the bridge (MCP server, `filmcraft-cli --bridge`) sends the same command again with a new id. If the connection drops after the app has read the request, an edit, export or upload runs twice. | #5477 `d723111fe`, `df0367472` | `automation/bridge.rs` `call()` |
| ✓ **Lost work.** `filmcraft-cli run` and `exec` wait only for the 47 commands in `LONG_COMMANDS` and `masks.track`. 59 other commands that take `wait` start a job, then the process exits and the job dies: `export.queue.start`, `export.quick`, `media.createProxies`, `media.analyzeScenes`, `audio.dereverb`, `clip.stabilize360`, `tts.render`, `photos.fetch`, `youtube.captions`, … A script line with `"params": null` never waits, not even for `file.exportMedia`. | #4144 (6 commits) | `filmcraft-cli/main.rs` `Backend::exec`; `engine/export_tools.rs` |
| ✓ **Lost edits.** Saving never checks whether the project file changed since it was opened, so with one project open in the app and in the CLI, the last save silently replaces the other. `based_on` already records the file's stamp but only crash recovery uses it. | craft-libs `a8bf760d0d` (the lock only; the check is AutoCut's to add) | `engine/commands.rs` `write_project`, `engine/autosave.rs`, `format/atomic.rs` |
| ✓ **Lost export (AutoCut and upstream).** Two sequences with the same name, queued without a path, get the same output file, and nothing stops the second from replacing the first. | — | `engine/export_tools.rs` `queue_add`, `output_path` |
| ✓ **Privacy.** Crash-recovery folders are created readable by other accounts. On a Mac the Library folder above them is private, so this matters mostly on Linux. The auto-save folder has the same gap. | #5575 `1e16aad73` | `engine/autosave.rs:516`, `:980`, `:987` |

## Other work recommended

- **Hardware VP9 and AV1 on the Mac (#5516).** ✓ Both decode on the CPU today; `videotoolbox_factory` takes only
  H.264 and HEVC. Google Photos serves iPhone HDR video as 10-bit VP9 (`docs/performance.md`). Port the net
  result of merge `7e11b76f2`, without its VP8 parts; our decoders stay the fallback. AV1 needs an M3 or later.
  Upstream tests only 8-bit VP9 and AV1, so add 10-bit HLG VP9, 10-bit AV1 and film grain. The gain is not
  measured yet: measure before and after.
- **MP4 frames shown one frame late (#5602).** ✓ `snap_to_frame_grid` leaves every picture that sits one unit
  off the grid, so a phone clip whose clock slips one unit shows the previous frame there.
- **Link Media to another frame size (#4079)** shifts the picture: the anchor isn't rescaled.
- **Gate and expander in Dynamics (#6463)** ✓ read single samples, so they cut into steady tones. Upstream's fix
  changes saved projects too; ours goes behind a hidden flag so saved projects keep their sound.
- **Export:** the image overlay ignores a photo's orientation ✓ (#5327); Export Frame fails when the folder
  doesn't exist ✓ (#5536, one commit); Make Subclip rounds to whole media frames (#5464, one part).
- **Speed:** a cheaper draft-playback box filter with the same pixels (#6442), a FLAC export that tries fewer
  predictors (craft-libs `422e1cf308`, `5c172c2afa`), bulk transitions in one edit (`be744b55f`).
- **Small:** 32-bit uncompressed QuickTime with alpha (`c4e987c11` and craft-libs `8c95ec167c`), the Graphics
  list follows the timeline selection (#5537), dropped control requests are logged (#5595).
- **Found in AutoCut during the review, no upstream fix:**
  - ✓ a 64-bit integer PCM WAV opens but plays silence (`media/wav.rs`): refuse or decode it;
  - MCP `ui_screenshot` shrinks the picture to 1600 px without saying so, so clicks by x,y taken from it can miss;
  - importing with ingest proxies starts a job the CLI can't wait for (`engine/proxies.rs`).

`review.inbox` must stay out of the CLI's waiting: its `wait` means "until a new comment", not "until the job ends".

## Features and changed defaults (the maintainer's choice)

| Feature | Size | Recommended |
|---|---|---|
| A notice in Export when the sequence has captions and they are off (#5548) | M | yes |
| New effects start at the reference's values: Dynamics, DeEsser, Notch, Chorus/Flanger, Flanger, Phaser, Scientific Filter; Convolution Reverb's Room Size keeps early reflections (#6463, #6475, #6501, #6544). Saved projects keep their sound; Essential Sound's DeEss stays at 6000 Hz (`051c32444`) | M | yes |
| A Default Output Folder for exports (#5536) | M | yes |
| Insta360 lens calibration from the file (craft-libs `7d314b5f5c`), new imports only. AutoCut stores the lens text and assumes one ideal lens; the calculated error is up to about 1.4° on an X4 sample. Check the lens order on real X5 footage first | M | yes |
| Queue every clip of a bin for export (#5464) | L | optional |
| Ripple Delete the clip under the playhead (#5544), Legacy labels in the Effects panel (#6221) | M, S | wait for the UI upgrade (U1) |
| Cinepak video (craft-libs `b258e15f90` and 15 more) | M | no: rare files |
| Numbered `.avif` files as one image sequence (#6591); single AVIF pictures already open | S | no |
| GPU frames handed straight to the encoder (#5482) | L | not from here: upstream's is NVIDIA on Linux only |

## Not taken

- Windows and Linux hardware encoders and decoders (#1128, #5521, #5522, #5583, #5584, #5585). Nothing in their
  shared parts is wrong in AutoCut's software path.
- `ebfb0eb40`, `2352ce7ee`, `c7a6aac8a`, `e8ee56713`: dynamics timing upstream itself removed again over
  clean-room rules. Never take these.
- HEVC decoding on several threads inside one picture: about 2,250 lines, for formats the Mac's hardware refuses.
- WAV header probing, H.264 colour writing, WebP, EXR read-ahead, HEVC and AV1 rate control: AutoCut lacks the
  code they fix or already does it. The control-token fix doesn't apply: ours compares exact bytes.
- `ui.drag` cleanup, double-press shortcuts and floating-window scrubbing: these bugs can't happen in AutoCut's UI.

## Decided (the user, 2026-12-22, question tool)

- **Port all the fixes**, hardware VP9 and AV1 decoding, and the small speed-ups, with one full check before
  pushing.
- **Features taken:** the caption notice in Export, the new effects' starting values (with the Room Size change),
  the Default Output Folder, and the Insta360 lens calibration.
- **Saving over a file that changed since it was opened: warn and ask.** The app asks to overwrite, save a copy
  or cancel; the CLI and agents get an error unless they pass an overwrite option.
- **Not offered, so still open:** queueing a bin's clips, Ripple Delete under the playhead, Legacy labels,
  Cinepak, AVIF sequences.

Ids AV530–AV579 are reserved for this sync; AV530 is this record.

## Lanes

No two lanes edit the same file, except the 12 interface catalogs (append only, merged by union).

| Lane | Ids | Work | Main files |
|---|---|---|---|
| cli | AV531–AV537 | #5477, #4144 (CLI part), #5595, the ingest job, the screenshot scale | `automation/{bridge,server,long_job}.rs`, `apps/filmcraft/{control_server,audio}.rs`, `apps/filmcraft-cli`, `engine/proxies.rs` |
| saving | AV538–AV547 | warn and ask, #5575, #4079, Make Subclip, bulk transitions, #5537 | `engine/{commands,autosave,relink,clip_ops,sequence_extras}.rs`, `format/atomic.rs`, `ui-egui` save prompts, `panels/{clip_dialogs,text}.rs` |
| decode | AV568–AV577 | #5516, #5602, QuickTime ARGB, Insta360 lens calibration | `platform/{videotoolbox,hybrid,lib}.rs`, `codecs/{hw_frame,mp4,video,vr}.rs`, `isobmff/insta360.rs` |
| export | AV548–AV557 | #4144 (queue part), same-name queue outputs, #5536, #5327, #5548 | `engine/{export_tools,keyboard,settings}.rs`, `export/pipeline.rs`, `panels/export_mode.rs`, Settings |
| audio | AV558–AV567 | #6463, #6475, #6501, #6544, FLAC, 64-bit WAV, #6442 | `audio-dsp`, `project/effect*`, `render/{audio_fx,mixer}.rs`, `interchange`, `flac`, `media/wav.rs`, `frame` |

Wave 1 is cli, saving and decode; wave 2 is export and audio.

## Results

Merged on 2026-12-22, without conflicts: 32 commits, AV531–AV571, on this record (AV530), for one full
`cargo xtask ci` on the merged tree before any push.

| Wave | Lane | Ids used | Commits |
|---|---|---|---|
| 1 | cli | AV531–AV535 | 6 |
| 1 | saving | AV538–AV543 | 6 |
| 1 | decode | AV568–AV571 | 6 |
| 2 | export | AV548–AV553 | 6 |
| 2 | audio | AV558–AV565 | 8 |

Not used by the sync itself: AV536, AV537, AV544–AV547, AV554–AV557, AV566, AV567, AV575–AV579 (some since used, below).

**The Insta360 factory calibration lost its test and is off.** By a rule set before the numbers, new imports
would use it only if the aligned seam was better in at least 14 of 19 X5 recordings and in the median. It was
worse in all 19. It stays as a manual switch (`media.vrProperties` ▸ `lensModel`); `docs/360-video.md` has the
numbers.

### Behaviour changes to know

- **Saving:** a save is refused when the project file changed on disk since it was opened. The app asks
  (Overwrite, Save a Copy, Cancel); commands take `overwrite: true` and `filmcraft-cli` takes `--overwrite`. A CLI
  run whose final save is refused loses its edits unless it runs again. Auto Save follows the same rule.
- **Bridge and CLI:**
  - A command is sent again only if no byte of it was written; otherwise the error says it may have run.
  - Without `--bridge`, every command that takes a `wait` waits for its job, and fails when the job does.
    `review.inbox` waits only when asked.
- **Exports:**
  - File names AutoCut fills in are numbered while another export has them. A file the caller names is refused
    while a waiting or running export will write it.
  - The Default Output Folder is empty unless set, and then nothing moves. The app and the CLI can still pick the
    same name in it at the same moment.
- **Decoding:** VP9 and AV1 at 4:2:0, 8 and 10-bit, use the Mac's hardware where it has it, with our decoders as
  the fallback. Scrubbing by VP9 key frames is no faster, as every seek makes a new session.
- **Link Media** to another frame size scales the anchor point, its keyframes too. Masks and other effect points
  are not scaled.
- **Audio:**
  - Saved projects sound the same, sample for sample, in 1000 renders of saved effects, the narration chain, the
    Essential Sound presets and a dub's final mix.
  - New Dynamics, DeEsser, Notch, Scientific Filter, Chorus/Flanger, Flanger and Phaser start at new values: a new
    Dynamics does nothing until a section is on. Recipes that add these effects without values get the new ones.
  - Reset takes a saved one of these to the new values, except Dynamics.

### Found on the way, not fixed

- A ProRes movie whose picture data is zeroed still makes a proxy job that says it worked.

### Fixed after the sync

- AV572–AV574: AutoCut ran `clip.stabilize360`, `clip.follow360`, `clip.hyperlapse360`, `media.upscale`,
  `media.interpolate`, `clip.cutOut`, `track.label` and `insta360.download` on the app's UI thread, and the window
  stood still meanwhile. `crates/autocut/tests/port_stays_free.rs` shows it for each of the eight; it failed eight times
  before. They now run as jobs, for AutoCut and for agents over the bridge and MCP, with the answers `wait: true` gives
  (`crates/engine/src/waited.rs`). Agents' `track.create`, `track.refine`, `track.blurObject`, `track.spotlight` and
  `autocut.direct` as well.
- AV577: the 47 other commands that take `wait` run as jobs too when an agent waits for them, except
  `export.queue.cancel` (it waits a moment for an export to stop); a test in
  `crates/automation/src/long_job.rs` refuses a new one that would hold up the app. 360° imports are a job as well,
  and the lenses are aligned on a thread of their own (1.4 to 1.9 s each on three X5 recordings).
- AV575: a save the CLI refuses keeps the run's edits as `<name> (not saved).fcproj`.
- AV576: a recipe step waits for all it started, and a job that failed ends it.
- AV578: a proxy or transcode without a picture fails; one that misses some warns.
- AV579: `file.projectManager` and the render previews fail when their job did.
- AV536: exports and monitors draw an upscaled copy with its own detail, and use the frames made for a slowed clip in
  Frame Blending, Optical Flow and reversed clips. Both were lost since those features came (October): the wrappers
  round a source answered `max_scale` and `time_detail` with 1. **Exports with Upscale look sharper than before.**
- AV537: an export warns of pictures it could not decode.
- AV544: a cut-out, sky or object mask made as a job is one undo step.
- AV545: `audio.keepSpeakers` / `audio.removeSpeakers` of a file run as a job with `wait: false`.
- AV546: `insta360.import` no longer lists `reframe`, which did nothing.

State on 2026-12-22: AV575–AV579, AV536, AV537 and AV544–AV546 compile without warnings (clippy, tests included), but
**their tests have not run yet**, nor has the full check on AV572–AV574 finished. Free ids: AV547, AV554–AV557, AV566,
AV567.

Known and left: `media.align360` called by itself still aligns on the session's thread (1 to 2 s a clip).
