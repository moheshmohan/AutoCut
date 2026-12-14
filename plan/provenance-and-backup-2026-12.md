# Clip provenance and Google Photos backup: plan

Requested 5 December 2026 and written 6 December 2026; not started. Five older videos had to be
restored for dubbing after their project folders were removed. Only the project JSON was left,
and the music and sounds AutoCut had made for them could not be made again: nothing recorded
their seeds or settings, and regenerating a sound with the same name and a guessed seed gave a
different file. The camera footage could only be picked from Google Photos again, and it came
back re-encoded.

The user decided two things:

1. **Every clip records where it came from.** That means pointers to the cloud original (the
   Google Photos media item, the FrameAtlas asset, the Insta360 recording) and, for media AutoCut
   made, the full recipe. They are recorded on every import and every generation.
2. **Generated media is backed up to a Google Photos album per project when a video is final**
   (the 4K final exported or published). Uploads don't happen per generation, and not only on
   demand. Sounds, graphics, music and narration all go up.

Rules that stay in force:
- Never crash (`AGENTS.md` §0). Provenance comes from project files, sidecars, FrameAtlas and
  Google, so every field is hostile input. Values are bounded, parsed with checks, and never
  indexed blindly.
- Uploads count against the user's Google storage and show up in their library, so the job says
  how much will go up before it starts.
- Test uploads to the user's real account need the user's OK first.
- Chrome-driving restores (picker, Photos web) take the Chrome lock.
- File downloads need the user's OK (source, size).
- Every action is an engine command, reachable from the UI, the CLI, the control channel and MCP.
- No real media item ids, file names or paths in tests, fixtures or docs (the repository is
  public).

## What exists today (read from the code, 6 December 2026)

| Area | What it records now | Gap |
|---|---|---|
| `ProjectItem.metadata` (`crates/project/src/lib.rs`) | `BTreeMap<String, String>`, serde default, shown in the Metadata panel and searchable by Find (`metadata:<key>`) | no provenance keys |
| `MediaClip.identity` (`relink.rs`) | size + 64-bit fingerprint of the first and last MiB, used by Link Media to refuse a different file | not a full hash; enough to match, not to prove bit-exact |
| Google Photos picks (`crates/gphotos/src/cache.rs`) | the download lands at `<data>/google-photos/cache/<media item id>/<file>` with a `<file>.json` sidecar (`title`, `created`, `googlePhotosId`, `mimeType`) | the project item does not keep the id; once the file is copied or the cache is cleared, the link is gone |
| Picker downloads | video comes back **re-encoded** (one test file: 15.7 MB H.264/AAC 44.1 kHz from a 37.4 MB original, same length) | a re-pick never restores the original bytes |
| FrameAtlas catalogue | `assets` (provider `google_photos` / `insta360` / `local`, `source_id`, `locator` with `library_media_id`, `picker_id`, `session_id`, `filename`; `captured`, `bytes`, `duration`, `local_path`), `videos` and `footage_use` (which assets a video used) | AutoCut only writes `frameatlas.provenance` on the sequence and `frameatlas.dependencies` on the item, and only through `catalog.importEditPlan` |
| `audio.generate` sounds | nothing (`write_and_import(.., &[])`) | seed and settings lost: this is what broke the old restore |
| `audio.generate` music | mood, genre, tempo, key, energy, use case, beat map; stems carry the stem id | no seed, no SoundFont key, no request |
| `music.generateNeural` | prompt as Description; Log Note text with model, seed, seconds, shift, BPM, key, metre | readable text, not a replayable request; no weights hash, no lyrics or steps |
| `generate.*` (image, video, sound, fill gap, extend, augment, restyle, 3D scene) | Description, Log Note, `Generator`, `Credit`, variation of | provider id only; no provider version, arguments or seed as data |
| Narrations (`Project.narrations`) | script, language, voice, pitch, pace, delivery, take, number style, sampler settings | no model or weights version; cloned voices vary between readings, so a replay is close but not identical |
| Voice-over recordings, the user's own takes | the file only | can't be made again: the most important thing to back up |
| Derived copies (upscale, smooth slow motion, remove object, room echo, voice isolation, separate voices, reduce noise) | the interpretation records the copy and some settings | can be made again from the source and settings; low backup priority |
| Upload (`crates/gphotos/src/upload.rs`) | resumable upload, `batchCreate` with album, returns `mediaItemId` and `productUrl`; description up to 1000 characters; photos and video types only | no audio type; nothing reads app uploads back |
| Albums (`crates/gphotos/src/albums.rs`) | create, list and add to albums the app made (`photoslibrary.appendonly` + `photoslibrary.readonly.appcreateddata`, from `photos auth --albums`) | no `mediaItems:search` or download of the app's own items |
| Encoders | H.264 (`h264enc`), AAC (`aac/encoder`), FLAC, MP4 mux with a FLAC sample entry (`isobmff/mux.rs`) | enough to package audio as a video without new codecs |

