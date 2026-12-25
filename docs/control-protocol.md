# Control protocol & MCP

## Desktop control channel
`filmcraft --control 9877` (or `FILMCRAFT_CONTROL_PORT`) listens on `127.0.0.1:<port>` (loopback only).
The examples use port 9877; AutoCut's docs used 9876 before 23 November 2026, which the Blender MCP
add-on takes by default. Any free port works: the app listens on the one `--control` names.
Every connection must prove it holds the session's token, 64 random hex characters, before any of
its requests is dispatched: once, with an `auth` request (upstream FilmCraft's protocol), or on every
request (AutoCut's own way, unchanged); see [Signing in](#signing-in). Missing or incorrect
credentials get an error and close the connection. Loopback alone does not restrict clients to the
desktop owner's OS account; the token does. It comes from one of two places:

- **No setup (AutoCut).** Without `FILMCRAFT_CONTROL_TOKEN`, the app makes a fresh token each time
  its control server starts and, once the port is its own, writes it to `<port>.token` in the
  per-user FilmCraft folder's `control/` (macOS `~/Library/Application Support/FilmCraft/control/`,
  Windows `%APPDATA%\FilmCraft\control\`, elsewhere `$XDG_DATA_HOME/filmcraft/control/` or
  `~/.local/share/filmcraft/control/`; `FILMCRAFT_CONTROL_DIR` overrides the folder). Only its owner
  can read the file (0600 in a 0700 folder on Unix); it is replaced at every launch and removed when
  the app quits. The CLI and MCP bridge read it for the port they are given, at each request, so a
  restarted app's new token is picked up:

  ```sh
  open -n --env FILMCRAFT_CONTROL_PORT=9877 AutoCut.app     # or: filmcraft --control 9877 &
  filmcraft-cli --bridge 127.0.0.1:9877 exec project.inspect
  filmcraft-cli --bridge 127.0.0.1:9877 call ui.screenshot path=/tmp/app.png   # any method below
  filmcraft-cli mcp --bridge 127.0.0.1:9877
  ```

- **A token you choose.** With `FILMCRAFT_CONTROL_TOKEN` set (64 hex characters) the app uses it
  and writes no file; clients started from the same environment send it. Without a valid value the
  desktop leaves the listener closed. Keep it private: don't put the value in command-line
  arguments, logs, checked-in MCP configuration, or shared files.

  ```sh
  export FILMCRAFT_CONTROL_TOKEN="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
  filmcraft --control 9877 &
  filmcraft-cli mcp --bridge 127.0.0.1:9877
  ```

A client takes `FILMCRAFT_CONTROL_TOKEN` when it is set, else the file (`filmcraft_automation::control_token`).
A script reads it the same way (Python):

```python
import os, pathlib
token = os.environ.get("FILMCRAFT_CONTROL_TOKEN") or (pathlib.Path.home() / "Library/Application Support/FilmCraft/control/9877.token").read_text().strip()
```

A reply takes at most 60 seconds. `{"ok": false, "error": "timeout"}` means the app is still running the
request, and it may well finish: look before sending it again. `"error": "not run: …"` means the app never
got to it (it was busy, or its window was not being drawn). The request was withdrawn, so it will not run
later and is safe to send again.

### Signing in

A connection's first request decides how it authenticates:

- **`auth` first** (upstream FilmCraft's protocol, the same wire format). The first request is
  `auth` with the token in its params; its reply echoes its `id` (`0` when it has none). The
  connection's later requests carry no token:

  ```json
  {"id": 1, "method": "auth", "params": {"token": "<FILMCRAFT_CONTROL_TOKEN>"}}
  {"id": 1, "ok": true, "result": {"authenticated": true}}
  {"id": 2, "method": "engine.execute", "params": {"command": "sequence.addEdit", "params": {"seconds": 3}}}
  {"id": 2, "ok": true, "result": {"cuts": 2}}
  ```

  - An `auth` without the right token (missing, not a string, wrong, `params` not an object) gets
    `{"id": 0, "ok": false, "error": "authentication required"}` and the connection is closed.
  - Once signed in, another `auth` gets `{"id": <its id>, "ok": false, "error": "already authenticated"}`
    and the connection goes on. A `token` sent on a later request is ignored.
  - Once signed in, a line that is not a request (not JSON, not an object, no string `method`) gets
    an error with the request's `id`, or a null `id` when none can be read, and the connection goes
    on, as upstream's does. The ninth such line closes the connection, so junk can't keep it busy.
  - Upstream's challenge handshake (`auth.challenge` and `auth {proof}`, HMAC proofs of the token)
    is not taken: its exact proof format is not in upstream's documentation, and AutoCut has no
    agent link that needs it. An `auth.challenge` gets `authentication required` with what to send
    instead, and the connection is closed.
- **The token on every request** (AutoCut's own, unchanged: the MCP bridge of 0.16.0 and earlier,
  scripts and runbooks use it). Every request carries the token as a top-level `token` string; one
  without it gets `{"ok": false, "error": "control authentication failed; closing the connection"}`
  before anything runs, and the connection is closed. On such a connection an `auth` request gets
  `already authenticated`.

  ```json
  {"id": 1, "token": "<FILMCRAFT_CONTROL_TOKEN>", "method": "engine.execute", "params": {"command": "sequence.addEdit", "params": {"seconds": 3}}}
  {"id": 1, "ok": true, "result": {"cuts": 2}}
  ```

Before a connection is signed in, any first line that is not a request (not JSON, an HTTP request
line, binary) gets one error and closes it, whichever way the client meant to sign in.

**Limits are AutoCut's for both ways.** Request lines may be up to 4 MiB, not counting the line
ending; upstream's documentation says 1 MiB, so every request a client written for upstream sends
fits. A longer line is refused and the connection closed. At most 16 connections are served at
once. A new connection has 30 seconds in all to be admitted (a signed-in `auth`, or a first request
carrying the token); upstream does not give its deadline's length.

**The CLI and MCP bridge** (`filmcraft_automation::BridgeClient`) sign each new connection in with
`auth`. An app that predates it (AutoCut 0.16.0 and earlier) answers that `auth` the way it answers
any request without a token, `control authentication failed`, and closes the connection: the bridge
then opens a new connection and sends the token on every request, as those apps require, and keeps
doing so for the rest of its life (newer apps take that too). The two refusals tell the cases apart:
`authentication required` means a new app refused the token, which is final. Against an old app
this costs one extra connection the first time, and nothing after.

Socket reads and writes time out after two minutes without progress, releasing the connection slot.
A new connection has 30 seconds in all to send its first request: blank lines or a line sent a byte
at a time don't extend that. Expiration closes the connection without an unsolicited reply;
reconnect before the next request (the CLI / MCP bridge does this automatically). Waiting for a UI
reply has its separate 60-second limit. A partial request that times out is not dispatched.

**A request is never run twice.** The app keeps no record of request ids, so a request that is sent
again runs again. The bridge therefore sends one again only when no byte of it was written. Once it was
sent, a lost connection or a missing reply is an error that ends "the request was sent, so it may have
run: it was not sent again, look at the app before you repeat it"; a client of your own should do the
same. So that the first request after a pause still gets through, the bridge drops a connection that has
been idle for 90 seconds, or that the app closed, before it writes to it. Only `jobs.list`, which
changes nothing, is asked for a second time when its answer is lost: it is what the wait for a long
command polls, and the export carries on in the app meanwhile.

If the port can't be bound (another program already listens on it) or the token is unusable, the
app still starts without its control server, says why on stderr and in `ui.inspect` → `control`
(`{port, listening, error}`); a port in use is named as such. A bridge that reaches a server which
is not FilmCraft's reports "not a FilmCraft control server: something else is listening on this
port", and one that hangs up without answering "closed the connection without a reply". A
successful reply echoes its request's `id`; the bridge treats one that doesn't as another program's.

One JSON request per line → one JSON reply per line. The app opts out of macOS App Nap
(`apps/filmcraft/src/app_nap.rs`): a hidden window would otherwise drop the whole process to
background priority, and on a busy machine it would stop answering.

**Only requests are read.** Every line must be a JSON object with a string `method` (`id` and `params`
are optional; blank lines are skipped). Until the connection is signed in, and on every line of a
connection that sends the token on every request, anything else gets one error reply
(`{"ok": false, "error": "… closing the connection"}`) and the server **closes the connection**, so
nothing sent after it on that connection runs. That covers text that isn't JSON, a JSON array or number,
an object without `method`, invalid UTF-8, and a line longer than 4 MiB (its `\n` or `\r\n` does not
count). An HTTP request (for example a
web page's cross-origin `fetch` to `127.0.0.1:<port>`) therefore can't smuggle a command in its body:
its request line is rejected first. A connection signed in with `auth` answers such a line with an
error and goes on (the ninth such line closes it, and so does a line over 4 MiB), as upstream's does. At most 16
connections are served at once; further ones get an error line and are closed. Clients that get an
error reply should reconnect. Transport: `apps/filmcraft/src/control_server.rs`.

Methods (handlers in `crates/ui-egui/src/control.rs`):

| Method | Params | |
|---|---|---|
| `engine.execute` / `ui.menu.invoke` | `{command, params}` | any engine or UI command id |
| `engine.commands` / `ui.menu.list` | – | command registry / menu tree |
| `ui.inspect` | – | UI state (tool, workspace, dock, timeline view, playback, fps…); `control` reports the control listener `{port, listening, error}` (`null` when neither `--control` nor a non-empty `FILMCRAFT_CONTROL_PORT` was given); `dialogs` lists the open dialogs `ui.dialog.*` drives, `{id, kind, command, fields, error, choices}`, the last on top (`kind` is `clipDialog`, `menuDialog`, `quickShort` or `dubPack`) |
| `ui.elements` | `{prefix?}` | every on-screen interactive element: id, label, rect |
| `ui.set` | `{tool, workspace, mode, theme, focused, playbackRes, timeline:{pps,scroll,fit}, program:{…}, source:{…}, clipDialog:{param: value}, menuDialog:{param: value}, panels:{scopes, timecode, reference, events, progress}, export:{…}, keyframeSelection:[…], projectTranscriptQuery, showcase:{…}, generate:{…}}` | `projectTranscriptQuery` is what Text ▸ Search looks for (`ui.inspect` → `ui.project_transcript_query`); `generate` merges into the Generate panel's draft (`ui.inspect` → `ui.generate`): `mode` (`image`, `video`, `sound`, `fill`, `augment`, `restyle`), `prompt`, `provider`, `seconds`, `soundKind`, `useFrame`, `useSelection`, `transparent`, `place`, `track`, `allGaps`, `fillFrom` (`before`, `after`, `both`, `motion`, `prompt`), `animate`, `variations` (1 to 4), `depthMove`, `forClip`, `carryOn`, `restyleHow`, `restyleLook`, `restyleStrength` (0 to 1), `seed`; the buttons are `generate.run` and `generate.stop` (the `generate.*` commands; see [generation.md](generation.md)); `showcase` merges into the Showcase panel's draft (`ui.inspect` → `ui.showcase`): `analyzeOpen`, `subject`, `since`, `prompt`, `album` (a Google Photos album's title: Analyze takes its clips from it), `title`, `voice` (`""`: no narration), `mood`, `intro`, `outro`, `exportPath`, `upload`, `extra` (plan fields the panel does not edit, e.g. `width` / `height`), and `entries` — a list replaces them, `{"<index>": {include, mergePrevious, label, description, line, open}}` patches those entries; the buttons are `showcase.analyze`, `showcase.writeScript`, `showcase.build`, `showcase.buildExport`, `showcase.cancel` (the `autocut.*` jobs; see [crates/autocut](../crates/autocut/README.md#showcases-in-the-app)); `keyframeSelection` replaces the Effect Controls keyframe selection (`[{clip, effect, param, mask?, time}]`, `time` in media ticks; read back as `ui.inspect` → `ui.keyframe_selection`; a click on a lane keyframe selects just that one); `program` / `source` merge fields into the monitor view state (`res`, `paused_res`, `high_quality`, `display`, `zoom`, `pan`, `show_rulers`, `show_guides`, `lock_guides`, `snap`, `guides`, `compare_ref`, …; see [monitors.md](monitors.md)); `clipDialog` sets fields of the open Edit / Clip / File dialog (Paste Attributes, Make Subclip, Frame Hold Options, …); `menuDialog` those of the M3.11 dialogs (Find, Create Search Bin, Project Settings, Scene Edit Detection, Simplify Sequence, Automate to Sequence…; see `panels::menu_dialogs`); `panels` merges into the panel settings (`ui.inspect` → `ui.panels`; see `panels::panel_state`): Lumetri Scopes `{shown: ["vectorscopeYuv"|"vectorscopeHls"|"histogram"|"parade"|"waveform"], waveformType, paradeType, colorSpace, brightness, scale, clamp, targets}`, Timecode `{rows: [{source, mode, display}], showName}`, Reference Monitor `{ganged, time, display: "composite"|"scopes", scopes}`, Events `{level, selected}`, Progress `{showFinished}` `export` deep-merges into Export mode state (`preset` — applied first —, `settings` (ExportSettings JSON), `fileName`, `location`, `range`, `customStart`, `customEnd`, `openSections`, `manager` (Preset Manager: `query`, `favoritesOnly`, `selected`, `saveName`), `quickOpen`, `quickPath`, `quickPreset`; setting `location` or `quickPath` chooses that folder, so it no longer follows later `prefs.set` changes of `general.defaultOutputFolder`); `program` / `source` merge fields into the monitor view state (`res`, `paused_res`, `high_quality`, `display`, `zoom`, `pan`, `show_rulers`, `show_guides`, `lock_guides`, `snap`, `guides`, `compare_ref`, …; see [monitors.md](monitors.md)); `clipDialog` sets fields of the open Edit / Clip / File dialog (Paste Attributes, Make Subclip, Frame Hold Options, …); `menuDialog` those of the M3.11 dialogs (Find, Create Search Bin, Project Settings, Scene Edit Detection, Simplify Sequence, Automate to Sequence…; see `panels::menu_dialogs`); `projectPanel` merges into the Project panel's view state (`bin` shown in place, `tabs` (bins in a tab or window: `{bin, floating, view, iconSize, nav}`), `activeTab`, `selectedBin`, `rename: {item|bin, text}`, `dialog` (`{"metadataDisplay": {columns, filter}}`, `{"savePresetAs": {name}}`, `{"managePresets": {selected, name}}`, `{"freeformOptions": {options}}`, `{"saveArrangement": {name, bin}}`)); `mediaBrowser` into the Media Browser's (`expanded`, `pathEdit`, `editColumns`, `treeWidth`). View settings, columns and presets are engine commands (`project.view.set`, `project.columns.set`, `project.viewPreset.*`, `mediaBrowser.settings`) |
| `ui.dialog.set` | `{dialog?, field, value}` or `{dialog?, fields: [{field, value}] \| {field: value}}` | Set fields of an open dialog, all or none (at most 256). `dialog` is `"top"` (the default), an id from `ui.inspect` → `dialogs`, its kind or its command. Quick Short and Dub Pack take their draft's fields (the `ui.set {quickShort}` / `{dubPack}` keys; an unknown field is refused); a Clip or menu dialog takes any parameter of its command (as `ui.set {clipDialog}` / `{menuDialog}`). Answers `{dialog, fields, error}` |
| `ui.dialog.confirm` | `{dialog?, choice?}` | Press the dialog's default button, or `choice`: Quick Short `go` (Make Short); Dub Pack `go` (Make Pack) or `plan` (Plan Only); Clip and menu dialogs `ok`; the unsaved-changes prompts (`closeProject`, `quit`, `newProject`, `openDemoProject`, `openProject`) `save` (the default; `ok` too), `dontSave` or `cancel`; the prompt after a refused save (`saveConflict`: the project file changed on disk) `overwrite`, `saveCopy` or `cancel`, with no default. Answers `{dialog, choice, open, error}`: a dialog that could not go on stays `open` with its `error` (no folder chosen, say), as after a click |
| `ui.dialog.cancel` | `{dialog?}` | Close the dialog with Cancel. Answers `{dialog, open}` |
| `ui.panel.show` / `ui.panel.close` | `{panel}` | |
| `ui.click` / `ui.move` | `{id}` or `{x,y}`, `button`, `count`, `modifiers` | synthetic pointer input; click `count` is an integer 0–10 (default 1); `ui.move` ignores it |
| `ui.drag` | `{from, to, steps, modifiers}` | press–move–release; `steps` is an integer 0–1024 (default 12; 0 or 1 uses 2 steps) |
| `ui.scroll` | `{id|x,y, dx, dy, modifiers}` | wheel / trackpad |
| `ui.key` / `ui.type` | `{key}` (`Cmd+K`, `Space`…; off macOS `Ctrl+K` is the same key) / `{text}` | keyboard |
| `ui.timeline.hit` / `ui.timeline.locate` | `{x,y,modifiers?}` / `{clip, edge?}` | timeline hit-testing. `hit` reports a clip's `edge` (`In`/`Out`) within 7 px of it (a third of a narrow clip); just left of a cut that is the left clip's Out, from the cut rightwards the right clip's In. `kind` is the trim a press of the current tool with `modifiers` starts there (`trim`, `ripple`, `roll`, `rateStretch`, `remix`), `volume` on an audio clip's Volume line (Selection and Pen tools), or null. On the ruler it reports `ruler`, or `workArea` with the bar's `edge` on the work area bar |
| `ui.playback` | `{action: play|stop|toggle, speed?}` | |
| `ui.screenshot` | `{path?, panel?}` | PNG of the window or one panel → `{path, width, height, window: [w, h], rect: [x, y, w, h]}`. The PNG is in pixels (`width` × `height`); `window` (its size) and `rect` (what of it the PNG shows) are in points, which `ui.click` takes: the pixel (px, py) is at `x + px·w/width`, `y + py·h/height`. Fails after 10 s when no frame is presented (window hidden, display asleep) |
| `ui.resize`, `app.quit` | `{width,height}` / `{}` | resize or close the native window; `app.quit` quits without the save prompt (unsaved changes stay in the recovery journal), while the command `app.quit` asks first |
| `ui.focus` | `{}` / `{id}` | empty parameters activate the native window; a widget ID requests egui focus without OS activation |
| `perf.stats` | – | performance counters (also the command `perf.stats`, so `engine.execute` and MCP `command_run` reach it; headless sessions return the engine part). `decode`: GOP-cache requests / hits / `cacheHitRate`, decoder seeks, samples decoded and skipped while catching up, `draftFrames` (decoded in draft mode), `h264Threads` (frame-threading workers per H.264 decoder), `liveDecoders` (sources holding a decoder now), `cacheMB` / `cacheBudgetMB` (decoded frames all sources hold, and the shared budget), `planePoolMB` / `planesReused` (idle buffers of the frame pool, the planes of evicted frames and the compositor's float images, which a standalone export frees when it ends; and buffers taken from it instead of allocated), decoder ms (total and per sample), `framesDecoded`, `hardware` (Settings ▸ Playback ▸ Hardware decoding: `enabled`, pictures from hardware decoders `frames` vs `softwareFrames`, `sessions`, `declined` streams, mid-stream `fallbacks`, and why: `reasons`, one entry per distinct cause with `backend`, `codec`, `width`, `height`, `reason` (the decoder's own text), `midStream` and `count`, first seen first, 64 causes at most, with the events past that in `reasonsOmitted`); `playback`: playing, shown / dropped frames and `dropRate` of the current or last play, resolution, `draftDecode` (Settings ▸ Playback ▸ Draft decoding), `audio` (desktop: sound is mixed 200 ms ahead of the device; device `callbacks`, `underruns` and `missingFrames` played as silence because the mixer fell behind, `minLeadMs` the least sound left buffered); `frames`: frame-worker jobs, cancelled (while running), `replaced` (dropped while waiting for a newer frame in their view), `requestHitRate`, `decodeMs` / `renderMs` (mean, p50, p95 of the last 256 jobs), queue, render-cost estimate, cache use; `monitor`: the `frame` and `revision` of the picture the Program monitor shows against `playheadFrame` and `projectRevision` (how far a drag or a scrub is ahead of the picture); `ui`: fps and frame ms; `process`: CPU seconds; `export`: hardware-encoded `frames` / `sessions` / `declined`, wall time per export stage (`stages`), and `gpu` (export rendering, on by default: frames the GPU renderer composited, `fallbacks` it left to the CPU, and `cpuWork`, what GPU plans of exports and monitors rendered on the CPU by reason — [gpu.md](gpu.md)); `media`, `jobs`. Counters are cumulative: diff two readings to measure an interval ([performance.md](performance.md)) |

For `ui.click` and `ui.drag`, omitted or null counts/steps use the defaults. Out-of-range or
non-integer values return `{"ok": false, "error": "…"}` before queuing any pointer input.
These limits also apply to the MCP bridge's `ui_click`, `ui_drag` and `ui_control` tools.

**Timeline thumbnails.** `ui.set {timeline: {thumbnails}}` sets the Timeline wrench menu's Show Video
Thumbnails: `off`, `head`, `headAndTail` or `continuous`.

**Selection or explicit targets.** A command that acts on the selection is "not available right now" when
nothing is selected. When `params` name the targets under a key the command documents (`clips` /
`clip`: timeline clips of the active sequence, `items` / `item`: project items), enablement is
checked against those instead and the selection is left as it is; the command's other conditions
still apply. `engine.commands` and the menus always show the selection's enablement.

**Focus.** Driving the app never steals the user's keyboard. Started with `--control`, the app opens
without activating itself. UI requests and screenshots that need a rendered frame bring the window
forward without making it key (macOS `orderFrontRegardless`), so the user's typing keeps going to
the app they are in. Only an explicit `ui.focus {}` activates FilmCraft. Injected keys work on
focused widgets even when the native window is in the background.

`ui.focus {id}` targets an enabled, visible widget registered with a real egui response. It rejects
unknown IDs, non-widget regions and hidden tool aliases. The reply acknowledges the request;
`ui.inspect.keyboardFocus` reports the actual widget ID, matching element IDs, label and active
focus. This is separate from `ui.focused`, which identifies the active panel. Tools, dock tabs,
tab menus and divider handles expose widget IDs through `ui.elements`. Tab/Shift-Tab move widget
focus; Space/Enter activate focused buttons and tabs, with visible focus outlines.

For unattended validation, start with `--control <port> --control-input-only`. This opt-in mode
accepts widget input through control requests and excludes native keyboard, pointer, file-drop
and menu commands. Window close/quit and screenshots remain available. Ordinary launches and
`--control` alone keep native input enabled. `ui.inspect.input` distinguishes `mode`, the observed
`nativeWindowFocused`, and egui's `effectiveWindowFocused`; effective focus does not activate the
OS window or prove physical-keyboard delivery.

Element ids are stable, e.g. `timeline.clip.<id>`, `timeline.track.V1.locked`, `tools.Razor`,
`project.item.<id>`, `effects.item.gaussian_blur`, `panel.tab.Timeline`, `program.transport.playback.toggle`.
Every method, `ui.set` key, `ui.inspect` field and id that MCP, the CLI, the docs and other crates
rely on is listed, with where it is relied on, in [agent-ui-contract.md](agent-ui-contract.md);
a test checks each one against the app.

Audio mixing: `mixer.*` commands (strips `"A1"`, `"S1"`, `"Mix"` or ids; lanes `volume`, `pan`,
`mute`, `send.<i>.level`, `fx.<slot>.<param>`): `mixer.inspect`, `mixer.setStrip` (volume, pan, mute,
solo, record arm, solo safe, mode Off/Read/Latch/Touch/Write, output, input map, channels),
`mixer.setValue`, `mixer.touch` / `mixer.release` (a fader gesture; recorded during an automation pass),
`mixer.recordStart` / `mixer.recordStop` (playback runs them), `mixer.addSubmix`, `mixer.deleteSubmix`,
`mixer.addInsert` / `removeInsert` / `setInsert`, `mixer.addSend` / `setSend` / `removeSend`,
`mixer.setKeyframe` / `deleteKeyframe` / `moveKeyframe` / `clearLane`, `mixer.writeAutomation`;
`clipMixer.set`; `clip.audioGain {clips?, mode: set|adjust|normalizeMax|normalizeAll, db}`, `clip.audioPeak`;
`effects.setDefaultTransition`. UI ids: `mixer.<A1|S1|Mix>.<fader|value|pan|panValue|mode|mute|solo|
record|soloSafe|output|input|fx.<n>|send.<n>|meter|name>` (popup entries below them, e.g.
`mixer.A1.mode.Touch`, `mixer.A1.fx.0.studio_reverb`), `mixer.showEffects`, `mixer.transport.<cmd>`,
`clipMixer.A1.<fader|pan|mute|solo|keyframe|value>`, `timeline.track.A1.keyframes[.<lane>|.clip]`,
`timeline.track.A1.lane[.kf.<n>]`, `audioGain.<set|adjust|normalizeMax|normalizeAll|ok|cancel|peak>`.

Essential Sound: `essentialSound.inspect`, `essentialSound.setType {type: dialogue|music|sfx|ambience}`,
`essentialSound.clearType`, `essentialSound.set {key, value}` or `{values: {key: value}}` (keys such as
`repair.noise.on`, `repair.noise.amount` (0–10), `repair.humHz`, `clarity.eqPreset`, `clarity.enhanceTone`,
`creative.reverbPreset`, `ducking.against`, `ducking.reduceDb`, `ducking.fadeS`, `pan.value`,
`volume.levelDb`, `mute`, section switches `<section>.enabled`), `essentialSound.applyPreset {preset, type?}`,
`essentialSound.savePreset {name}`, `essentialSound.deletePreset {name}`, `essentialSound.autoMatch {target?}`,
`essentialSound.generateDucking` (replaces the clip's Volume level keyframes; each clip's result has
`triggers`, `regions`, the new `keyframes` `{time, seconds, levelDb}`, and `replacedKeyframes`, always
present: the `{mediaTime, levelDb}` keyframes the clip had before and lost, empty when it had none. With
nothing to duck under, the clip is left with no keyframes); all take `clips` (default: the selected audio clips). UI ids:
`essentialSound.tab.<Browse|Edit>`, `essentialSound.type.<Dialogue|Music|SFX|Ambience>`,
`essentialSound.clearType`, `essentialSound.preset[.save|.delete|.name|.ok]`,
`essentialSound.section.<Name>[.toggle]`, a row per setting key (`essentialSound.repair.noise.on`,
`essentialSound.repair.noise.amount`, `essentialSound.repair.humHz.<i>`), `essentialSound.autoMatch`,
`essentialSound.ducking.against.<Type>`, `essentialSound.generateDucking`, `essentialSound.volume.on`,
`essentialSound.volume.levelDb`, `essentialSound.mute`, `essentialSound.browse.<Type>.<preset>`.

Per-track auto-duck: `track.setAutoDuck {track, under?, amount?, attack?, release?, sensitivity?, enabled?}`
ducks an audio track (`A2` or an id) under the `under` tracks (default: the other audio tracks) by `amount`
dB (12) with `attack` / `release` ramps (0.25 / 0.5 s), through the Generate Ducking analysis; after every
command that changes the clips involved, the changed clips are ducked again inside that command's undo
step. `enabled: false` turns it off and restores the clips' levels. UI id: `timeline.track.A<n>.autoDuck`
(the D toggle on an audio track header; label `Auto-Duck On` / `Auto-Duck Off`).

Loudness: `audio.normalizeLoudness {target?, truePeak?, sequence?}` normalises a sequence's mix to `social`
(−14 LUFS, the default), `voice` (−16), `broadcast` (−23, EBU R128) or a number of LUFS, with true peaks under
`truePeak` dBTP (−1): the Mix fader plus a post-fader true-peak Hard Limiter; one undo step. The answer has
`measuredLufs`, `loudnessLufs`, `truePeakDbtp`, `gainDb` and `masterVolumeDb`.

Adjustment clips: `timeline.newAdjustmentClip {track?, startTime|startSeconds…?, duration|seconds?, effects?, name?}`
makes an Adjustment Layer item and places it over the selected clips (else In to Out, else 5 s from the
playhead) on the first free video track above them (a new top track when there is none), with `effects`
applied; one undo step. UI ids: `project.newItem.timeline.newAdjustmentClip`,
`timeline.clipMenu.timeline.newAdjustmentClip`.

Project files, auto-save, crash recovery and preferences commands (`file.recover`, `prefs.set`, …) and their
automation ids are listed in [project-files.md](project-files.md). That file also lists the media
management commands and dialog ids: offline media and relinking (`media.findMissing`,
`media.relink`, `media.autoRelink`, `media.search`, `media.makeOffline`, `media.status`, `linkMedia.*`),
proxies (`media.createProxies`, `media.attachProxies`, `media.toggleProxies`, `proxies.*`), ingest
(`project.ingestSettings`) and the Project Manager (`file.projectManager`, `pm.*`).

**Moving clips**: `timeline.move {moves: [{clip, track, time}], insert?, linked?}` → `{moved: [clip ids]}`.
`time` is ticks or a time object at the sequence rate (`{"seconds": 2}`, `{"frame": 48}`, `{"timecode": "00:00:02:00"}`),
and an entry without a `clip`, `track` or `time` is refused by its index. With Linked Selection on (the default; `linked` overrides the toggle for one call) the linked
partners of a listed clip that are not listed themselves move by the same time offset and stay on
their own tracks, so picture and sound stay in sync. Like a listed clip, a partner overwrites
what is at its destination (or inserts, with `insert`). A partner on a locked track stays where it
is, and so does one whose position would not change (the listed clip only changed track). `moved`
lists every clip that moved, partners included. No clip is moved before the sequence
start: if one would be, all clips of the call land later by the same amount (their spacing is
kept). A `time` beyond the representable range is an "invalid parameters" error. The timeline
panel's drag passes `linked: false`, because it already lists exactly the clips it moves. With
`copy: true` (Option-drag in the timeline) the clips stay where they are and copies land at the
destinations instead (linked partners are copied too, unless `linked: false`); the result lists
the new clips as `copied`, they are selected, and copies of linked clips are linked to each other.

**Trim mode** (`crates/engine/src/trim.rs`): `trim.selectEditPoint` / `trim.selectNearest` enter trim
mode (the Program monitor becomes the Trim Monitor, ids `trimMonitor.*`); `trim.monitor` returns what
it shows. With Linked Selection on, selecting an edge includes its unlocked linked partners, even
on untargeted tracks; `add: true` (Shift-click) toggles the group. Regular/ripple trims select the
corresponding In/Out edges. Rolls include only matching linked cuts at the same time, leaving split
audio cuts separate. Each linked group moves once and shares its tightest trim limit; turning
Linked Selection off allows individual edges to be selected and edited.
Dynamic trimming takes an explicit clock (seconds) so it is deterministic: `trim.shuttle
{direction, slow?, clock}` (J/L), `trim.tick {clock}`, `trim.shuttleStop {clock?}` (K, one undo step),
`trim.cancelDynamic` (Esc), `trim.playAround {clock, loop?}` (Space / Shift+K).

**Slip Monitor** (`crates/engine/src/slip.rs`, `crates/ui-egui/src/panels/slip_monitor.rs`): while the
Slip tool (Y) drags a clip, the Program monitor shows the slipped clip's new first and last frames
large, side by side, with the previous clip's last frame and the next clip's first frame half size
above their outer corners (ids `slipMonitor.previous`, `.in`, `.out`, `.next`, their `…Timecode`
labels, `slipMonitor.offsetTimecode` (`+00:00:05:20`) and `slipMonitor.offset` (`Slip: +25 frames`)). `timeline.slipPreview
{clip, delta|deltaFrames}` returns what `timeline.slip` with the same params would do without
editing anything: `previous` / `in` / `out` / `next` (null where no clip touches it; each with
`mediaTime`, `mediaFrame`, `sourceTimecode`), `shown` (the linked picture when the dragged clip is
sound), `delta` (the slip after clamping at the media's ends), `offsetFrames`, `atLimit` and `clips`
(each slipped clip's new `sourceIn` / `sourceOut`). Linked partners are clamped together, as
`timeline.slip` does them.

**Replace With Clip**: `clip.replaceFromSource`, `clip.replaceFromSourceMatchFrame` and
`clip.replaceFromBin {clips?, item?, keepSourceIn?}` swap the media of the clips and return
`{clips: [ids], item, short: [{clip, shortByFrames}]}`. `short` lists the replaced clips that now
run past the end of their media (the renderer holds the last frame there) with the number of
sequence frames that have no media, at most the clip's length; it is empty when the new media
covers every clip. The edit is the same either way. From Bin starts each clip at the new item's In point; with
`keepSourceIn: true` each clip keeps its own source In instead. A subclip that restricts trims has
no media outside its range, so there a kept In is moved to the subclip's first or last frame, and
the result's `sourceInClamped: [ids]` (present with `keepSourceIn`) names the clips it was moved for.

**Colour** (`crates/engine/src/color.rs`): `sequence.colorSettings {workingSpace: rec709|rec2100-pq|
rec2100-hlg, wideGamut, autoToneMap, hlgSdr?: ootf|bt2446}` (reports all four, `hlgSdr` included;
`sequence.settings` takes `hlgSdr` too; a non-text or unknown `hlgSdr` is refused, `null` leaves it),
`clip.interpretFootage {items?, colorSpace?: auto|<id>, pixelAspect?: [num, den]|file}`,
`color.spaces`, `media.colorInfo {item}`; LUTs: `lut.import {path, name?}`, `lut.list`,
`lut.remove {id}`, `lut.export {lut, path, format?}`, `lumetri.setInputLut` / `lumetri.setLook
{clip?, lut: lib:<id>|builtin:<id>|"", path?}`, `lumetri.setSection {clip?, section, on?}`,
`lumetri.applyMatch {clip?, referenceTime|referenceFrame|referenceTimecode, faceDetection?}`,
`lumetri.exportCube {clip?, path, size?=33}`. Export the enabled Lumetri grade to a 3D LUT at the
playhead in a standard Rec. 709 sequence. Size is 2–65. Masked grades are refused. The result's
`leftOut` lists effects that the LUT omits. The Lumetri panel menu's `panel.menu.LumetriColor.exportCube`
opens the save dialog. Without
params the menu entries open dialogs (ids `colorDialog.space.<id>`, `colorDialog.working.<id>`,
`colorDialog.wideGamut`, `colorDialog.autoToneMap`, `colorDialog.hlgSdr.<ootf|bt2446>`, `colorDialog.ok|cancel`). Lumetri panel ids:
`lumetri.input_lut`, `lumetri.look_lut`, `lumetri.switch.<section>`, `lumetri.section.<section>`,
`lumetri.match.*`; HDR scopes: `scopes.hdrWaveform`. `file.exportMedia {sdr: true}` exports an HDR
sequence as tone-mapped SDR.

**Keyboard shortcuts** (`crates/engine/src/shortcuts.rs`): `shortcuts.list {query?, panel?}`,
`shortcuts.get`, `shortcuts.set {command, keys, panel?, add?, keepConflicts?}`, `shortcuts.clear`,
`shortcuts.undo` / `shortcuts.redo`, `shortcuts.conflicts {platform?}`, `shortcuts.forKey {key}`,
`shortcuts.resolve {keys, panel?}`, `shortcuts.presets`, `shortcuts.loadPreset` / `savePreset` /
`deletePreset {name}`, `shortcuts.export` / `import {path}`, `shortcuts.audit`. Keys use `Cmd` (⌘ /
Ctrl), `Ctrl` (macOS ⌃), `Alt`, `Shift`. The dialog (Edit ▸ Keyboard Shortcuts…, ⌥⌘K) uses ids
`shortcuts.*` (`shortcuts.key.K`, `shortcuts.cell.<command>`, `shortcuts.ok`, …).

## MCP
`filmcraft-cli mcp` serves MCP on stdio: headless (in-process session; `--demo` / `--project p.fcproj`)
or `--bridge 127.0.0.1:9877` to drive the running app. Tools: `command_list`, `command_run`,
`command_batch`, `doc_inspect`, `render_preview`, `project_inspect`, `sequence_inspect`, `media_import`,
`render_frame`, `ui_inspect`, `ui_elements`, `ui_click`, `ui_drag`, `ui_key`, `ui_type`, `ui_screenshot`,
`ui_control`, `feedback_bundle` (and the AutoCut, template, recipe and review tools of
[agents.md](agents.md#tools)); resources `filmcraft://document` and `filmcraft://commands`.
`.mcp.json` registers both.

`sequence_inspect` (and `sequence.inspect` through `command_run` or `engine.execute`) takes an
optional `{from?, to?}` window, in ticks or a time object (`{"seconds": n}`, `{"frame": n}`,
`{"timecode": "…"}`): only the clips, transitions and markers touching it are listed (every track
still is) and the answer carries it as `window`; without one, the whole sequence as before.

For numbered stills, `command_run` or `engine.execute` accepts `file.importImageSequence`
with `{path, bin?, fps?}`. The MCP shortcut is `media_import` with
`{paths, bin?, image_sequence: true, fps?}`. Use a numeric `fps` from 1 to 240 for a known
render rate. Omit it to use the Media preference.

One `file.import` (or `media_import`, `mediaBrowser.import`) is one undo step however many
files or folders it takes, with their provenance records, proxies and documents: a pick of
hundreds of Google Photos items no longer fills the history, and one `edit.undo` takes all of it
back. A file that fails is listed in `errors`; the others stay imported in that step.

**Feedback bundles.** `app.feedbackBundle {path?, qaReport?}` (MCP `feedback_bundle`,
`filmcraft-cli feedback [folder]`, Help ▸ Save Feedback Bundle…) writes one folder to diagnose a
problem from: `README.txt`, `manifest.json` (app version, build, OS, every file, what was cut or
left out), `system.json`, `history.json` (undo / redo labels; `log`: when each step was made,
undone or redone, also in `history.list`; the last commands), `events.json`, `jobs.json`,
`perf.json`, `project.json` (`project.inspect`), `preferences.json`, `qa.json` (the last AutoCut
QA report: `qaReport`, the latest showcase build's, or `<last export>.qa.json`), `logs/` (the last
MiB of `filmcraft.log`, `filmcraft.1.log`, `filmcraft.2.log` and the newest session logs) and
`crashes/` (the five newest `crash-<day>.log`). Through the app (`engine.execute`, the menu) the
app's own `perf.stats` (playback, frame workers, UI) and system report (GPU) go in. Redaction:
the home folder (and any `/Users/<name>`, `/home/<name>`, `C:\Users\<name>`) becomes `~`, e-mail
addresses `[email]`, values of secret keys (`token`, `secret`, `password`, `apiKey`,
`authorization`, `cookie`, `code`…) in JSON and in `key=value` / `key: value` text, `Bearer` /
`Basic` credentials and OAuth-token / API-key / JWT-shaped strings `[redacted]`; token stores, the
Keychain and sign-in files are never read. Each log keeps its last 1 MiB, each crash report its
last 256 KiB; the bundle stays under 8 MiB. Default folder: `<data dir>/Feedback/FilmCraft
Feedback <date>`.
Annotations, argument checking, errors and export progress / cancellation:
[agents.md § Conventions](agents.md#conventions).

Time is in ticks (254 016 000 000 per second); commands also accept `seconds`, `frame` or `timecode`.

## Parameter dialogs

From a menu, a shortcut or `ui.menu.invoke`, a command sent without parameters opens the dialog
that asks for them (Sequence Settings…, Add Tracks…, Audio Gain…, Interpret Footage…, Remix
Properties…, New Sequence…, Color Management…, Find…, Media Properties…, Simplify Sequence…, Link
Media…, Make Offline…, Create Proxies…, Project Manager…, Save as Video Template…, Make a
Showcase…, Quick Short… and the other dialog commands).
`engine.execute` never does (upstream #1540): an agent can neither see nor close a dialog. The
engine command runs with the parameters given (so `sequence.addTracks {}` adds its default one
video track, `clip.audioGain {}` answers "need `db`", and `autocut.quick {}` starts the job with
its defaults, as it does headless), and `sequence.settings {}` answers `{"settings"}`, the active
sequence's settings as `sequence.inspect` reports them, instead of showing them;
`voiceover.settingsDialog {}` answers the voice-over settings, as `audio.voiceover.settings` does.
The same goes for the export settings dialogs and file pickers of commands sent without a `path`
(Export Frame, AAF, OMF, Captions, Media, `lumetri.exportCube`, Open, Import, Save As…): the
engine command runs as given, which is an error for most of them, while `file.save` saves a
project that already has a path to that path. Confirmations still ask: `file.revert`,
`file.recover`, Close Project and Quit with unsaved changes, and the question before a model is
downloaded (`{"dialog": "modelDownload"}`). New Project, Demo Project and Open with unsaved
changes ask only from the interface (`ui.menu.invoke` answers `{"dialog": "newProject"}`,
`"openDemoProject"` or `"openProject"`; click `<dialog>.save`, `.dontSave` or `.cancel`).
`engine.execute` runs them at once; when unsaved changes were replaced the answer says where they
are now (`"snapshot": "<auto-save file>"`), or `"discardedChanges": "<project name>"` when there was
nowhere to keep them ([project-files.md](project-files.md#replacing-a-project-with-unsaved-changes)). A save over a project
file that changed on disk asks from the interface (`{"dialog": "saveConflict"}`; click
`saveConflict.overwrite`, `.saveCopy` or `.cancel`), while `engine.execute` gets an error starting
with `projectFileChanged:` and saves nothing; `"overwrite": true` in the command's params saves
anyway ([project-files.md](project-files.md#when-the-file-changed-on-disk)).

## Panel docking commands

`ui.menu.invoke` and `engine.execute` route these frontend commands:

| Command | Parameters | Result |
| --- | --- | --- |
| `window.floatPanel` | `{panel?, rect?: [x,y,width,height]}` | Move an existing panel into a floating group. Omitted panel uses the focused panel; omitted rect uses a centered 420×320 group. |
| `window.dockPanel` | `{panel?, anchor?, zone?: "center"\|"left"\|"right"\|"top"\|"bottom", before?}` | Move into the anchor's tab group or a side split; `before` names an existing destination tab for precise ordering. Floating destinations accept tabs only. Without `anchor`, a side `zone` docks the panel along that edge of the whole workspace, at a quarter of its width or height. |
| `window.closePanel` | `{panel?}` | Close a docked or floating panel without closing its project documents. |

Invalid source/target identities and non-finite or out-of-range geometry return an error with
the layout unchanged. `ui.inspect.ui.floating` reports floating groups and their logical-point
rectangles. `panel.drag.<Panel>` locates each panel's header grip; `panel.float.<index>.move`
and `.resize` locate floating geometry handles. Named workspace saves include these groups.

`window.dockAction` accepts `{action}` using the shared docking action's JSON form. It
covers tab moves and ordering, split and floating geometry, activation, and closing.
For example, `{"action":{"ResizeSplit":{"path":[],"size":{"FixedFirst":360}}}}`
resizes the root split; path entries use `false` for the first child and `true` for
the second. `{"action":{"MoveFloating":{"panel":"Info","rect":[45,65,420,320]}}}`
repositions and resizes the floating group containing Info. Invalid actions leave the
layout unchanged. Pointer gestures dispatch through this same catalog command.

### Edit the log fields of several clips

Clip ▸ Edit Metadata…, or a right-click on selected clips in the Project panel, sets the same log
fields on all of them in one undo step. A field where the clips differ says "(mixed)"; one left empty
stays as each clip has it, and Clear removes it. Controls: `editMetadata.<field>`,
`editMetadata.clear<field>`, `editMetadata.ok`, `editMetadata.cancel`.

`clip.editMetadata {"items":[1,2],"fields":{"Scene":"42A","Take":""}}` does the same; without `items`
it takes the Project panel's selection. An empty text removes a field. The fields are Description,
Scene, Shot, Take, Log Note, Comment, Tape Name, Client and Camera Angle. A wrong item or field, or
more than 16 MiB of new text, refuses the whole edit. The reply's `changed` is the number of clips
that changed.

### Stored metadata field identity

Project metadata keys are case-sensitive: `Scene` and `scene` retain independent values.
`metadata.get` returns each row's display `name` and command `id`. Pass the `id` back to
`metadata.set`; a row named `Name` in the Metadata section is distinct from the clip name.

An explicit selector `metadata:<exact key>` addresses only `ProjectItem.metadata`, in
`metadata.set`, project columns/sorting, and Find/search-bin queries. For example,
`{"field":"metadata:Name","value":"Original camera name"}` never renames the clip.
Only one prefix is removed: a literal key `metadata:Name` is addressed with
`metadata:metadata:Name`. Spaces, Unicode and case in the remaining key are retained.
Explicit setters preserve an empty string as a present value; legacy unqualified setters
still remove an ordinary metadata field when given an empty value. Internal layout keys
are not offered as metadata fields.

`project.columns.list` returns selector `name` and presentation `label` for each available
column. Colliding stored headings show their exact selector, such as `metadata:Name`, so a literal heading named `Name (metadata)` is also distinguishable. Built-in column names
and existing ordinary custom headings stay valid; built-in command aliases remain
case-insensitive, while metadata lookup never falls back to a different case variant.
The metadata map and project file format are unchanged. Older preferences that used the
new reserved `metadata:` prefix as a literal heading must select that field again using
its qualified selector; no original metadata value is rewritten.
