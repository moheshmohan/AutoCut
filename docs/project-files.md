# Project files

FilmCraft projects are `.fcproj` files: UTF-8 JSON with an explicit schema version. Reading and
writing them is `crates/format` (`filmcraft-format`); the engine's `file.*` commands use it.

## Format

```json
{
  "format": "filmcraft.project",
  "schema_version": 13,
  "generator": "FilmCraft 0.1.0",
  "project": { "name": "…", "settings": { … }, "root": { … }, "items": { … }, "next_id": 48 },
  "view": { "open_sequences": [21, 50], "active_sequence": 50, "sequences": { "21": { "pps": 40.0, "scroll": 0.0, … } } }
}
```

- `schema_version` is the version of the whole document. This build reads every version from 1 up
  to `filmcraft_format::SCHEMA_VERSION` and writes the version the project needs
  (`filmcraft_format::schema_for`): v18 for a project without camera raw settings or Lined Script
  items, v19 with raw settings, v20 with a script (see [Optional steps](#optional-steps)).
- `project` is the serialized `filmcraft_project::Project` (bins, media clips, sequences, tracks,
  clips, effects, keyframes, markers). Media is referenced by path, never embedded.
- Files are written compact (no indentation). A 2,000-clip project is about 1.4 MB.
- `view` (optional) is what was open when the project was saved: the Timeline's sequence tabs in
  order, the active one, each sequence's zoom, scroll and track heights, and each sequence's
  playhead (`filmcraft_project::ProjectView`). It is beside the project, not in it: it is not part of the
  edit, never an undo step, and changing it does not mark the project as changed. Opening a
  project restores its sequence view when the Timeline preference "Restore open sequences when opening projects"
  is on. Lined Script independently restores its open tabs in order and its active tab
  (`script_tabs`, written only when a script tab is open; a null tab ID is the built-in Help
  script, whose edits live only in memory). It is outside the schema version: older builds ignore
  it, ids that are not sequences (or, for tabs, Script items) and numbers out of range are dropped
  or clamped (a playhead also snaps to a frame of its sequence), and a `view` that cannot be read
  is ignored (the project opens on its first sequence and the Help script, as it does without one
  or with no open sequence in it).
- A coordinate of an effect's point parameter may be `null`. Point parameters use NaN for "auto"
  (the frame centre, or the source centre for `anchor`), and JSON writes NaN as `null`; it reads back
  as "auto". Placing a clip resolves these points at once. An interchange import resolves them
  too, except the `anchor` of a clip whose media file was not found. That one stays "auto", and
  the renderer centres it, until Link Media (`media.relink`, `media.autoRelink`) reads the file
  and with it the real picture size; a file that merely comes back at its old path does not
  change it. `null` anywhere else is a damaged file.

### Effects that changed after a project was saved

Some effects were changed to act like the reference, or to look new, after projects were saved
with them. A new instance of such an effect carries a hidden flag among its parameters; an
instance saved without it keeps the behaviour it was made with, so a saved project renders and
sounds as before. The flags are not parameters: Effect Controls, `effects.list` and
`mixer.inspect` don't show them, the parameter, keyframe, mixer and choreography commands refuse
them, and Reset leaves them as they are. No schema step is involved.

| Flag | Effect | New instances |
|---|---|---|
| `reference_sign` | VR Projection, 3D Rotate, Lens Distortion | Pan, X/Y Rotation and Curvature turn the reference's way; Lens Distortion also bends, decentres and fills (Fill Alpha, Fill Color) like it |
| `reference_stereo` | Convolution Reverb | each channel of a pair keeps its own reverb (a saved one sums to mono) |
| `convolution_room_decay` | Convolution Reverb | Room Size below 100 % shortens the tail and leaves the early reflections in place (a saved one squeezes the whole impulse) |
| `fft_linear_hz` | FFT Filter | Linear runs in hertz and is the default (a saved one runs on a log axis, Smooth when it has no Interpolation) |
| `held_level` | Dynamics | the gate and expander read a level held for 25 ms, so a tone's zero crossings don't close them (a saved one reads each sample's own peak) |
| `reference_light_leaks` | Light Leaks | the washes and streak below |

A field a saved instance lacks takes the value it had then, where a default changed (Lighting
Effects, Camera Blur, Edge Feather, Strobe Light, Brush Strokes, DeEsser, Notch Filter, Scientific
Filter, Chorus/Flanger, Flanger, Phaser, and the effects above).

FCP7 XML and FCPXML carry declared parameters only, and two of the flags, `held_level` and
`convolution_room_decay`: a file written before them, or by another application, reads as an
instance saved then. They hold the reference's directions (a saved
instance is written turned round, so the file shows the same picture), and every effect read back
from them is a new instance. An export warns about what a file read back can't give back as it
was: a saved Convolution Reverb's mono sum, a saved FFT Filter curve, a saved Lens Distortion that
bends or decentres, an animated Lens Distortion Fill Color, and a saved Light Leaks. OTIO keeps the
whole instance, flags and all.

#### Light Leaks in older projects

New Light Leaks effects draw two animated washes, a drifting band and a diagonal streak.
They start with muted violet and cyan, Intensity 100%, Direction 60°, Scale 100%, Speed 1
and Screen blending. Set Speed to 0 to hold the pattern still.

An effect saved with the older noise pattern keeps that look. Reset restores its original
orange and pink colours, 70% intensity and 30° direction. To switch to the new look,
remove the old effect and apply Light Leaks again.

Use a FilmCraft project or OTIO to keep the older look when moving a sequence.
FCP7 XML and FCPXML load Light Leaks with the new washes on reimport.
FilmCraft warns on export when this will change a saved effect.

### Reuse work from another project

Choose **File ▸ Import…** and select a `.fcproj`, or import it from the Media Browser. Its bins
and items appear in the current Project panel bin. Open an imported sequence from that panel to
edit its tracks, effects, transitions, keyframes and graphics. The current project's name,
settings, notes, taste profile and open tabs stay as they are. Each imported project is one undo
step. Transcripts, narrations, source graphics, search bins, LUTs, and AutoCut's speech and scene
analyses and motion tracks come along, re-keyed to their new ids.

Media and proxy paths are read relative to the imported project's own file (a project and the
media beside it can be imported from anywhere), and the original files are used in place. Missing
originals and proxies are listed under File ▸ Link Media…. The imported project file and its media
are left untouched. When the current project is saved, those paths are stored relative to its own
file where they can be.

Use `file.import {paths: ["source.fcproj"], bin?}` through automation or
`filmcraft-cli --project destination.fcproj --save import source.fcproj` from the shell. The
result lists new timeline ids in `sequences`; each native-project entry under `documents` has
`path`, `items`, `sequences` and `missingMedia`. Media Browser drags (`mediaBrowser.import
includeProjects:false`) and Paste leave project files out.

### Schema history

| Version | Since | Shape |
|---|---|---|
| 1 | M0 | the bare `Project` object with a `"version": 1` field |
| 2 | M11.1 | the envelope above; the project's own `version` field is gone |
| 3 | M10.2 | graphic clips (`ItemKind::Graphic` with text/shape layers); a no-op step for older data |
| 4 | M7.4 | Essential Sound: clip audio types and settings; no-op step |
| 5 | M8.8 | colour management: working space, Interpret Footage colour space, LUT library; no-op step |
| 6 | M11.7/M11.9 | media identity fingerprints, ingest settings; no-op step |
| 7 | M5.5 | effect masks: `masks` on effect instances with keyframable Bézier `Path` values; no-op step |
| 8 | M12 | multi-camera source sequences and clips, merged clips; no-op step |
| 9 | M10.5 | transcripts of media items (`project.transcripts`); no-op step |
| 10 | M3.10 | clip time interpolation, Hold Filters, Field Options, audio source channels, Modify ▸ Audio Channels map, subclip Restrict Trims; no-op step |
| 11 | M3.11 | search bins (`project.search_bins`), Flash Cue markers, Project Settings safe areas, capture format and scratch disks; no-op step |
| 12 | M10.7 | graphics design data: `TrackItem::graphic` (roll / crawl, responsive time, template link), `EffectInstance::layer` (layer uid, per-character styles, responsive pins), `project.source_graphics`; no-op step |
| 13 | Multi-stream audio | `MediaInfo::audio_streams` and `TrackItem::audio_stream`; older `audio` objects load as stream zero, missing clip indices default to zero; no-op step |
| 14 | M7.9 | narrations (`Project::narrations`, Text to Speech); no-op step |
| 15 | | project notes (`Project::notes`); no-op step |
| 16 | | motion tracks (`Project::motion_tracks`); no-op step |
| 17 | | the taste profile (`Project::taste`); no-op step |
| 18 | PX5.1 | keyframe eases: the `Spring`, `Steps`, `Wiggle` and `Custom` interpolations and a keyframe's optional `ease` (`spring`, `steps`, `wiggle`, `curve`, `perceptual`); older keyframes have no `ease` and load and save unchanged; no-op step |
| 19 | AV213 | camera raw Source Settings on media items (`Interpretation::raw`: white balance, exposure, highlights, demosaic quality, output colour space; upstream FilmCraft's schema 18); absent = as the file says; an optional no-op step: only projects with raw settings are written as v19 |
| 20 | AV215 | Script Project items (`ItemKind::Script`: lines with scene, page and screenplay element, setups with thumbnails and outline colours, linked takes with coverage, row colours, offscreen passages and source-frame marks); an optional no-op step: only projects with a Script item are written as v20 |
| 21 | AV220 | marker and label properties (upstream FilmCraft's schemas 16 and 17, #1435): `Marker::author`, `Marker::url` and `Marker::custom_color`, `custom_label_color` on project items and clips, and the saved project swatches `Project::custom_colors` / `custom_color_names`; new fields default empty and preset colours stay as they were; an optional no-op step: only projects that use one of them are written as v21, so older builds refuse them instead of dropping them on save |

### Migrations

Older files are upgraded on load, in memory, by a chain of single-step functions
(`filmcraft_format::MIGRATIONS`, where entry *i* upgrades v*i+1* to v*i+2*). Each step rewrites the JSON
document; after the last one the result is deserialized into the current model. To change the schema:

1. add a function `vN_to_vN1(doc: Value) -> Result<Value, String>` and append it to `MIGRATIONS`
   (`SCHEMA_VERSION` follows automatically);
2. add a small hand-made fixture of the old shape to `crates/format/tests/fixtures/` and a test that it
   loads;
3. never edit a migration that has shipped.

Fields added with `#[serde(default)]` don't need a migration: missing values take their defaults.
But when new data would make the file unreadable to an older build (a new enum variant such as
`ItemKind::Graphic`, a new required shape), bump the schema with a no-op step so older builds refuse
the file with the message below instead of failing with a parse error. Do the same when an older
build would load the file but silently drop new fields on its next save.

### Optional steps

A step can be optional: only projects holding the new data need it. A project that doesn't is
written at the version below the step, so older builds keep opening it. v19 (camera raw Source
Settings) and v20 (Lined Script) are optional: a project with neither is written as v18, which
AutoCut 0.15.0 still opens; one with raw settings is written as v19, and one with a Script item as
v20, which older builds refuse with the message under [Newer files](#newer-files) instead of
failing to parse it or dropping the new data on save. Optional steps are no-op migrations at the
end of the table (`filmcraft_format::OPTIONAL_STEPS`): a project that needs any later step is
written at that later version. A v18 file opened by this build is not an upgrade unless it holds
raw settings or a script; the first save that writes a newer schema over a v18 file keeps the v18
file as a backup, as below.

When you open an older file FilmCraft says so ("Upgraded project from schema v1 to v2"). The file
on disk is unchanged until you save. The **first save over it** keeps the original next to it as
`<name> (schema v1 backup).fcproj`, so an older FilmCraft can still open your work. A backup of
another project with that name stays: the new one is `<name> (schema v1 backup 2).fcproj`. This
goes for Auto Save's save of the current project and the first save after a crash recovery too.
When the original can't be read or the backup can't be written, the save stops and says why.

### Newer files

A file with a `schema_version` newer than the build supports is **refused**, not half-read:

> this project was saved by a newer version of FilmCraft (project schema v12); this build reads up to
> v11. Update FilmCraft to open it.

Reading it partially and saving it back would silently drop whatever the newer version added.

## Saving is atomic

Every write of a project file, auto-save, recovery snapshot or preferences file goes through
`filmcraft_format::atomic_write`:

1. write the bytes to a hidden temp file in the **same directory** (`.<name>.<pid>-<n>.tmp`);
2. `fsync` the temp file;
3. rename it over the target (an atomic replace on every supported OS);
4. `fsync` the directory so the rename itself is durable.

When both file and directory sync complete successfully on a filesystem that supports durable sync,
a crash, `kill -9` or power cut after the save leaves either the complete old file or the complete
new one. Some writable network filesystems, including some macOS SMB shares, support atomic
replacement but explicitly do not support durable file sync. FilmCraft still performs the atomic
rename there so an ordinary save is not refused, but the filesystem cannot guarantee which bytes
survive a sudden power loss. Failures before the rename remove the temp file and leave the old file
untouched. A directory-sync failure after the rename is treated as best-effort: the new file remains
published, and the old file is no longer present at the target path.

An auto-save is always a new file, so it is renamed to its name only if nothing has that name yet.
exFAT on macOS can't do that in one step: there FilmCraft first claims the name with an empty file,
and a crash in between leaves that empty file.

### When the file changed on disk

Atomic writes keep the file whole, but they don't merge: with one project open in two sessions (the
desktop app, `mcp`, `filmcraft-cli`), the one that saves last would replace what the other saved. So a
save first compares the project's file with what this session opened or last saved. If something else
is there now, **nothing is saved**, the project keeps its unsaved changes, and:

- the app asks: **Overwrite** replaces the other changes, **Save a Copy…** writes this session's work to
  a new file and leaves the other's alone, **Cancel** does nothing (`saveConflict.overwrite`,
  `saveConflict.saveCopy`, `saveConflict.cancel`). When the save was part of quitting, closing or opening
  another project, Overwrite and Save a Copy go on with that and Cancel stops it;
- commands (`engine.execute`, `command_run`, scripts) get an error starting with `projectFileChanged:`.
  `overwrite: true` saves anyway, `file.saveCopy` or `file.saveAs` with another path keeps both;
- `filmcraft-cli --save` (and `--save-as` naming the same file) reports that error, writes what the run
  made to `<name> (not saved).fcproj` beside the project (never over an earlier copy) and exits 1;
  `--overwrite` saves anyway. Over the bridge the app keeps the changes, and no copy is made;
- Auto Save's "also saves the current project" leaves the file alone and says so once. Its copies in the
  `Auto-Save` folder and the recovery journal go on as before.

Contents are compared, not times, so a network drive or cloud folder that only touches the file is no
conflict. Neither is a deleted file (it is written again), nor Save As onto some other existing file (the
file dialog has asked about that one). Save As onto the project's own path is a Save.

From the comparison to the rename a save holds an OS lock, so of two sessions saving at the same moment
the second sees what the first wrote. The locks are a fixed set of small files in `<data>/locks`, never
beside the project; a crash releases them. A save waits at most 5 seconds for the lock and then goes on
without it, as it does where files can't be locked. Two computers saving to one network share at the same
moment don't see each other's lock; each still compares first. `filmcraft-cli --save` runs also take
turns for their whole run ([agents.md](agents.md)).

A save through a symbolic link follows it. The file the link points to is replaced, with the temp file
in that file's folder, and the link stays as it was. A link to a file that doesn't exist is an error,
and nothing is written.

## Commands

| Id | Menu | |
|---|---|---|
| `file.save {path?, overwrite?}` | File ▸ Save (⌘S) | write to the project's path (or `path`); refused if that file [changed on disk](#when-the-file-changed-on-disk), unless `overwrite` is true |
| `file.saveAs {path, overwrite?}` | File ▸ Save As… (⇧⌘S) | write and adopt the new path |
| `file.saveCopy {path, overwrite?}` | File ▸ Save a Copy… (⌥⌘S) | write a copy; the project keeps its path and unsaved state |
| `file.revert` | File ▸ Revert | reload the last saved version, discarding changes |
| `file.open {path, force?}` | File ▸ Open Project… (⌘O) | returns `{schemaVersion, migrated}`, and `snapshot` when it replaced unsaved changes |

In the UI, Save / Save As / Save a Copy without a `path` show a file dialog.
Open Project… shows one too. In the desktop app, when the current project has unsaved changes, it
then asks *"Save changes to 'X' before closing?"* with **Cancel**, **Don't Save** and **Save**
(`openProject.*`), and the chosen project opens after Save or Don't Save (a file that fails to open
keeps the current project and its changes). File ▸ Open Recent and Home's Recent list ask the same
way, and so do New Project (`newProject.*`) and Demo Project (`openDemoProject.*`), from File ▸ New,
their shortcuts, Home's cards and, for Demo Project, the empty Timeline. An agent's
`engine.execute` (and so the MCP bridge's `command_run`) is not asked and runs at once;
[below](#replacing-a-project-with-unsaved-changes) is what becomes of the changes.

From the shell, `filmcraft-cli new <p.fcproj>` makes an empty project there (its folder too),
named after the file, and saves it; it never writes over a file. `--project <p.fcproj>` naming a
`.fcproj` that does not exist yet does the same before its command (`filmcraft-cli --project
"Akku Tesla.fcproj" --save photos pick --album …`). A missing path that is not a `.fcproj` is an
error, as an open of any missing file is.

### Replacing a project with unsaved changes

`file.newProject`, `file.newProjectFromTemplate`, `file.openDemoProject`, `file.open` (the open
project's own file too), `file.revert`, `file.recover` and `file.import` with `replace` first write
a project with unsaved changes to its auto-save versions, at once and in every session (the app,
`filmcraft-cli`, the headless MCP server). The answer's `snapshot` is that file; open it to have the
changes back. `file.listAutoSaves {name, dir}` lists a replaced project's versions; `dir` may only be
the open project's auto-save folder or one a snapshot went to.

- A project never saved, in a session without auto-save (the command line tool, a script), has
  nowhere for a copy. It is replaced as before, and the answer names it:
  `"discardedChanges": "<project name>"`. So it is in a browser.
- When the copy cannot be written (a full disk, a folder without permission), the command fails and
  the project stays. Save it, or pass `"force": true` to replace it anyway.
- Don't Save in the interface goes on either way.

## Auto Save

Preferences ▸ Auto Save (Edit ▸ Preferences ▸ Auto Save…, ⌘,; FilmCraft ▸ Settings… on macOS) works
like Premiere's:

| Setting | Key | Default |
|---|---|---|
| Automatically save projects | `autoSave.enabled` | on |
| Automatically Save Every N minute(s) | `autoSave.intervalMinutes` | 5 (1–1440) |
| Maximum Project Versions | `autoSave.maxVersions` | 20 (1–1000) |
| Auto Save also saves the current project(s) | `autoSave.saveCurrentProject` | off |
| Keep a recovery copy of unsaved changes | `autoSave.recoveryJournal` | on |
| Update it at least every N second(s) | `autoSave.recoveryIntervalSeconds` | 5 (1–600) |

At each interval, if the project changed since the last auto-save, a copy is written to the
`Auto-Save` folder next to the project as `<name>-YYYY-MM-DD_HH-MM-SS-<unix seconds>.fcproj` (local time, then the real time that orders
the copies, so a clock change at the end of daylight saving time cannot reorder them). An
unsaved project uses `<data dir>/Auto-Save/`. After each write the oldest copies beyond the limit are
deleted. Only files named exactly `<name>-<timestamp>.fcproj` or `<name>-<timestamp>-<unix seconds>.fcproj` are ever deleted. An auto-save is an
ordinary project file: open it with File ▸ Open Project. `file.listAutoSaves` lists them, newest
first. On macOS and Linux the folders FilmCraft makes for auto-saves and for the recovery journal below
can be opened only by the user who runs it (mode `0700`): the copies in them are whole projects, unsaved
ones too. A folder that is already there keeps its permissions.

Project Settings ▸ Scratch Disks can send auto-saves (Project Auto Save), render previews (Video
Previews), captured and generated media (Captured Audio and Video, also the default for proxies)
and audio previews to another folder. A folder named in a project file is used only when it is
inside the project's own folder or was chosen in Scratch Disks on this computer (remembered in
`autoSave.scratchFolders`). Otherwise FilmCraft uses the default location and says so when the
project opens. Folders on another computer or a device are never used.

Preferences are stored in `<data dir>/preferences.json`. The `prefs.*` commands read and change them.

How the Timeline is set up, whatever the project, is kept beside them in `<data dir>/timeline.json`
and comes back at the next start: the line between video and audio tracks, the track headers'
width, the track heights last used (which a sequence without its own saved view opens with), Show
Video Thumbnails and its mode, Show Audio Waveforms and View ▸ Dynamic Audio Waveforms. It is
written after a change, once the pointer that drags the change is up; a file that does not read
gives the defaults, and numbers out of range are brought into range (track heights to the track
height commands' 24–240). A sequence's own zoom, scroll and track heights stay with its project.

## Crash recovery

Premiere's auto-save can lose up to one interval of work. FilmCraft also keeps a **recovery journal**:

- Whenever the project has unsaved changes, a snapshot is written to
  `<data dir>/Recovery/<started>-<pid>[-<n>]/snapshot.fcproj`, plus `session.json` (time, revision, project
  name and path, and `basedOn`: the length and FNV-1a 64 hash of the project file as the session last
  opened or saved it). It is written about 1 s after the last edit, or after at most
  `recoveryIntervalSeconds` while edits keep coming. Saving the project deletes the snapshot.
- Each running FilmCraft holds an OS file lock on `<session>/lock`. When the process dies (crash,
  `kill -9`, power loss) the OS releases the lock.
- At startup, every other session directory whose lock can be taken and that has a snapshot is a
  recovery candidate. FilmCraft asks: *"FilmCraft quit unexpectedly while 'X' had unsaved changes.
  Recover unsaved changes from 2026-10-01 00:02:09?"*, with the buttons **Recover**, **Not Now** and
  **Discard**. Stale directories without a snapshot are removed. Journals of running sessions are
  never touched.
- Before asking, FilmCraft checks the project file the snapshot would be recovered over
  (`projectFile` in `file.recoveryList`, checked again while the prompt is open). If the file is no
  longer byte for byte the one the session last opened or saved (`newer`: it was saved again after
  the auto-save, by FilmCraft or another program such as `filmcraft-cli --save`), recovering would
  replace newer work with older changes. The prompt then warns *"The saved project is newer than this
  auto-save"* (with both times) and the primary button is **Open Saved Project**, which opens the file
  and keeps the snapshot; **Recover Anyway** and **Not Now** stay available, and File ▸ Recover
  Unsaved Changes… asks again later. The comparison uses the recorded fingerprint, so no clock is
  trusted. Journals written before fingerprints compare the file's modification time with the
  snapshot time instead; when that can't decide (the same second, or a snapshot time that is unset or
  in the future) or the file can't be read, the state is `unknown` and the prompt is just as cautious.
  A file that is gone (`missing`) also warns, with **Not Now** as the primary button. Only
  `unchanged` (and `untitled`, a never-saved project) keep **Recover** as the primary choice. None of
  this ever deletes recovery data.
- If discarding a recovery session fails, FilmCraft reports the error and keeps that session and
  the remaining candidates in the recovery list for retry. Sessions already deleted stay removed.
- Recovering loads the snapshot as an **unsaved** project with its original path, so Save writes
  over the original file (and [asks first](#when-the-file-changed-on-disk) if that was saved in
  between). The recovered state goes into the new session's own journal before the old
  journal is deleted; it keeps the old `basedOn`, so a project file saved in between still counts
  as newer if this session dies too.
- A normal quit with nothing unsaved removes the session directory. Quitting with unsaved changes
  (Quit, Cmd+Q or the window's close button) first asks *"Save changes to 'X' before closing?"*
  with **Cancel**, **Don't Save** and **Save** (Save on a never-saved project opens the Save dialog);
  Don't Save discards the changes and their snapshot. This prompt, like the ones before Close
  Project, New and Open, is modal: it shades the editor, and no click, shortcut or menu-bar command
  (other than Quit) edits the project behind it. A quit that does not ask (the control
  channel's `app.quit`, the OS ending the session) keeps the snapshot, marked `cleanExit`, and FilmCraft offers it on the next launch ("FilmCraft was
  closed while … had unsaved changes").

Desktop flags: `--recover` recovers the newest candidate without asking, and without the newer-file
check above (agents should rather start with `--no-recover` and read `primaryAction` from
`file.recoveryList`). `--no-recover` starts
without asking; the changes stay available through File ▸ Recover Unsaved Changes…. `--data-dir
<dir>` (or `FILMCRAFT_DATA_DIR`) moves the data directory. The default is `~/Library/Application
Support/FilmCraft` on macOS, `%APPDATA%\FilmCraft` on Windows, and `$XDG_DATA_HOME/filmcraft` or
`~/.local/share/filmcraft` elsewhere. A `portable.txt` file next to the executable (the Windows
portable zip ships one) makes it `data` next to the executable instead.

### Cost

The UI thread only gives the worker thread an `Arc<Project>`: the immutable snapshot the engine
already keeps for undo, passed through a channel. JSON encoding and all file I/O run on the
`filmcraft-autosave` thread. Measured on the development Mac (release build) with a 2,000-clip project
(`cargo test --release -p filmcraft-format --test fixtures -- --nocapture`):

| Step | Time | Size |
|---|---|---|
| encode, compact (what is written) | 2.5 ms | 1.4 MB |
| encode, pretty (not used) | 7.1 ms | 5.6 MB |
| decode | 4.6 ms | |
| atomic write + fsync (APFS SSD) | 30 ms | |

In the running app with the demo project, a recovery write measured 0.1 ms to encode and 27 ms to
write (two fsynced files).

## Commands

| Id | |
|---|---|
| `file.recoveryList` | candidates: `id`, `projectName`, `projectPath`, `savedAt`, `revision`, `cleanExit`, `projectFile` (`untitled` / `unchanged` / `newer` / `missing` / `unknown`), `projectModifiedAt`, `primaryAction` (`recover` / `openSaved` / `later`)… |
| `file.recover {id?, force?}` | recover (newest when no `id`), even over a newer project file (the result's `projectFile` says so; check `primaryAction` first). From the UI, `{}` opens the recovery dialog |
| `file.discardRecovery {id?, all?}` | delete a candidate's journal |
| `file.autoSaveNow` | write an auto-save now (if anything is unsaved) |
| `file.autoSaveStatus` | prefs, folders, last auto-save / journal times, last encode/write ms and bytes |
| `file.listAutoSaves {name?, dir?}` | auto-save files of the current project (or of a replaced one, by name and folder), newest first |
| `prefs.get {key?}` / `prefs.set {key, value}` or `{values:{…}}` / `prefs.reset {category?}` | settings (below) |

UI automation ids: `recovery.recover` (Recover, or Recover Anyway), `recovery.open` (Open Saved
Project), `recovery.later`, `recovery.discard`, `recovery.item.<n>`, `recovery.warning` (the warning text);
`revert.yes`, `revert.no` (File ▸ Revert asks first when invoked without params).

## Settings

Premiere's Settings dialog (app menu ▸ Settings ▸ <category> on macOS, Edit ▸ Preferences
elsewhere; General is Cmd+,; the window is titled "Preferences"). The values are user preferences,
not project data: they live in `preferences.json` in the per-user data directory (written
atomically on every change) and never touch the `.fcproj` schema. The file carries a `version`
(currently 2); older files are migrated on load, unknown dropdown values, bad colours and
out-of-range numbers are repaired to defaults/limits, and an unreadable file falls back to the
defaults.

Every value is a dotted key whose first segment is its category: `timeline.stillImageDuration`,
`labels.colors.rose.name`. `prefs.get` / `prefs.set` / `prefs.reset {category?}` reach them from the
CLI, the control channel and MCP; `prefs.set` rejects values that are not one of a dropdown's
choices. `prefs.schema {category?}` lists every category with its fields (label, kind, choices,
range, unit, current value, and `wired`: whether FilmCraft acts on it yet). `app.settings.<category>`
opens the dialog on a page.

| Category | Takes effect |
|---|---|
| General | At Startup (Show Home = demo project, Open Most Recent, empty project; recent projects are remembered on open/save), Show Tool Tips, Default Output Folder `defaultOutputFolder` (where Export mode, Quick Export and Export Frame go while no folder was chosen, and exports without a `path`; an explicit path or folder wins; empty (the default) = beside the saved project; `~/` is the home folder, a value that is not a whole path is ignored; not in the browser). Every project exports there, so a file name FilmCraft fills in is numbered when the folder already has it (`Sequence 01_2.mp4`) |
| Appearance | Appearance Mode `appearanceMode` (`auto` = Sync with system / `dark` (default) / `light`; the header button and View ▸ Appearance ▸ Next Appearance Mode cycle it), Dark Theme `darkTheme` (`darkest` (default) / `dark`), Light Theme `lightTheme` (`light`), highlight colour, accessible contrast. `colorTheme` (Darkest / Dark / Light) is legacy input: setting it (older files and clients, View ▸ Appearance ▸ a theme) selects that theme and fixes the mode to its family; a file without `appearanceMode` migrates to its theme's fixed mode. It is kept in line with the choices: the theme a fixed mode shows, the dark theme in Auto |
| Audio | Automatch Time, Large Volume Adjustment, automation keyframe thinning (linear, minimum time) |
| Audio Hardware | device class (cpal host), output device, I/O buffer size, sample rate, force document rate, Output Mapping (programme L/R → device channels) |
| Auto Save | the auto-save ring and the crash-recovery journal |
| Color | stored only (display colour management, EDR monitoring, HDR graphics white) |
| Graphics | new text layers: smart quotes, ligatures, default font |
| Labels | the 16 label names and colours (timeline, Project panel, Edit ▸ Label), label defaults for imported movies / video / audio / stills and new sequences, Label Color Presets: JSON files (`{"name", "labels": [16 × {"name", "color": "#rrggbb"}]}`) in `<data dir>/Label Presets`, built in: "Default" (the labels FilmCraft ships with), "Bright" (16 saturated hues) and "Roles" (B-Roll, Footage, Dialogue… named so the label defaults land on matching roles) (`labels.presets`, `labels.importPreset {path}`, `labels.exportPreset {path}`, `labels.deletePreset {name}`; `labels.preset` is the selected one) |
| Media | Indeterminate Media Timebase (frame rate of stills), Default Media Scaling (Scale to / Set to frame size when a clip of another size is edited in), Enable proxies |
| Media Analysis & Transcription | auto-transcribe imported clips (scope "all imported"), speech model, default language / auto-detect, speaker labelling (defaults of `transcript.generate`) |
| Media Cache | location (`<data dir>/Media Cache` by default, else a folder `FilmCraft Media Cache` made in the chosen one; unsaved projects' render previews live there), automatic deletion (older than N days / beyond N GB) and Delete… of FilmCraft's own cache files, never of others in that folder (`mediaCache.clean {all?}`, `mediaCache.info`) |
| Memory | frame cache budget of the monitors and thumbnails |
| Playback | preroll / postroll (Play Around, trim loop), Step forward/back many |
| Plugins | stub (no plugins) |
| Timeline | video / audio transition and still image default durations (frames or seconds), playback auto-scrolling (none / page / smooth), snap playhead, return to beginning at playback end, play after rendering previews |
| Trim | Large Trim Offset, Selection tool picks roll (on the cut) / ripple (on the edge) without a modifier, playhead determines trim loop |

The remaining fields are kept for parity and shown, but have no effect yet (`wired: false`).

UI automation ids: `settings.category.<id>`; `settings.<key>` for every control (for example
`settings.timeline.autoScroll`, `settings.labels.colors.rose.color`); `settings.<key>.<value>` for
the items of an open dropdown; `settings.<key>.browse`, `settings.<key>.hex`;
`settings.mediaCache.clean`; `settings.help`, `settings.reset` (this page back to its defaults),
`settings.cancel`, `settings.ok`. The open dialog's page and draft are `ui.settings` in `ui.inspect`;
`ui.set {"settings": {"page": id, "values": {key: value}}}` edits the draft (OK applies it).

## Media: offline, relinking, proxies, ingest

Media is referenced by path. Each imported file also records its **identity**
(`MediaClip::identity`): the size and a 64-bit fingerprint of the size, the first MiB and the last
MiB. Reading 2 MiB is cheap on any file, and it tells a moved original from a different take with
the same name. The field is optional (`skip_serializing_if`); it and `ProjectSettings::ingest` came with schema
v6, so builds that would drop them on save refuse the file instead. Projects from older builds
have no identity, so relinking them skips the fingerprint check.

### Offline media

- **Opening a project** checks every file (`media.findMissing`). Missing items don't stop the open.
  They render the **offline slate** (`crates/render/src/offline.rs`, our own design: a red striped
  field, a warning triangle, "MEDIA NOT FOUND", the file name and a hint), their audio is silent,
  and the app opens the **Link Media** dialog. `file.open` returns `missingMedia`.
- **Make Offline** (`media.makeOffline {items?, deleteFiles?}`) sets `MediaClip::offline`. The clip
  then shows "MEDIA SET OFFLINE" even though the file exists, until it is linked again. Files are
  deleted only with `deleteFiles: true`, and never the pictures of an image sequence among the items:
  only its first picture is recorded, so the others can't be checked. `errors` says which
  pictures were kept for that; a file kept for another reason is only missing from `deleted`.
- The media pool caches sources per item **and** per reference (path, offline flag). So relinking,
  Make Offline and undoing either take effect on the next frame.
- **Stored paths.** Media and proxy paths read from a document (the project file, a project
  template, an interchange file) are opened only when they name a file on this computer or on
  the network share the document itself is on (`crates/engine/src/doc_path.rs`, built on
  `craft-docpath`); a relative path is taken from the document's folder. Other paths (another
  computer, a device) count as missing: the item shows the offline slate, the open says why, and
  the Link Media dialog lists it. A file imported or linked in this session is opened as given.
- **Paths are written relative to the file** (AV192, upstream #3067). Save, Save As, Save a Copy,
  auto-saves, the recovery journal, project templates, Export Selection as Project and the
  Project Manager write each media and proxy path relative to the file they write (`media/a.mov`,
  `../Footage/b.mov`) whenever that resolves back to the same file, so a project folder moved
  with its media to another folder, drive or computer opens with its media found. A path with
  no relative form (on Windows another drive, or another share) stays absolute; on macOS and
  Linux every local path has one, so media elsewhere on the disk or on another volume is written
  relative too (`../../Volumes/Drive/b.mov`). At open every stored path is resolved to its
  file, so the session holds absolute paths; a project written by an older build (absolute
  paths) opens and resolves exactly as before. Interchange exports (FCP XML, EDL, AAF, ALE…)
  write the resolved absolute files, since other apps open them.
- **Relative and saved locations** (upstream #5568). For each path stored relative, the file also
  keeps the file's absolute path (`project.saved_media_paths`, by media item). Opening tries both
  and uses the first that names a regular file, so a project file copied away from its media,
  such as a template duplicated for each video, still finds it. The preference
  `media.findMedia` picks the order: `relativeFirst` (the default) or `savedLocationFirst`
  (`prefs.set`; it has no Settings row yet). It matters only when both paths name a file, for
  example a template folder copied whole while the original is still in place: relative first
  uses the copy's media. Both paths follow the stored-path rules above. The saved paths are used
  up at open, so a loaded project holds none. The field is optional and needs no schema step: a
  build that does not know it opens the file and only loses the fallback. A file saved before
  this has relative paths only; a copy of one that has lost its media needs Link Media once, and
  saving it again stores both.

### Link Media

| Command | |
|---|---|
| `media.findMissing` | `{missing: [{item, name, fileName, path, status: missing\|offline\|proxyMissing, duration, startTimecode}]}` |
| `media.status {item?}` | per item: `online`, `missing`, `offline`, `unreadable` or `generated`, plus identity and proxy |
| `media.linkMedia` | File ▸ Link Media… (rescans; the UI opens the dialog) |
| `media.relink {item, path, force?, confirmScriptSameFootage?, relinkOthers?=true, alignTimecode?, match?}` | check, link, then the others |
| `media.autoRelink {from, to}` / `{folder}` | batch relink: a folder-prefix remap, or a search of a folder tree |
| `media.search {folder, item?, exactName?=true}` | ranked candidates with `ok`, `identityMatch`, `problems` |
| `media.replaceFootage {item, path}` | force relink (Replace Footage); still checks Script marks |
| `media.offlineAll` | close the dialog and leave the rest offline |

`match` selects which properties must agree. Each defaults as shown:

- `fileName` (true): the file name stem;
- `extension` (true);
- `clipId` (true): the fingerprint; a mismatch is refused with "not the same file…";
- `duration` (true): within one frame;
- `mediaStart` (false): the start timecode;
- `metadata` (true): frame size, frame rate and audio channels.

A file of another frame size (the original of a proxy) links with `metadata` off or `force`. Motion's
Anchor Point then keeps its spot in the picture, scaled by the new size over the old one, keyframes
too. Position (sequence pixels) and Scale (relative to the source) stay as they are.

`force: true` bypasses the media matching checks, but not the Script mark review described below.
**Relink others automatically** works out the folder remap from the
file just linked, by dropping the common trailing path components (`/Volumes/A/shoot/a.mov` →
`/Users/me/shoot/a.mov` gives `/Volumes/A` → `/Users/me`). It applies the remap to the other missing
files and checks each one. It also looks in the new file's folder. Windows and macOS separators both
work. **Align Timecode** keeps clips on the same timecode when the new file starts at a different
timecode: the clips' source in-points, keyframes, marks and markers move with it
(`Project::shift_media_time`). One relink, together with the files it pulls along, is one undo step.

Script takes refer to the same Project media items as sequence clips. Relinking an offline item to
its original file preserves Script marks and candles. If a relink candidate cannot be verified as
the same file and a linked Script take has marks, the command stops before changing any media.
The Link Media dialog asks for an explicit same-footage confirmation; command clients may pass
`confirmScriptSameFootage: true` after review. This preserves the marks; to use different footage,
replace the take in the Script window instead.

Link Media dialog automation ids: `linkMedia.row.<n>`,
`linkMedia.match.<fileName|extension|clipId|duration|mediaStart|metadata>`, `linkMedia.alignTimecode`,
`linkMedia.relinkOthers`, `linkMedia.folder`, `linkMedia.browse`, `linkMedia.exactName`,
`linkMedia.search`, `linkMedia.candidate.<n>`, `linkMedia.preview`, `linkMedia.link`,
`linkMedia.locate`, `linkMedia.offline`, `linkMedia.offlineAll`, `linkMedia.cancel`,
`linkMedia.scriptMarks.cancel`, `linkMedia.scriptMarks.confirm`.
Make Offline: `makeOffline.keep|delete|ok|cancel`. In the Project panel, offline items get a
broken-link badge (`project.item.<id>.offline` in Icon view), and items with a proxy get a **P**
badge (`project.item.<id>.proxy`).

### Proxies

| Command | Menu | |
|---|---|---|
| `media.createProxies {items?, preset?, destination?, attach?=true, wait?}` | Clip ▸ Proxy ▸ Create Proxies… | background job; attaches when done |
| `media.attachProxies {item, path}` / `{items, paths, byName?, partial?}` | Attach Proxies… | duration within one frame and the same frame rate are required; size and aspect may differ. `items` and `paths` pair in order; `byName` pairs each file with the clip it is named for (`<name>`, `<name>_Proxy` or `<name>_Proxy <n>`, any case, whatever the extension) and refuses the batch when one has no match or more than one. `partial` (with `byName`) attaches the clear matches and answers with `skipped` clips (`item`, `source`, `reason`) and `unused` files. With several clips selected the menu asks for all their files at once and does this |
| `media.detachProxies {items?}` | Detach Proxies | |
| `media.reconnectFullRes {item, path}` | Reconnect Full Resolution Media… | link the full-resolution file of a clip that has a proxy |
| `media.toggleProxies {enabled?}` | View ▸ Toggle Proxies, monitor button | Preferences ▸ Media ▸ `media.enableProxies` |
| `media.proxyPresets` | | |

The presets use our own encoders:

- `prores_proxy_quarter` (default), `prores_proxy_half`, `prores_lt_half`: ProRes 422 Proxy or LT
  in MOV with PCM audio;
- `h264_quarter`, `h264_half`: H.264 + AAC in MP4.

Proxies go to `<media folder>/Proxies/<name>_Proxy.<ext>`, or to the chosen folder. Job progress is
in `jobs.list`. `Session::poll_persistence`, which the app calls every frame, attaches finished
proxies.

With proxies enabled, monitors, thumbnails and playback read the proxy. The proxy source reports
the original's size. The compositor derives its pixel scale from the frame it gets, so Motion and
pixel-size effect parameters (blur radii…) give the same picture at the proxy's resolution. A
320×180 clip with Motion and Gaussian Blur and a ½-size ProRes Proxy measures 44 dB PSNR against
full resolution (48 dB at ½ playback resolution). **Export always uses full resolution**
(`MediaPool::full_res_provider`). Toggling proxies bumps the revision so caches refresh, but it is
not an edit and doesn't mark the project as modified.

**Cost.** These numbers are from `proxy_playback_perf_4k`, an ignored test: `RAYON_NUM_THREADS=1
cargo test --release -p filmcraft-engine proxy_playback_perf_4k -- --ignored --nocapture`. It plays a
2 s 3840×2160 H.264 clip (ffmpeg `testsrc2`, libx264) on one core of the development Mac and reports
milliseconds per frame:

| | decode (GPU path) | CPU composite at ½ | CPU composite at ¼ | proxy creation |
|---|---|---|---|---|
| full resolution | 9.2 | 277 | 201 | |
| ProRes Proxy ¼ | 8.9 | 150 | 35 | 17.8 s |
| H.264 ¼ | 0.7 | 131 | 48 | 8.9 s |

The test pattern is unusually cheap for H.264 to decode, so real camera footage gains more from
proxies. The CPU composite (YUV→linear conversion and resampling) is what proxies cut most:
5.7× at ¼ resolution, where the proxy needs no resampling.

Create Proxies dialog ids: `proxies.preset.<id>`, `proxies.destination`, `proxies.browse`,
`proxies.ok`, `proxies.cancel`. Monitor button: `program.transport.media.toggleProxies` (and
`source.…`). It is lit while proxies are on.

### Ingest settings

`project.ingestSettings {enabled, action: copy|transcode|createProxies|copyAndCreateProxies,
destination?, preset?}` (Project Settings ▸ Ingest) acts on media files directly imported with `file.import`:

- **copy** copies the file to the destination (default `<media folder>/Ingested Media`), checks the
  copy's fingerprint against the original, and then uses the copy;
- **transcode** writes the preset's format (default ProRes 422 LT) in the background and switches the
  clip to the result when it is done;
- **createProxies** makes proxies in the background and attaches them;
- **copyAndCreateProxies** does both.

Copied files keep their names when available; collisions receive a numbered suffix before the
extension (`A001 2.mov`) and never replace an existing file. Transcodes reserve distinct output
names for every clip in the import batch. Copies keep their source fingerprint, and each proxy
stays attached to its corresponding take.

`file.import` reports this under `ingest`: the copies, and the job that makes the transcodes or
proxies (`ingest.job.job`). With `wait: true` it returns when they are made and in use, in the import's
own undo step; a job that failed is then in `ingest.error` and among the `errors`, and the import
stands. Without it the job runs on, and the app, or a client's `jobs.list`, puts its results in place
once it ends. `filmcraft-cli` without `--bridge` always waits, also for the files another command
imports (`mediaBrowser.import`, `insta360.import`, a template's media), unless told `"wait": false`.

`file.import {reuse: true}` (what Google Photos picks use) does not import a file the project
already holds — at the same path, or the same content elsewhere (an ingest copy keeps its source
fingerprint): its item comes back in `items` and in `reused`, and is not ingested or transcribed
again. Without `reuse`, importing a file twice makes two items, as before.

## Project Manager

`file.projectManager` (File ▸ Project Manager…) makes a self-contained copy of a project:

```json
{"destination": "/path/Folder", "mode": "collect|consolidate", "sequences": [id], "excludeUnused": true,
 "handles": 30, "preset": "prores_lt", "includeProxies": true, "includePreviews": false,
 "projectName": "…", "dryRun": false, "overwrite": false, "wait": false}
```

- **collect** copies every media file that the chosen sequences use (following nested sequences and
  subclips), plus their proxies and render previews if asked.
- **consolidate** writes only the used range of each movie or audio file, plus `handles` frames on
  each side, with a transcode preset (`prores_lt`, `prores_hq`, `h264`). It then re-bases the clips'
  media time, so every edit, keyframe and marker stays in place. Stills are copied.
- **excludeUnused** drops media items and sequences that the chosen sequences don't use.
- **dryRun** returns the plan and the disk-space estimate (`originalBytes`, `resultBytes`, `files`)
  without writing anything.

The copy runs as a job. The project file (`<destination>/<name>.fcproj`) is written last, with the
new paths and fingerprints, so it opens with no missing media.

Dialog ids: `pm.seq.<id>`, `pm.mode.<collect|consolidate>`, `pm.preset.<id>`, `pm.excludeUnused`,
`pm.handles`, `pm.includeProxies`, `pm.includePreviews`, `pm.destination`, `pm.browse`,
`pm.calculate`, `pm.sizes`, `pm.ok`, `pm.cancel`.

## Effect presets

Effect presets (Effects panel ▸ Presets; Effect Controls ▸ right-click an effect ▸ Save Preset…) are
not part of the project. Built-in presets are defined in code (`filmcraft_engine::presets`); user
presets live in `<data dir>/effect-presets.json`, and `presets.export` / `presets.import` read and
write the same JSON format:

```json
{"format": "filmcraft.effect-presets", "version": 1, "presets": [
  {"name": "My Vignette", "description": "", "keyframes": "AnchorToIn",
   "source_duration": 2540160000000, "source_size": [1920, 1080],
   "effects": [ /* EffectInstance, exactly as in .fcproj: effect, enabled, params, masks */ ]}
]}
```

Keyframe times are relative to the in point of the clip the preset was saved from
(`source_duration` is that clip's media length in ticks). Applying re-times them: `Scale` stretches
them over the target clip, `AnchorToIn` / `AnchorToOut` keep their distance from the target's in /
out point. Point parameters, mask paths, feather and expansion are scaled by the target / source
frame-size ratio. Intrinsic effects (Motion, Opacity…) replace the clip's own instance; other
effects are added. `presets.applyEffect {preset, clip, index}` (Effect Controls ▸ right-click an
effect ▸ Apply Preset, which lists the presets that have that effect) sets up the effect already
there instead: it stays in its row, on or off as it was, with its keyframes outside the span the
preset animates; the preset's other effects are added. Applying is one undo step; saving, renaming, deleting and importing change the
library, not the project, and are not undoable. Files with another `format`, a newer `version` or
unknown effect ids are refused.