## Design

### 1. The provenance record

One versioned JSON value per project item, stored under the item metadata key
`autocut.provenance`. A typed struct lives in `filmcraft-project` (`provenance.rs`) with
`parse`, which is bounded and checked, and `to_metadata`.

Why item metadata and not a new project field:
- It needs no schema step, and older builds keep it as they read it.
- It travels with the item through project import, copy and paste, and the Project Manager.
- Find and the Metadata panel already show it.

The cost is a string-typed value. The typed parser makes up for that, and a value over 64 KiB or
unparsable is reported and ignored, never a panic.

```json
{
  "format": "autocut.provenance", "version": 1,
  "origin": "googlePhotos | insta360 | frameAtlas | local | generated | derived | recorded",
  "file": {"name": "…", "bytes": 0, "fingerprint": "…", "sha256": "… (generated and recorded media only)", "captured": "RFC 3339"},
  "googlePhotos": {"mediaItemId": "…", "filename": "…", "created": "…", "mimeType": "…", "download": "pickerReencode | original"},
  "frameAtlas": {"assetId": "…", "provider": "…", "sourceId": "…", "libraryMediaId": "…"},
  "insta360": {"recording": "…", "captured": "…", "lens": "…"},
  "local": {"importedFrom": "<path at import>", "importedAt": "…"},
  "recipe": {"command": "audio.generate", "params": {"…": "the validated params, seed made concrete"},
             "seed": 0, "model": {"id": "…", "weights": "sha256 or catalogue pin"},
             "provider": {"id": "…", "version": "…"}, "app": {"version": "0.16.0", "commit": "…"},
             "inputs": [{"item": 0, "fingerprint": "…"}], "deterministic": true},
  "backup": [{"service": "googlePhotos", "mediaItemId": "…", "albumId": "…", "packaged": "asIs | videoCard | png",
              "uploadedAt": "…", "uploadedFingerprint": "…"}]
}
```

- `recipe.deterministic` is true only where a replay is bit-exact. Procedural audio is: same
  seed, same request, same build. Neural models are not, and the restore says so.
- `recipe.inputs` records the items a derived or conditioned generation used, by fingerprint,
  for example a voice reference or the source clip of an upscale.
- A random seed is always made concrete before the run and recorded.
- No absolute path is required anywhere except `local.importedFrom`, which is the user's own
  path inside their own project file. Tests and docs use made-up values.

### 2. Recording at every entry point

One engine helper, `provenance::record(s, item, record)`, writes the record in the same undo
step as the import or generation. Each entry point calls it:

- **Import (all paths):** `file.import`, `import_bytes`, `import_streamed`, paste media and media
  browser all record `local`, with the path at import, the identity and the capture date
  (`media_date`). If a picker sidecar sits beside the file, the record also gets `googlePhotos`
  from it, so the id survives a later copy.
- **Google Photos:** `photos pick`, `photos add`, `googlephotos_pick` and `googlephotos_add`
  record `googlePhotos`, with `download: pickerReencode` for video.
- **FrameAtlas:** `catalog.importEditPlan` records `frameAtlas` per item, from the handoff's
  source, in addition to the sequence-level provenance it keeps today.
- **Insta360:** `insta360_import` and `insta360_download` record the recording name and capture
  time.
- **Generation:**
  - `audio.generate`: sounds, music and each stem, with the full request and SoundFont key.
  - `music.generateNeural`: the full request and the weights pin.
  - every `generate.*`: provider id and version, arguments, seed.
  - `tts.create` and narration takes: model ids and weights pins next to the existing
    `Narration`.
  - EffectCraft renders, motion graphics and video template frames.
- **Recorded:** voice-over recording records `origin: recorded`. It has no recipe, which is
  exactly why the backup must include it.
- **Derived:** `media.upscale`, `media.interpolate`, `clip.removeObject`, `audio.dereverb`,
  voice isolation copies, `audio.separateVoices` and `media.denoise` record a `recipe` whose
  `inputs` name the source.

### 3. Backfill and "at risk"

- `provenance.scan {items?, write?}` infers records for existing projects:
  - Google Photos ids from cache paths (`google-photos/cache/<id>/…`) and sidecars.
  - FrameAtlas assets by file name + capture time + duration, through FrameAtlas's loopback MCP
    (decided 2026-11-22). AutoCut does not open FrameAtlas's database itself.
  - Narrations from `Project.narrations`.
  - Neural music seeds parsed from the existing Log Note.
  - Generated folders (`Generated Audio/…`) marked `generated` without a recipe.

  It reports per item what it found and how sure it is. It writes only with `write: true`, as
  one undo step.
- `provenance.atRisk {sequence?}` lists items used by a sequence that have no replayable recipe,
  no source pointer and no backup, whether or not their file is still there: nothing could bring
  them back. These are the ones a cleanup would lose for good. Items already missing are flagged
  `missing` and counted as `lost`.
- `delivery.preflight` gets a `provenance` check at the Reflex tier: a warning, not a block
  (decision D7). A final sequence that uses at-risk items is named in the report.
- The storage-cleanup runbook in `docs/autocut-agent-guide.md` runs `provenance.atRisk` on
  every project before a folder is removed.

### 4. Restore

`provenance.restore {items? | all, dryRun?, allowLossy?, allowChrome?}` is a job. For each
missing item it tries these in order and stops at the first success:

1. **Find the file locally.** Look in the Google Photos cache by id, then FrameAtlas's
   `local_path`, then a Link Media search by identity in the project's folders and the user's
   media folders. The result is bit-exact.
2. **Replay the recipe**, when it is deterministic. The identity must match, or the item is
   reported as "regenerated, differs".
3. **Download the app's own backup** from the project's album. The record's `mediaItemId`
   comes first; failing that, a description match on fingerprint. Unpack where needed:
   decode the audio of a video card to WAV, PNG as is. The result is marked lossy when it is.
4. **Replay a non-deterministic recipe** (neural music, TTS, `generate.*`), seeded the same.
   It is close but not identical, and only runs with `allowLossy`.
5. **Pick the Google Photos source again** through the picker agent (`items: [{captured,
   kind}]`). This needs Chrome and the user at the desk (`allowChrome`) and returns a
   re-encode. Optionally, the Photos web page's own Download returns the original bytes: each
   such download needs the user's OK, under the Chrome lock.

Each restored item is relinked. A forced relink after a fingerprint mismatch is written into
the record (`restored: {method, exact}`). The report lists per item the method used, whether
it is exact, and what is still missing. These are the steps that were done by hand for the
five old videos on 5 December 2026.

### 5. Backup album per project when a video is final

- **Trigger.** Two ways:
  - Automatically after a successful `publish.run` to YouTube (any privacy), for that
    sequence.
  - Explicitly with `backup.run {sequence}`, which the agent guide's 4K-final step calls after
    the final export.

  Decision B2 below settles whether exporting a 4K final alone triggers it.
- **What goes up.** Items used by the final sequence (nests followed) whose origin is
  `generated`, `recorded`, or `derived` without a replayable source. Narration takes in use go
  too. Camera footage already in Google Photos does not; its pointer is the backup. Anything
  with a matching `backup` entry is skipped. The same fingerprint is uploaded once across all
  projects and added to each project's album.
- **Packaging.** The Library API takes photos and videos only:
  - Stills and graphics go as PNG.
  - Generated video goes as is (at most 10 GB).
  - Audio goes as a short MP4: an H.264 still title card with the item name, project, kind,
    length and seed, plus the audio, as AAC 256 kb/s. Phase 0 showed that Google re-encodes
    FLAC-in-MP4 to AAC anyway.
  - The title card's creation time is the project's date, so backups don't pile up at the top
    of the library's recent view.
- **Description.** Every uploaded item (up to 1000 characters) carries `AutoCut backup ·
  <project> · <item name> · <kind> · fp <size>/<fingerprint> · recipe <hash>`. Restore can then
  match items from the album alone.
- **Album.** It is named `AutoCut backup · <project name>`, created by the app, and its
  enrichment text names the project file. A local manifest `<project>.backup.json` beside the
  project, and the `backup` entries in each item's record, hold the full mapping.
- **Job.** The job:
  - reports the total size before it starts and asks for confirmation above a threshold
    (default 2 GB, set in Settings);
  - can be cancelled, and resumes, writing each item's `backup` entry as it lands;
  - stays within the Library API quotas (`batchCreate` at most 50 per call, retries capped);
  - needs no GPU.

  `backup.status {sequence?}` shows what is backed up, what is pending and what failed.
- **Consent.** It uses the existing `photos auth --albums` grant (both scopes). Without it the
  job stops with `ALBUMS_CONSENT`.

### 6. Surfaces

- **Commands:** `provenance.show`, `provenance.scan`, `provenance.atRisk`,
  `provenance.restore`, `backup.run`, `backup.status`.
- **CLI:** `filmcraft-cli provenance show|scan|at-risk|restore` and
  `filmcraft-cli backup run|status`.
- **MCP:** `provenance_restore` and `backup_project` (long jobs with progress).
- **UI:**
  - Project panel gets a "Source" column (origin + short pointer) and a "Backed up" column.
  - Metadata panel gets a read-only Provenance section.
  - File ▸ Back Up to Google Photos…
  - The Link Media dialog gets "Restore from source…", which runs `provenance.restore` for the
    missing items.
  - Every control gets an automation id.
- **Docs:**
  - new `docs/provenance-and-backup.md`;
  - `crates/gphotos/README.md` (reading the app's own uploads);
  - agent guide: restore steps, the backup step in the final checklist, and at-risk before a
    cleanup;
  - `docs/autocut-features.md`.

## Tasks

Free ids: AV251–AV259, then AV290 and up. AV260–AV289 are taken, except AV271–AV274, which
are unused.

### Phase 0: check what Google gives back (needs the user's OK; no code merged)

- [x] **Round trip of the app's own uploads.** Create a test album named `AutoCut backup test`
  and upload a PNG, a 10-second MP4 with AAC audio, and the same with FLAC audio. Read them
  back through `appcreateddata` (`mediaItems:search` by album, `=d` / `=dv`), then compare
  bytes, codecs and length. Record what Google keeps and whether FLAC-in-MP4 is accepted and
  played. The user deletes the test items in Photos afterwards: the API can't.
- [x] **Result (7 December 2026).** The round trip ran with AV257's `filmcraft-cli photos uploaded`
  and `photos fetch`. All three items were listed with their descriptions, and both videos were
  `READY` within minutes. Nothing came back byte for byte:

  | Uploaded | Came back |
  |---|---|
  | PNG 1920×1080, RGBA (fully opaque), 43.6 KB | PNG, RGB without alpha, plus `sBIT` and `zTXt` chunks, 11.4 KB. **Pixels identical.** |
  | MP4: H.264 1080p + AAC 256 kb/s 48 kHz, 442 KB | Re-encoded: H.264 1080p + AAC 44.1 kHz, 212 KB; the audio track grew from 10.048 s to 10.077 s |
  | MP4: H.264 1080p + FLAC 24-bit 48 kHz, 812 KB | Accepted, but re-encoded to the same H.264 + AAC 44.1 kHz 16-bit, 211 KB. **FLAC is not kept.** |

  So through the Library API, stills keep their pixels; a PNG with real transparency wasn't
  tested, so assume its alpha is lost. Video and audio always come back re-encoded, and no audio
  format survives. Photos copies of video and audio are therefore lossy restores (step 3 marks
  them so), and FLAC gains nothing there. The user deletes the three test items and the test
  album in Photos; the API can't.

### Phase 1: record (no network)

- [x] **AV251 Provenance record.** `filmcraft-project` `provenance.rs`: the typed record,
  bounded parse (64 KiB, depth and array caps), `to_metadata`. Engine helper
  `provenance::record`, plus `provenance.show`. Tests: hostile values, round trip, project
  import keeps it.
- [x] **AV252 Record imports.** Local import (path, identity, capture date), picker sidecar →
  `googlePhotos`, `photos pick|add`, Insta360 import and download, `catalog.importEditPlan`
  per item.
- [x] **AV253 Record generation recipes.**
  - `audio.generate`: sounds, music and stems (request + seed + SoundFont key; deterministic).
  - `music.generateNeural`: full request + weights pin.
  - `generate.*`: provider id/version + arguments + seed.
  - TTS and narration model pins.
  - EffectCraft, motion graphics, video template frames.
  - Voice-over recording as `recorded`.

  Test: `audio.generate` replayed from its recorded recipe gives the same identity.
- [x] **AV254 Record derived copies** (upscale, interpolate, remove object, room echo, voice
  isolation, separate voices, reduce noise), with `inputs` by fingerprint.

**Progress (7 December 2026).** AV251–AV254 and AV257 are built, tested and merged. AV257 ran
the Phase 0 round trip above. Code behind the `neural-voices` and `separation` features, and the
neural music, EffectCraft and RAEA recipes, compile but have no test that runs them here: those
need models that aren't installed.

- AV251: `filmcraft_project::provenance` (typed record, bounded `parse`, `merge`,
  `to_metadata`, `merge_into_item`) and the engine's `provenance` module (`record_in` inside
  an edit, `record` into the caller's undo step, `record_step` for commands that fold their
  steps; `provenance.show`, its label in the 12 catalogs). The key is internal metadata: not a
  Metadata panel field or a column, not settable with `metadata.set`, skipped by Find's "All"
  search (its own `metadata:autocut.provenance` column reads it).
- AV252: every import through `import_source` records `local` (path, identity, capture date);
  a picker sidecar adds `googlePhotos` (`pickerReencode` for video), also to a pick the project
  already holds when it is picked again (`file.import` with `reuse`); Insta360 import and
  download add `insta360`; `catalog.importEditPlan` adds `frameAtlas` per item. Origins rank
  local < frameAtlas < the rest in a merge.
- AV253: recipes for `audio.generate` (sounds, music, stems; replayed bit-exact in a test),
  `music.generateNeural`, `generate.*` (with the tool runs; the tools have no version), narrations
  (`tts.create`, `tts.edit`, script narration: settings and the voice's model pin; the script
  stays in `Project.narrations`), `motion.render` and `effectcraft.renderTemplate`; voice-over
  takes as `recorded`. SHA-256 only where the bytes were in memory. Video template frames import
  nothing, so they record nothing.
- AV254: derived copies are listed in the source item's record under `copies` (not as the
  item's own recipe: the item keeps its origin), one per kind (`upscaled`, `interpolated`,
  `cleaned`, `dereverbed`, `voice1`, `voice2`), each with the copy's file identity and a recipe
  whose `inputs` name the item by fingerprint. Separate Voices records its two files on the
  clips' media when the job finishes (its own undo step; a `path` run has no item). Voice
  isolation and Reduce Noise write no copy (a live effect and a live interpretation setting),
  so there is nothing to record.

### Phase 2: find and restore without the cloud

- [x] **AV255 `provenance.scan` and `provenance.atRisk`.** Backfill from cache paths, sidecars,
  narrations, Log Notes, generated folders and the FrameAtlas loopback MCP. Add the
  `delivery.preflight` provenance warning.
- [x] **AV256 `provenance.restore`, local steps.** Cache, FrameAtlas `local_path`, identity
  search, deterministic replay, non-deterministic replay with `allowLossy`, picker re-pick with
  `allowChrome`. Relink and record how. Tests with fake services; the picker path uses a fake
  agent.

**Progress (13 December 2026).**

- AV255: engine `provenance_scan`. `provenance.scan {items?, write?}` reports per item what it
  found and how sure it is: `file` (the identity recorded at import), `googlePhotosCache` (the
  `google-photos/cache/<id>/` folder), `pickerSidecar`, `narration` (a `tts.create` recipe from
  `Project.narrations`), `logNote` (a `music.generateNeural` recipe from the Log Note and
  Description, only for a model AutoCut knows), all `certain`; `generatedFolder` (`Generated
  Audio`, `Generated`, `Narrations`, `Generated Image 3.png`…; `Voice-over Recordings` gives
  `recorded`) and a unique FrameAtlas match, `likely`; a weak match, `possible`, is reported and
  not written. `write: true` writes the rest as one undo step. `provenance.atRisk {sequence?}`
  walks every clip of every track, nests and subclips followed, and lists the media with no
  deterministic recipe, no source pointer (Google Photos, FrameAtlas, Insta360) and no backup;
  `lost` counts those already missing, `restorable` lists the missing ones that can come back.
  `delivery.preflight` has a `provenance` check at the Reflex tier: one finding naming the
  at-risk items, a warning that never blocks (`provenance: false` skips it).
- **FrameAtlas is not connected.** AutoCut has no client for FrameAtlas's loopback MCP yet (only
  `catalog.importEditPlan` takes a handoff). Scan and restore ask the catalogue through the
  `AssetCatalog` trait (`Session::provenance.catalog`); nothing installs one, and their reports
  say "not connected". The tests use a fake.
- AV256: engine `provenance_restore`. `provenance.restore {items | all, dryRun?, allowLossy?,
  allowChrome?, roots?, dir?, searchSeconds?, maxFiles?, maxDepth?, wait?}` is a job (progress,
  `jobs.cancel`, the report as `restore` in `jobs.list`). Per missing item it tries, in order: the
  picker's cache by media item id, FrameAtlas's `local_path`, then one bounded walk for all items
  (by identity; by name for items imported before identities) over the project's folder, the
  folders of its media, the missing file's own folder and `roots` (default: Movies, Videos,
  Pictures, Music, Downloads, Desktop); a deterministic recipe replayed in a fresh session into
  `Restored Media/item <id>/` (`audio.generate`, `tts.create` with the script from the project,
  `music.generateNeural`; other commands say "not built yet"); the backup album (skipped: the
  `BackupSource` seam for AV290); a lossy replay with `allowLossy`; one picker session for all
  Google Photos items with `allowChrome` (`Repicker`, installed in the app and the CLI over the
  picker agent's `items` request). A replay whose identity differs is reported "regenerated,
  differs" with its file and never relinked; a cached download that is not the same bytes is
  used only with `allowLossy`. Found files pass Link Media's checks (identity for the exact
  steps, the length always) and are relinked in one undo step, `restored: {method, exact, at,
  path}` joining the record (a new block in the record format). A Script with marked takes on
  the item is left for review. `dryRun` and a cancelled job change nothing.
- For Phase 4 (AV293): the storage-cleanup runbook step in `docs/autocut-agent-guide.md`
  (`provenance.atRisk` on every project before a folder is removed) was not written here, because
  that guide was another session's work in progress.

**Notes for Phase 3 (from Phase 2, 13 December 2026).**

- §1's record format gains the `restored: {method, exact, at, path}` block (AV256).
- Derived copies live under the source item's `copies` (AV254), not as items of their own, so
  `backup.run` walks `copies` as well as items whose origin is `generated` or `recorded`.
- Backup dedupe uses the item's current identity, not the record's `file` block: after an inexact
  restore the record still describes the original file.
- AV290 implements `BackupSource::fetch` (record, folder, cancel → the file, and whether it is
  lossy) and installs it in `Session::provenance.backup`.
- [ ] **AV333 FrameAtlas loopback client.** Scan, restore and future backup matching ask FrameAtlas
  through the `AssetCatalog` trait, which nothing installs yet. Write the client for FrameAtlas's
  loopback MCP (decided 2026-11-22), installed in the app and the CLI, with a fake in tests.

### Phase 3: back up

- [x] **AV257 Read the app's own uploads** (`crates/gphotos`): `mediaItems:search` by album,
  `mediaItems.get` by id, download `=d` / `=dv` into a fresh folder under the data dir. Hostile
  answers are bounded, as upload is. Tests through `Transport` fakes.
- [ ] **AV258 Backup packaging.** Audio → MP4 title card with AAC 256 kb/s (Phase 0: Google
  turns FLAC into AAC anyway), stills → PNG, video as is. Descriptions and the local manifest.
  Tests: the card decodes back to the same length.
- [ ] **AV259 `backup.run` and `backup.status`.** Album per project, dedupe by fingerprint
  across projects, size estimate and threshold, resume and cancel, a `backup` entry per item;
  the trigger after `publish.run`.
- [ ] **AV290 Restore from the backup album.** Step 3 of `provenance.restore`: unpack the
  cards, mark lossy results.

### Phase 4: surfaces and docs

- [ ] **AV291 UI.** Project panel columns, the Metadata panel section, File ▸ Back Up to Google
  Photos…, Link Media "Restore from source…", automation ids.
- [ ] **AV292 CLI and MCP** (`provenance …`, `backup …`, `provenance_restore`,
  `backup_project`).
- [ ] **AV293 Docs.** `docs/provenance-and-backup.md`, gphotos README, the agent guide (final
  checklist, cleanup rule, restore runbook), features list.

### How to run it

- Phase 1 (AV251–AV254) and AV257 touch different crates (`project`/`engine` vs `gphotos`) and
  can run as two lanes: at most two at once, `CARGO_BUILD_JOBS=2`, fmt + own tests only.
  Phases 2–4 follow on main.
- One full `cargo xtask ci` on main at the end, then ask before pushing.
- Live checks on a copy of the data dir and copies of project files, never on the user's media.
- One real backup of a finished project only with the user's OK, after showing the size.

## Decisions for the user (to ask before the phase that needs each)

- **B1 Audio format in Google Photos** (after Phase 0): Phase 0 answered the first half. Google
  turns FLAC-in-MP4 into AAC 44.1 kHz and re-encodes AAC too, so in Photos the choice is AAC
  256 kb/s: FLAC gains nothing.

  What's left to decide is whether to add a Google Drive app folder (`drive.file`: the app sees
  only its own files; a new consent) for exact WAV/FLAC copies and the project file itself.
  Photos can't hold a project file, and video and audio come back re-encoded.

  Recommendation: AAC in Photos, plus the Drive app folder for exact copies of audio and the
  project file. Ask before Phase 3.
- **B2 What "final" means for the automatic trigger.** Recommendation: a successful YouTube
  publish, or `backup.run` called by the 4K-final step of the agent guide. Exporting alone
  doesn't trigger it.
- **B3 Scope.** Recommendation: only media the final sequence uses, not every generated item
  in the project; unused takes stay local.
- **B4 The user's own recordings** (voice-over takes, recorded on this Mac): recommendation:
  include them. They are the one thing no recipe can make again.
- **B5 Backfill for videos already published** whose projects are on disk: recommendation: run
  `backup.run` on each after Phase 3, one project at a time, with the size shown first.

## Risks

Accepted by the user on 6 December 2026.

- **Library clutter.** App uploads appear in the user's Photos library, not only in the
  album, and the API can't archive them. Dedupe keeps the count down, and the title cards and
  project dates make them easy to recognise.
- **API change.** Google retired Library scopes once already (31 March 2025). Recipes and local
  pointers are the primary record; the album is a fallback.
- **Re-encodes.** Camera footage restored through the picker is never bit-exact. The Photos
  web download is the exact path and needs the user's OK each time.
- **Storage and quotas.** Uploads count against the user's Google storage, and the Library API
  has a daily request quota. The job estimates both before it starts.
