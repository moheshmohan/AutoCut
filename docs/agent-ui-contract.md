# The agent UI contract

Everything outside `crates/ui-egui` that drives or reads the live app's interface relies on a set of
names: control-channel methods, `ui.set` keys, `ui.inspect` fields and automation ids. They are used
by the MCP `ui_*` tools and the bridge (`crates/automation`), the CLI (`apps/filmcraft-cli`),
the web page's API (`apps/filmcraft-web`), recipes, the runbooks and docs, and tests of other
crates. This page lists every one of them and where it is relied on.

The list is checked: `crates/ui-egui/tests/it/agent_contract.rs` reads the two tables below at run
time and checks each entry against the real app, headless (egui_kittest). Each state gets a fresh
app, runs its steps, and then every entry in that state must hold:

- **method**: the method, called with the params in `check`, answers `ok`.
- **set**: `ui.set` with the key (dots are nesting: `generate.mode` is `{"generate": {"mode": …}}`)
  and the value in `check` answers `ok`; with `→ path`, `ui.inspect` then holds that value at that
  path (or, with `→ path = value`, that value: an enum's own spelling, say).
- **inspect**: `ui.inspect` has the field (dots are nesting; it may be `null`).
- **id**: the automation id is registered (`ui.elements`).

Entries marked `live:` need a live app (a presented frame, a GPU, a device, a model or a running
job) and are skipped with that reason. All failures are reported together. This test is what
proves parity after a UI swap ([ui-upgrade plan](../plan/ui-upgrade-2026-12.md), phase U6).

```sh
cargo test -p filmcraft-ui-egui --test it agent_contract::
AGENT_CONTRACT_STATE=mixer cargo test -p filmcraft-ui-egui --test it agent_contract::every   # one state
AGENT_CONTRACT_DUMP=mixer. AGENT_CONTRACT_STATE=mixer cargo test …                            # print its ids
```

**Adding an entry.** When a doc, runbook, recipe, MCP tool or test outside ui-egui starts relying on
a name, add a row (and a state, if none fits). A name that only ui-egui's own tests use does not
belong here. Cells hold no `|`; values are in `` ` `` code spans.

**Placeholders.** In names and steps, `$clip` and `$clip2` are the first and second clips on V1
of the active sequence, `$topClip` the first clip on the highest video track that has one,
`$audioClip` the first on A1 and `$audioItem` its project item, `$item` the project item of `$clip`
and `$itemBin` the bin that holds it, `$lastItem` the newest project
item, `$caption` the first caption of the first caption track, `$seq` the active sequence and
`$tmp` a fresh folder for this run (read when the step or check runs).

**Steps.** A state starts from the demo project (`demo`) or an empty session (`empty`), then runs
control requests in order, each `method {params}`; every one must answer `ok`. `press {id}` and
`move {id}` (or `{x, y}`) hold the pointer down and move it, for what only shows mid-drag;
`close` asks the window to close, as Quit or its close button does. Entries of a state are checked
in the table's order, so one that changes the state (a dialog closed) comes last or has a state
of its own.

**What upstream's interface changes** (reviewed at `6e6812107`; see the plan's §1). These entries
will fail after a swap unless a shim keeps them, and the docs that rely on them move with it:

- `ui.set` refuses `clipDialog`, `menuDialog` and `projectPanel`: dialogs go through
  `ui.dialog.set|confirm|cancel`, which AutoCut's app already takes (AV400), the Project panel
  through its `projectPanel.*` commands.
- `ui.inspect` has no `elements` count; `ui.elements` adds `widgetId` and `window`.
- `ui.click {id}` runs the element's access action instead of a pointer press at its centre.
- Some automation ids are renamed: `audioGain.<mode>` is `audioGain.mode.<mode>`, the Keyboard
  Shortcuts dialog and the monitors' transport moved to the framework's keys.
- The control channel's first frame must be `auth`: the per-line `token` is refused. AutoCut's app
  and bridge already speak `auth` (AV400); scripts that send the token on every request must move.

## States

| state | steps |
|---|---|
| `default` | `demo` |
| `input` | `demo` |
| `quit` | `demo` |
| `sets` | `demo` |
| `mode` | `demo` |
| `effects` | `demo` `ui.panel.show {"panel": "Effects"}` `ui.set {"effectsSearch": "Gaussian"}` |
| `effectControls` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$clip]}}` `engine.execute {"command": "effects.apply", "params": {"clips": [$clip], "effect": "Gaussian Blur"}}` `ui.panel.show {"panel": "EffectControls"}` |
| `mixer` | `demo` `ui.panel.show {"panel": "AudioTrackMixer"}` |
| `mixerSubmix` | `demo` `engine.execute {"command": "mixer.addSubmix", "params": {}}` `ui.panel.show {"panel": "AudioTrackMixer"}` |
| `clipMixer` | `demo` `ui.panel.show {"panel": "AudioClipMixer"}` |
| `essentialSound` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$audioClip]}}` `engine.execute {"command": "essentialSound.setType", "params": {"type": "dialogue"}}` `ui.panel.show {"panel": "EssentialSound"}` |
| `audioGain` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$audioClip]}}` `ui.menu.invoke {"id": "clip.audioGain"}` |
| `colorManagement` | `demo` `ui.menu.invoke {"id": "sequence.colorSettings"}` |
| `interpretFootage` | `demo` `engine.execute {"command": "project.select", "params": {"items": [$item]}}` `ui.menu.invoke {"id": "clip.interpretFootage"}` |
| `lumetri` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$clip]}}` `engine.execute {"command": "effects.apply", "params": {"clips": [$clip], "effect": "Lumetri Color"}}` `ui.panel.show {"panel": "LumetriColor"}` `ui.click {"id": "lumetri.section.Creative"}` |
| `hdrScopes` | `demo` `engine.execute {"command": "sequence.colorSettings", "params": {"workingSpace": "rec2100-pq"}}` `ui.panel.show {"panel": "LumetriScopes"}` `ui.set {"panels": {"scopes": {"shown": ["waveform"]}}}` |
| `shortcuts` | `demo` `ui.menu.invoke {"id": "app.keyboardShortcuts"}` |
| `trim` | `demo` `engine.execute {"command": "playhead.set", "params": {"seconds": 2}}` `engine.execute {"command": "trim.selectNearest", "params": {}}` |
| `slip` | `demo` `ui.set {"tool": "Slip"}` `press {"id": "timeline.clip.$clip2"}` `move {"id": "panel.Timeline"}` |
| `unsavedNew` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$clip]}}` `engine.execute {"command": "edit.label.yellow", "params": {}}` `ui.menu.invoke {"id": "file.newProject"}` |
| `floating` | `demo` `engine.execute {"command": "window.floatPanel", "params": {"panel": "Info"}}` |
| `monitorZoom` | `demo` `ui.click {"id": "program.zoom"}` |
| `monitorSettings` | `demo` `ui.click {"id": "program.settings"}` |
| `monitorSafeZonesMenu` | `demo` `ui.click {"id": "program.settings"}` `ui.click {"id": "program.settings.safeZones"}` |
| `safeZones` | `demo` `ui.menu.invoke {"id": "view.safeZones.tiktok"}` |
| `rulersAndGuides` | `demo` `ui.menu.invoke {"id": "view.showRulers"}` `engine.execute {"command": "view.addGuide", "params": {"position": 960}}` |
| `addGuide` | `demo` `ui.menu.invoke {"id": "view.addGuide"}` |
| `saveGuides` | `demo` `engine.execute {"command": "view.addGuide", "params": {"position": 960}}` `ui.menu.invoke {"id": "view.guideTemplates.save"}` |
| `manageGuides` | `demo` `ui.menu.invoke {"id": "view.guideTemplates.manage"}` |
| `comparison` | `demo` `ui.menu.invoke {"id": "view.display.comparison"}` |
| `source` | `demo` `engine.execute {"command": "source.open", "params": {"item": $item}}` `engine.execute {"command": "markers.markIn", "params": {"target": "source", "seconds": 1}}` `engine.execute {"command": "markers.markOut", "params": {"target": "source", "seconds": 3}}` |
| `sourceSettings` | `demo` `engine.execute {"command": "source.open", "params": {"item": $item}}` `ui.click {"id": "source.settings"}` |
| `programRange` | `demo` `engine.execute {"command": "playhead.set", "params": {"seconds": 1}}` `engine.execute {"command": "markers.markIn", "params": {}}` `engine.execute {"command": "playhead.set", "params": {"seconds": 3}}` `engine.execute {"command": "markers.markOut", "params": {}}` |
| `settingsTimeline` | `demo` `ui.menu.invoke {"id": "app.settings.timeline"}` |
| `settingsLabels` | `demo` `ui.menu.invoke {"id": "app.settings.labels"}` |
| `settingsMediaCache` | `demo` `ui.menu.invoke {"id": "app.settings.mediaCache"}` |
| `recovery` | `demo` `ui.menu.invoke {"id": "file.recover"}` |
| `revert` | `demo` `engine.execute {"command": "file.saveAs", "params": {"path": "$tmp/revert.fcproj"}}` `engine.execute {"command": "timeline.select", "params": {"clips": [$clip]}}` `engine.execute {"command": "edit.label.yellow", "params": {}}` `ui.menu.invoke {"id": "file.revert"}` |
| `linkMedia` | `demo` `engine.execute {"command": "file.exportFrame", "params": {"path": "$tmp/still.png", "format": "png", "target": "program", "time": 0}}` `engine.execute {"command": "file.import", "params": {"paths": ["$tmp/still.png"]}}` `engine.execute {"command": "project.select", "params": {"items": [$lastItem]}}` `engine.execute {"command": "media.makeOffline", "params": {"items": [$lastItem]}}` `ui.menu.invoke {"id": "media.linkMedia"}` |
| `makeOffline` | `demo` `engine.execute {"command": "file.exportFrame", "params": {"path": "$tmp/still.png", "format": "png", "target": "program", "time": 0}}` `engine.execute {"command": "file.import", "params": {"paths": ["$tmp/still.png"]}}` `engine.execute {"command": "project.select", "params": {"items": [$lastItem]}}` `ui.menu.invoke {"id": "media.makeOffline"}` |
| `proxies` | `demo` `engine.execute {"command": "file.exportFrame", "params": {"path": "$tmp/still.png", "format": "png", "target": "program", "time": 0}}` `engine.execute {"command": "file.import", "params": {"paths": ["$tmp/still.png"]}}` `engine.execute {"command": "project.select", "params": {"items": [$lastItem]}}` `ui.menu.invoke {"id": "media.createProxies"}` |
| `projectManager` | `demo` `ui.menu.invoke {"id": "file.projectManager"}` |
| `captions` | `demo` `engine.execute {"command": "captions.newTrack", "params": {}}` `engine.execute {"command": "captions.add", "params": {"text": "Hello", "seconds": 1}}` `ui.panel.show {"panel": "Text"}` `ui.click {"id": "text.tab.Captions"}` `ui.click {"id": "panel.menu.Text"}` `ui.click {"id": "panel.menu.Text.maximize"}` |
| `graphics` | `demo` `engine.execute {"command": "graphics.newText", "params": {"text": "Title"}}` `ui.panel.show {"panel": "Properties"}` |
| `essentialGraphics` | `demo` `ui.panel.show {"panel": "EssentialGraphics"}` |
| `markerEdit` | `demo` `engine.execute {"command": "markers.add", "params": {}}` `ui.menu.invoke {"id": "markers.add"}` |
| `markersPanel` | `demo` `engine.execute {"command": "markers.add", "params": {}}` `ui.panel.show {"panel": "Markers"}` |
| `projectColors` | `demo` `ui.panel.show {"panel": "Markers"}` `ui.click {"id": "markers.manageColors"}` |
| `about` | `demo` `ui.menu.invoke {"id": "app.about"}` |
| `export` | `demo` `ui.set {"mode": "export"}` |
| `review` | `demo` `engine.execute {"command": "file.saveAs", "params": {"path": "$tmp/review.fcproj"}}` `ui.click {"id": "program.transport.review.tool"}` |
| `showcase` | `demo` `ui.panel.show {"panel": "Showcase"}` `ui.set {"showcase": {"analyzeOpen": true, "look": {"open": true, "outro": {"on": true}}}}` `ui.click {"id": "panel.menu.Showcase"}` `ui.click {"id": "panel.menu.Showcase.maximize"}` |
| `generate` | `demo` `ui.panel.show {"panel": "Generate"}` |
| `quickShort` | `demo` `ui.set {"quickShort": {}}` |
| `dubPack` | `demo` `ui.set {"dubPack": {}}` |
| `clipDialog` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$clip]}}` `ui.menu.invoke {"id": "clip.speedDuration"}` |
| `menuDialog` | `demo` `ui.menu.invoke {"id": "edit.find"}` |
| `aim360` | `demo` `engine.execute {"command": "media.vrProperties", "params": {"items": [$item], "projection": "equirectangular"}}` `ui.menu.invoke {"id": "view.aim360"}` |
| `settingsAutoScroll` | `demo` `ui.menu.invoke {"id": "app.settings.timeline"}` `ui.click {"id": "settings.timeline.autoScroll"}` |
| `aboutCredits` | `demo` `ui.menu.invoke {"id": "app.about"}` `ui.click {"id": "about.tab.contributors"}` |
| `reviewComment` | `demo` `engine.execute {"command": "file.saveAs", "params": {"path": "$tmp/comment.fcproj"}}` `engine.execute {"command": "review.comment", "params": {"text": "hold longer", "seconds": 1}}` `engine.execute {"command": "playhead.set", "params": {"seconds": 1}}` `ui.click {"id": "program.transport.review.tool"}` |
| `sourceSettingsDialog` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$clip]}}` `ui.menu.invoke {"id": "clip.sourceSettings"}` |
| `mixerEffects` | `demo` `ui.panel.show {"panel": "AudioTrackMixer"}` `ui.click {"id": "mixer.showEffects"}` |
| `mixerModeMenu` | `demo` `ui.panel.show {"panel": "AudioTrackMixer"}` `ui.click {"id": "mixer.A1.mode"}` |
| `clipMenu` | `demo` `ui.click {"id": "timeline.clip.$clip", "button": "right"}` |
| `projectNewItem` | `demo` `ui.click {"id": "project.button.new-item"}` |
| `lumetriMenu` | `demo` `ui.panel.show {"panel": "LumetriColor"}` `ui.click {"id": "panel.menu.LumetriColor"}` |
| `unsavedOpenDemo` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$clip]}}` `engine.execute {"command": "edit.label.yellow", "params": {}}` `ui.menu.invoke {"id": "file.openDemoProject"}` |
| `unsavedOpen` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$clip]}}` `engine.execute {"command": "edit.label.yellow", "params": {}}` `ui.menu.invoke {"id": "file.open", "params": {"path": "$tmp/other.fcproj"}}` |
| `unsavedClose` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$clip]}}` `engine.execute {"command": "edit.label.yellow", "params": {}}` `ui.menu.invoke {"id": "file.closeProject"}` |
| `unsavedQuit` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$clip]}}` `engine.execute {"command": "edit.label.yellow", "params": {}}` `close` |
| `graphicsProgram` | `demo` `engine.execute {"command": "graphics.newText", "params": {"text": "Title", "track": "auto", "time": 0}}` `engine.execute {"command": "playhead.set", "params": {"seconds": 1}}` `engine.execute {"command": "timeline.select", "params": {"clips": [$topClip]}}` |
| `textProperties` | `demo` `engine.execute {"command": "graphics.newText", "params": {"text": "Title", "track": "auto"}}` `engine.execute {"command": "timeline.select", "params": {"clips": [$topClip]}}` `ui.panel.show {"panel": "Properties"}` `ui.click {"id": "graphics.textProperties"}` |
| `essentialGraphicsEdit` | `demo` `engine.execute {"command": "graphics.newText", "params": {"text": "Title", "track": "auto"}}` `engine.execute {"command": "timeline.select", "params": {"clips": [$topClip]}}` `engine.execute {"command": "graphics.selectLayer", "params": {"clip": $topClip, "layers": []}}` `ui.panel.show {"panel": "EssentialGraphics"}` `ui.click {"id": "essentialGraphics.tab.edit"}` |
| `exportTemplate` | `demo` `engine.execute {"command": "graphics.newText", "params": {"text": "Title", "track": "auto"}}` `engine.execute {"command": "timeline.select", "params": {"clips": [$topClip]}}` `ui.menu.invoke {"id": "graphics.template.export"}` |
| `replaceFonts` | `demo` `ui.menu.invoke {"id": "file.replaceFonts"}` |
| `settingsLabelPicker` | `demo` `ui.menu.invoke {"id": "app.settings.labels"}` `ui.click {"id": "settings.labels.colors.rose.color"}` |
| `clipDialogCancel` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$clip]}}` `ui.menu.invoke {"id": "clip.speedDuration"}` |
| `quickShortNoFolder` | `demo` `ui.set {"quickShort": {"source": "folder", "folder": ""}}` |
| `essentialSoundUntyped` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$audioClip]}}` `ui.panel.show {"panel": "EssentialSound"}` |
| `essentialSoundMusic` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$audioClip]}}` `engine.execute {"command": "essentialSound.setType", "params": {"type": "music"}}` `ui.panel.show {"panel": "EssentialSound"}` |
| `projectBin` | `demo` `ui.set {"projectPanel": {"bin": $itemBin}}` |
| `captionsTimeline` | `demo` `engine.execute {"command": "captions.newTrack", "params": {}}` `engine.execute {"command": "captions.add", "params": {"text": "Hello", "seconds": 1}}` |
| `essentialSoundLoudness` | `demo` `engine.execute {"command": "timeline.select", "params": {"clips": [$audioClip]}}` `engine.execute {"command": "essentialSound.setType", "params": {"type": "dialogue"}}` `ui.panel.show {"panel": "EssentialSound"}` `ui.click {"id": "essentialSound.section.Loudness"}` |
| `textPropertiesType` | `demo` `engine.execute {"command": "graphics.newText", "params": {"text": "Title", "track": "auto"}}` `engine.execute {"command": "timeline.select", "params": {"clips": [$topClip]}}` `ui.panel.show {"panel": "Properties"}` `ui.click {"id": "graphics.textProperties"}` `ui.click {"id": "graphics.textProperties.type"}` |
| `offlineItem` | `demo` `engine.execute {"command": "file.exportFrame", "params": {"path": "$tmp/still.png", "format": "png", "target": "program", "time": 0}}` `engine.execute {"command": "file.import", "params": {"paths": ["$tmp/still.png"]}}` `engine.execute {"command": "project.select", "params": {"items": [$lastItem]}}` `engine.execute {"command": "media.makeOffline", "params": {"items": [$lastItem]}}` |
| `manageGuidesRow` | `demo` `engine.execute {"command": "view.addGuide", "params": {"position": 960}}` `engine.execute {"command": "view.guideTemplates.save", "params": {"name": "contract"}}` `ui.menu.invoke {"id": "view.guideTemplates.manage"}` |
| `sourceAudio` | `demo` `engine.execute {"command": "source.open", "params": {"item": $item}}` `ui.click {"id": "source.settings"}` `ui.click {"id": "source.settings.display.audioWaveform"}` |
| `mixerFxMenu` | `demo` `ui.panel.show {"panel": "AudioTrackMixer"}` `ui.click {"id": "mixer.showEffects"}` `ui.click {"id": "mixer.A1.fx.0"}` `ui.click {"id": "mixer.A1.fx.0.folder.Reverb"}` |
| `trackKeyframes` | `demo` `ui.click {"id": "timeline.track.A1.keyframes"}` |
| `exportYoutube` | `demo` `ui.set {"mode": "export"}` `ui.click {"id": "export.destination.youtube"}` |
| `graphicsTextEdit` | `demo` `engine.execute {"command": "graphics.newText", "params": {"text": "Title", "track": "auto"}}` `engine.execute {"command": "timeline.select", "params": {"clips": [$topClip]}}` `ui.set {"gfxEdit": {"clip": $topClip, "layer": 0, "caret": 0, "anchor": 0}}` |
| `reviewBox` | `demo` `engine.execute {"command": "file.saveAs", "params": {"path": "$tmp/box.fcproj"}}` `ui.click {"id": "program.transport.review.tool"}` `press {"id": "program.review.picture"}` `move {"id": "program.zoom"}` |
| `transitionDrag` | `demo` `ui.panel.show {"panel": "Effects"}` `ui.set {"effectsSearch": "Cross Dissolve"}` `press {"id": "effects.item.cross_dissolve"}` `move {"id": "timeline.clip.$clip"}` |

## Contract

| kind | name | check | state | relied on by |
|---|---|---|---|---|
| method | `ui.inspect` | `{}` | `default` | MCP `ui_inspect`; CLI `call`; web `filmcraft.inspect()`; docs/agents.md, docs/autocut-agent-guide.md §12, docs/control-protocol.md, docs/monitors.md, docs/testing.md |
| method | `ui.elements` | `{"prefix": "tools."}` | `default` | MCP `ui_elements`; CLI `call ui.elements` (and its test in apps/filmcraft-cli/tests/cli.rs); docs/agents.md, docs/autocut-agent-guide.md §12, docs/generation.md, docs/testing.md |
| method | `engine.execute` | `{"command": "project.inspect", "params": {}}` | `default` | MCP `command_run` and every engine tool in bridge mode; CLI `exec`; web `filmcraft.execute`; docs/agents.md, docs/control-protocol.md |
| method | `engine.commands` | `{}` | `default` | web `filmcraft.commands()`; docs/agents.md, docs/control-protocol.md |
| method | `ui.menu.invoke` | `{"id": "window.panel.Timeline"}` | `default` | docs/autocut-agent-guide.md §12 (opening dialogs), docs/control-protocol.md, docs/keyboard.md, docs/testing.md, docs/web.md |
| method | `ui.menu.list` | `{}` | `default` | MCP `ui_control` description; docs/control-protocol.md |
| method | `perf.stats` | `{}` | `default` | `feedback_bundle` in bridge mode (crates/engine/src/feedback.rs); docs/performance.md, docs/gpu.md, docs/control-protocol.md, crates/platform/README.md |
| method | `ui.screenshot` | live: answers once the window presents a frame, which a headless harness never does | `default` | MCP `ui_screenshot` and `render_frame` (panel `Program`) in bridge mode; CLI `call ui.screenshot`; web `filmcraft.screenshot()`; docs/autocut-agent-guide.md §12, docs/agents.md, docs/contributing.md, docs/testing.md, CLAUDE.md |
| method | `ui.panel.show` | `{"panel": "Events"}` | `input` | MCP `ui_control` description; docs/control-protocol.md |
| method | `ui.panel.close` | `{"panel": "Events"}` | `input` | docs/control-protocol.md |
| method | `ui.click` | `{"id": "tools.Razor"}` | `input` | MCP `ui_click`; CLI `call ui.click`; web; docs/agents.md, docs/autocut-agent-guide.md §12, docs/control-protocol.md, docs/testing.md, crates/ui-egui/README.md |
| method | `ui.move` | `{"x": 400, "y": 300}` | `input` | docs/control-protocol.md |
| method | `ui.drag` | `{"from": {"x": 900, "y": 700}, "to": {"x": 905, "y": 700}, "steps": 2}` | `input` | MCP `ui_drag`; docs/agents.md, docs/control-protocol.md, docs/testing.md |
| method | `ui.scroll` | `{"x": 400, "y": 300, "dx": 0, "dy": -10}` | `input` | MCP `ui_control` description; docs/control-protocol.md |
| method | `ui.key` | `{"key": "Escape"}` | `input` | MCP `ui_key`; web; docs/agents.md, docs/control-protocol.md, docs/testing.md |
| method | `ui.type` | `{"text": "a"}` | `input` | MCP `ui_type`; docs/agents.md, docs/control-protocol.md |
| method | `ui.timeline.hit` | `{"x": 400, "y": 700}` | `input` | MCP `ui_control` description; docs/control-protocol.md |
| method | `ui.timeline.locate` | `{"clip": $clip}` | `input` | MCP `ui_control` description; docs/control-protocol.md, docs/testing.md |
| method | `ui.playback` | `{"action": "stop"}` | `input` | MCP `ui_control` description; web (apps/filmcraft-web/tests/smoke.mjs); docs/control-protocol.md, docs/web.md |
| method | `ui.focus` | `{"id": "tools.Razor"}` | `input` | docs/control-protocol.md |
| method | `ui.set` | `{"timeline": {"fit": true}}` | `input` | MCP `ui_control`; web; docs/agents.md, docs/architecture.md, docs/autocut-agent-guide.md §12, docs/control-protocol.md, docs/generation.md, docs/monitors.md, docs/project-files.md |
| method | `ui.resize` | `{"width": 1600, "height": 980}` | `quit` | docs/control-protocol.md |
| method | `app.quit` | `{}` | `quit` | docs/autocut-agent-guide.md §12 (quit safely), docs/control-protocol.md, docs/project-files.md |
| method | `ui.dialog.set` | `{"dialog": "quickShort", "field": "topic", "value": "robots"}` | `quickShort` | docs/control-protocol.md (upstream's dialog methods, AV400) |
| method | `ui.dialog.confirm` | `{"dialog": "quickShort"}` | `quickShortNoFolder` | docs/control-protocol.md |
| method | `ui.dialog.cancel` | `{"dialog": "speedDuration"}` | `clipDialogCancel` | docs/control-protocol.md |
| inspect | `window` | | `default` | web (apps/filmcraft-web/tests/smoke.mjs) |
| inspect | `fps` | | `default` | MCP `ui_inspect` description; web smoke test; docs/agents.md |
| inspect | `playhead` | | `default` | web smoke test |
| inspect | `playback` | | `default` | MCP `ui_inspect` description; web smoke test; docs/agents.md, docs/testing.md |
| inspect | `activeSequence` | | `default` | web smoke test |
| inspect | `selection` | | `default` | MCP `ui_inspect` description |
| inspect | `control` | | `default` | docs/control-protocol.md (`{port, listening, error}`, null without `--control`) |
| inspect | `keyboardFocus` | | `default` | docs/control-protocol.md |
| inspect | `input.mode` | | `default` | docs/control-protocol.md, crates/ui-egui/README.md |
| inspect | `input.nativeWindowFocused` | | `default` | docs/control-protocol.md, crates/ui-egui/README.md |
| inspect | `input.effectiveWindowFocused` | | `default` | docs/control-protocol.md, crates/ui-egui/README.md |
| inspect | `sourcePlayback.playing` | | `default` | docs/monitors.md |
| inspect | `sourcePlayback.audioClock` | | `default` | docs/monitors.md |
| inspect | `sourcePlayback.playhead` | | `default` | docs/monitors.md |
| inspect | `dialogs` | | `default` | docs/control-protocol.md (`ui.dialog.*`) |
| inspect | `ui.tool` | | `default` | MCP `ui_inspect` description; docs/agents.md |
| inspect | `ui.workspace` | | `default` | MCP `ui_inspect` description; docs/agents.md |
| inspect | `ui.dock` | | `default` | MCP `ui_inspect` description ("panels"); docs/control-protocol.md |
| inspect | `ui.focused` | | `default` | docs/control-protocol.md |
| inspect | `ui.timeline.pps` | | `default` | MCP `ui_inspect` description ("timeline zoom"); docs/control-protocol.md |
| inspect | `ui.floating` | | `default` | docs/control-protocol.md (Panel docking) |
| inspect | `ui.program` | | `default` | docs/monitors.md |
| inspect | `ui.source` | | `default` | docs/monitors.md |
| inspect | `ui.panels` | | `default` | docs/control-protocol.md |
| inspect | `ui.keyframe_selection` | | `default` | docs/control-protocol.md |
| inspect | `ui.generate` | | `default` | docs/autocut-agent-guide.md §12, docs/autocut-features.md, docs/control-protocol.md, docs/generation.md |
| inspect | `ui.showcase` | | `default` | docs/control-protocol.md |
| inspect | `ui.review_tool` | | `default` | docs/local-pipeline-upgrades.md (Comment on Frame) |
| inspect | `ui.review_marks` | | `default` | docs/local-pipeline-upgrades.md |
| inspect | `ui.settings` | | `settingsTimeline` | docs/project-files.md (the open Settings dialog's page and draft) |
| inspect | `ui.quick_short` | | `quickShort` | docs/control-protocol.md (`ui.dialog.*`, the `quickShort` key) |
| inspect | `ui.dub_pack` | | `dubPack` | docs/control-protocol.md |
| set | `tool` | `"Razor"` → `ui.tool` | `sets` | docs/control-protocol.md |
| set | `workspace` | `"Editing"` | `sets` | docs/control-protocol.md |
| set | `theme` | `"dark"` | `sets` | docs/control-protocol.md |
| set | `focused` | `"Timeline"` → `ui.focused` | `sets` | docs/control-protocol.md |
| set | `playbackRes` | `"1/2"` | `sets` | docs/control-protocol.md |
| set | `timeline.pps` | `40` → `ui.timeline.target_pps` | `sets` | docs/control-protocol.md, docs/project-files.md |
| set | `timeline.scroll` | `0` → `ui.timeline.target_scroll` | `sets` | docs/control-protocol.md |
| set | `timeline.fit` | `true` | `sets` | docs/control-protocol.md |
| set | `timeline.thumbnails` | `"head"` → `ui.timeline.show_thumbnails` = `true` | `sets` | docs/control-protocol.md (Timeline wrench ▸ Show Video Thumbnails) |
| set | `program.show_rulers` | `true` → `ui.program.show_rulers` | `sets` | docs/control-protocol.md, docs/monitors.md |
| set | `program.show_guides` | `true` → `ui.program.show_guides` | `sets` | docs/control-protocol.md, docs/monitors.md |
| set | `program.lock_guides` | `true` → `ui.program.lock_guides` | `sets` | docs/control-protocol.md, docs/monitors.md |
| set | `program.snap` | `true` → `ui.program.snap` | `sets` | docs/control-protocol.md, docs/monitors.md |
| set | `program.high_quality` | `true` → `ui.program.high_quality` | `sets` | docs/control-protocol.md, docs/monitors.md |
| set | `program.safe_zones` | `"tiktok"` → `ui.program.safe_zones` | `sets` | crates/engine/src/safe_zones.rs, docs/monitors.md |
| set | `program.time_zoom` | `null` → `ui.program.time_zoom` | `sets` | docs/monitors.md |
| set | `source.show_rulers` | `true` → `ui.source.show_rulers` | `sets` | docs/control-protocol.md, docs/monitors.md |
| set | `safeMargins` | `true` → `ui.program.safe_margins` | `sets` | docs/control-protocol.md (the monitors' safe margins) |
| set | `effectsSearch` | `"blur"` → `ui.effects_search` | `sets` | docs/control-protocol.md |
| set | `projectTranscriptQuery` | `"hello"` → `ui.project_transcript_query` | `sets` | docs/control-protocol.md |
| set | `keyframeSelection` | `[]` → `ui.keyframe_selection` | `sets` | docs/control-protocol.md |
| set | `panels.scopes.shown` | `["histogram"]` → `ui.panels.scopes.shown` | `sets` | docs/control-protocol.md |
| set | `panels.timecode.showName` | `true` → `ui.panels.timecode.showName` | `sets` | docs/control-protocol.md |
| set | `panels.reference.display` | `"scopes"` → `ui.panels.reference.display` | `sets` | docs/control-protocol.md |
| set | `panels.progress.showFinished` | `true` → `ui.panels.progress.showFinished` | `sets` | docs/control-protocol.md |
| set | `export.fileName` | `"contract"` → `ui.export.fileName` | `sets` | docs/control-protocol.md |
| set | `export.quickOpen` | `false` → `ui.export.quickOpen` | `sets` | docs/control-protocol.md |
| set | `export.manager.query` | `"h264"` → `ui.export.manager.query` | `sets` | docs/control-protocol.md (Preset Manager) |
| set | `projectPanel.bin` | `null` → `ui.project_panel.bin` | `sets` | web (apps/filmcraft-web/tests/import-bins.mjs), docs/control-protocol.md |
| set | `projectPanel.activeTab` | `null` → `ui.project_panel.activeTab` | `sets` | web (apps/filmcraft-web/tests/import-bins.mjs), docs/control-protocol.md |
| set | `projectPanel.tabs` | `[]` → `ui.project_panel.tabs` | `sets` | web import-bins test, docs/control-protocol.md |
| set | `mediaBrowser.treeWidth` | `220` → `ui.media_browser.treeWidth` | `sets` | docs/control-protocol.md |
| set | `gfxTemplates.query` | `"lower"` → `ui.gfx_templates.query` | `sets` | docs/graphics.md |
| set | `gfxEdit` | `null` → `ui.gfx_edit` | `sets` | docs/graphics.md |
| set | `generate.mode` | `"augment"` → `ui.generate.mode` | `sets` | docs/autocut-agent-guide.md §12, docs/generation.md, docs/control-protocol.md |
| set | `generate.prompt` | `"add snow"` → `ui.generate.prompt` | `sets` | docs/autocut-agent-guide.md §12, docs/generation.md, docs/control-protocol.md |
| set | `generate.animate` | `true` → `ui.generate.animate` | `sets` | docs/generation.md, docs/control-protocol.md |
| set | `generate.variations` | `2` → `ui.generate.variations` | `sets` | docs/generation.md, docs/control-protocol.md |
| set | `generate.fillFrom` | `"before"` → `ui.generate.fillFrom` | `sets` | docs/generation.md, docs/control-protocol.md |
| set | `generate.restyleStrength` | `0.5` → `ui.generate.restyleStrength` | `sets` | docs/generation.md, docs/control-protocol.md |
| set | `showcase.subject` | `"robots"` → `ui.showcase.subject` | `sets` | docs/control-protocol.md, crates/autocut/README.md |
| set | `showcase.voice` | `""` → `ui.showcase.voice` | `sets` | docs/control-protocol.md |
| set | `showcase.album` | `"An album"` → `ui.showcase.album` | `sets` | docs/control-protocol.md |
| set | `showcase.look.outro.channel` | `"A channel"` → `ui.showcase.look.outro.channel` | `sets` | crates/autocut/README.md (Showcases in the app) |
| set | `templates.query` | `"short"` → `ui.templates.query` | `sets` | docs/agents.md (Templates panel) |
| set | `recipes.recordName` | `"mine"` → `ui.recipes.recordName` | `sets` | docs/agents.md (Recipes panel) |
| set | `mode` | `"export"` → `ui.mode` = `"Export"` | `mode` | web (apps/filmcraft-web/tests/smoke.mjs), docs/control-protocol.md |
| set | `quickShort.topic` | `"robots"` → `ui.quick_short.topic` | `quickShort` | docs/control-protocol.md (the Quick Short dialog draft) |
| set | `dubPack.format` | `"wav"` → `ui.dub_pack.format` | `dubPack` | docs/control-protocol.md (the Dub Pack dialog draft) |
| set | `clipDialog.speed` | `50` → `ui.clip_dialog.params.speed` | `clipDialog` | docs/control-protocol.md (fields of the open Edit / Clip / File dialog) |
| set | `menuDialog.scope` | `"project"` → `ui.extras.dialog.params.scope` | `menuDialog` | docs/control-protocol.md (fields of the open menu dialog) |
| set | `settings.page` | `"timeline"` → `ui.settings.page` | `settingsTimeline` | docs/project-files.md (the Settings draft) |
| id | `tools.Razor` | | `default` | MCP `ui_click` example; docs/agents.md, docs/architecture.md, docs/contributing.md, docs/control-protocol.md, docs/testing.md, crates/ui-egui/README.md |
| id | `timeline.clip.$clip` | | `default` | MCP `ui_drag` and `ui_elements` examples; docs/architecture.md, docs/control-protocol.md (as `timeline.clip.<id>`) |
| id | `timeline.track.V1.locked` | | `default` | MCP `ui_click` example; docs/contributing.md, docs/control-protocol.md |
| id | `project.item.$item` | | `projectBin` | MCP `ui_click` example; docs/control-protocol.md (as `project.item.<id>`) |
| id | `panel.tab.Timeline` | | `default` | docs/control-protocol.md |
| id | `panel.Timeline` | | `default` | `ui.screenshot {panel: "Timeline"}` crops to it (MCP `ui_screenshot`); docs/architecture.md |
| id | `panel.Program` | | `default` | MCP `render_frame` in bridge mode (`ui.screenshot {panel: "Program"}`) |
| id | `panel.drag.Timeline` | | `default` | docs/control-protocol.md (as `panel.drag.<Panel>`) |
| id | `program.transport.playback.toggle` | | `default` | docs/control-protocol.md |
| id | `program.transport.review.tool` | | `default` | docs/local-pipeline-upgrades.md (Comment on Frame) |
| id | `program.transport.media.toggleProxies` | | `default` | docs/project-files.md |
| id | `program.zoom` | | `default` | docs/monitors.md (as `<monitor>.zoom`) |
| id | `program.settings` | | `default` | docs/monitors.md (the wrench) |
| id | `program.picture` | | `default` | docs/monitors.md |
| id | `program.zoomBar` | | `default` | docs/monitors.md (as `<monitor>.zoomBar`) |
| id | `program.zoomBar.track` | | `default` | docs/monitors.md |
| id | `timeline.track.A1.keyframes` | | `default` | docs/control-protocol.md (as `timeline.track.A1.keyframes[.<lane>]`) |
| id | `timeline.track.A1.autoDuck` | | `default` | docs/control-protocol.md (as `timeline.track.A<n>.autoDuck`) |
| id | `effects.item.gaussian_blur` | | `effects` | docs/architecture.md, docs/contributing.md, docs/control-protocol.md |
| id | `effectControls.effect.gaussian_blur` | | `effectControls` | docs/testing.md |
| id | `mixer.A1.fader` | | `mixer` | docs/control-protocol.md (as `mixer.<A1/S1/Mix>.<control>`) |
| id | `mixer.A1.value` | | `mixer` | docs/control-protocol.md |
| id | `mixer.A1.pan` | | `mixer` | docs/control-protocol.md |
| id | `mixer.A1.mode` | | `mixer` | docs/control-protocol.md |
| id | `mixer.A1.mute` | | `mixer` | docs/control-protocol.md |
| id | `mixer.A1.solo` | | `mixer` | docs/control-protocol.md |
| id | `mixer.A1.record` | | `mixer` | docs/control-protocol.md |
| id | `mixer.A1.output` | | `mixer` | docs/control-protocol.md |
| id | `mixer.A1.meter` | | `mixer` | docs/control-protocol.md |
| id | `mixer.A1.name` | | `mixer` | docs/control-protocol.md |
| id | `mixer.Mix.fader` | | `mixer` | docs/control-protocol.md |
| id | `mixer.showEffects` | | `mixer` | docs/control-protocol.md |
| id | `mixer.S1.fader` | | `mixerSubmix` | docs/control-protocol.md |
| id | `clipMixer.A1.fader` | | `clipMixer` | docs/control-protocol.md (as `clipMixer.A1.<control>`) |
| id | `clipMixer.A1.mute` | | `clipMixer` | docs/control-protocol.md |
| id | `essentialSound.tab.Edit` | | `essentialSound` | docs/control-protocol.md (as `essentialSound.tab.<Browse/Edit>`) |
| id | `essentialSound.tab.Browse` | | `essentialSound` | docs/control-protocol.md |
| id | `essentialSound.type.Dialogue` | | `essentialSoundUntyped` | docs/control-protocol.md |
| id | `essentialSound.clearType` | | `essentialSound` | docs/control-protocol.md |
| id | `essentialSound.preset` | | `essentialSound` | docs/control-protocol.md |
| id | `essentialSound.repair.noise.on` | | `essentialSound` | docs/control-protocol.md |
| id | `essentialSound.autoMatch` | | `essentialSoundLoudness` | docs/control-protocol.md |
| id | `essentialSound.volume.on` | | `essentialSound` | docs/control-protocol.md |
| id | `essentialSound.mute` | | `essentialSound` | docs/control-protocol.md |
| id | `audioGain.set` | | `audioGain` | docs/control-protocol.md (as `audioGain.<mode/ok/cancel/peak>`) |
| id | `audioGain.normalizeMax` | | `audioGain` | docs/control-protocol.md |
| id | `audioGain.ok` | | `audioGain` | docs/control-protocol.md |
| id | `audioGain.cancel` | | `audioGain` | docs/control-protocol.md |
| id | `audioGain.peak` | | `audioGain` | docs/control-protocol.md |
| id | `colorDialog.working.rec709` | | `colorManagement` | docs/control-protocol.md (as `colorDialog.working.<id>`) |
| id | `colorDialog.wideGamut` | | `colorManagement` | docs/control-protocol.md |
| id | `colorDialog.autoToneMap` | | `colorManagement` | docs/control-protocol.md |
| id | `colorDialog.hlgSdr.ootf` | | `colorManagement` | docs/control-protocol.md |
| id | `colorDialog.ok` | | `colorManagement` | docs/control-protocol.md |
| id | `colorDialog.cancel` | | `colorManagement` | docs/control-protocol.md |
| id | `colorDialog.space.auto` | | `interpretFootage` | docs/control-protocol.md (as `colorDialog.space.<id>`) |
| id | `lumetri.input_lut` | | `lumetri` | docs/control-protocol.md |
| id | `lumetri.look_lut` | | `lumetri` | docs/control-protocol.md |
| id | `scopes.hdrWaveform` | | `hdrScopes` | docs/control-protocol.md |
| id | `shortcuts.key.K` | | `shortcuts` | docs/control-protocol.md |
| id | `shortcuts.ok` | | `shortcuts` | docs/control-protocol.md |
| id | `trimMonitor.outgoing` | | `trim` | docs/control-protocol.md (as `trimMonitor.*`) |
| id | `slipMonitor.previous` | | `slip` | docs/control-protocol.md |
| id | `slipMonitor.in` | | `slip` | docs/control-protocol.md |
| id | `slipMonitor.out` | | `slip` | docs/control-protocol.md |
| id | `slipMonitor.next` | | `slip` | docs/control-protocol.md |
| id | `slipMonitor.inTimecode` | | `slip` | docs/control-protocol.md (as `…Timecode`) |
| id | `slipMonitor.offset` | | `slip` | docs/control-protocol.md |
| id | `newProject.save` | | `unsavedNew` | docs/control-protocol.md, docs/project-files.md (as `<dialog>.save`) |
| id | `newProject.dontSave` | | `unsavedNew` | docs/control-protocol.md, docs/project-files.md |
| id | `newProject.cancel` | | `unsavedNew` | docs/control-protocol.md, docs/project-files.md |
| id | `panel.float.0.move` | | `floating` | docs/control-protocol.md (as `panel.float.<index>.move`) |
| id | `panel.float.0.resize` | | `floating` | docs/control-protocol.md |
| id | `program.zoom.fit` | | `monitorZoom` | docs/monitors.md (as `<monitor>.zoom.<level>`) |
| id | `program.settings.display.composite` | | `monitorSettings` | docs/monitors.md (as `<monitor>.settings.<command suffix>`; its example `display.alpha` is in the RGBA Channels submenu, which has no id to open it by) |
| id | `program.settings.safeZones` | | `monitorSettings` | docs/monitors.md |
| id | `program.settings.safeZones.tiktok` | | `monitorSafeZonesMenu` | docs/monitors.md |
| id | `program.safeZones` | | `safeZones` | docs/monitors.md (as `<monitor>.safeZones`) |
| id | `program.ruler.top` | | `rulersAndGuides` | docs/monitors.md (as `<monitor>.ruler.top/left`) |
| id | `program.ruler.left` | | `rulersAndGuides` | docs/monitors.md |
| id | `program.guide.0` | | `rulersAndGuides` | docs/monitors.md (as `<monitor>.guide.<n>`) |
| id | `guides.add.vertical` | | `addGuide` | docs/monitors.md |
| id | `guides.add.position` | | `addGuide` | docs/monitors.md |
| id | `guides.add.ok` | | `addGuide` | docs/monitors.md |
| id | `guides.save.name` | | `saveGuides` | docs/monitors.md |
| id | `guides.save.ok` | | `saveGuides` | docs/monitors.md |
| id | `guides.manage.close` | | `manageGuides` | docs/monitors.md |
| id | `program.compare.reference` | | `comparison` | docs/monitors.md (as `program.compare.reference/prev/next/set`) |
| id | `program.compare.set` | | `comparison` | docs/monitors.md |
| id | `source.drag.video` | | `source` | docs/monitors.md |
| id | `source.drag.audio` | | `source` | docs/monitors.md |
| id | `source.drag.both` | | `source` | docs/monitors.md |
| id | `source.picture` | | `source` | docs/monitors.md |
| id | `source.range.in` | | `source` | docs/monitors.md |
| id | `source.range.out` | | `source` | docs/monitors.md |
| id | `source.range.body` | | `source` | docs/monitors.md |
| id | `source.zoom` | | `source` | docs/monitors.md (as `<monitor>.zoom`) |
| id | `source.transport.media.toggleProxies` | | `source` | docs/project-files.md |
| id | `source.settings.loop` | | `sourceSettings` | docs/monitors.md |
| id | `program.range.in` | | `programRange` | docs/monitors.md |
| id | `program.range.out` | | `programRange` | docs/monitors.md |
| id | `program.range.body` | | `programRange` | docs/monitors.md |
| id | `settings.category.timeline` | | `settingsTimeline` | docs/project-files.md (as `settings.category.<id>`) |
| id | `settings.timeline.autoScroll` | | `settingsTimeline` | docs/project-files.md (as `settings.<key>`) |
| id | `settings.help` | | `settingsTimeline` | docs/project-files.md |
| id | `settings.reset` | | `settingsTimeline` | docs/project-files.md |
| id | `settings.cancel` | | `settingsTimeline` | docs/project-files.md |
| id | `settings.ok` | | `settingsTimeline` | docs/project-files.md |
| id | `settings.labels.colors.rose.color` | | `settingsLabels` | docs/project-files.md |
| id | `settings.mediaCache.clean` | | `settingsMediaCache` | docs/project-files.md, crates/engine/src/settings.rs |
| id | `recovery.later` | live: the Recover dialog opens only with a recovery journal another session left in the data folder | `recovery` | docs/project-files.md |
| id | `recovery.discard` | live: needs a recovery journal another session left | `recovery` | docs/project-files.md |
| id | `revert.yes` | | `revert` | docs/project-files.md |
| id | `revert.no` | | `revert` | docs/project-files.md |
| id | `linkMedia.row.0` | | `linkMedia` | docs/project-files.md (as `linkMedia.row.<n>`) |
| id | `linkMedia.match.fileName` | | `linkMedia` | docs/project-files.md |
| id | `linkMedia.search` | | `linkMedia` | docs/project-files.md |
| id | `linkMedia.locate` | | `linkMedia` | docs/project-files.md |
| id | `linkMedia.offline` | | `linkMedia` | docs/project-files.md |
| id | `linkMedia.cancel` | | `linkMedia` | docs/project-files.md |
| id | `makeOffline.keep` | | `makeOffline` | docs/project-files.md (as `makeOffline.keep/delete/ok/cancel`) |
| id | `makeOffline.ok` | | `makeOffline` | docs/project-files.md |
| id | `makeOffline.cancel` | | `makeOffline` | docs/project-files.md |
| id | `proxies.destination` | | `proxies` | docs/project-files.md |
| id | `proxies.ok` | | `proxies` | docs/project-files.md |
| id | `proxies.cancel` | | `proxies` | docs/project-files.md |
| id | `pm.mode.collect` | | `projectManager` | docs/project-files.md (as `pm.mode.<collect/consolidate>`) |
| id | `pm.excludeUnused` | | `projectManager` | docs/project-files.md |
| id | `pm.destination` | | `projectManager` | docs/project-files.md |
| id | `pm.calculate` | | `projectManager` | docs/project-files.md |
| id | `pm.ok` | | `projectManager` | docs/project-files.md |
| id | `pm.cancel` | | `projectManager` | docs/project-files.md |
| id | `timeline.captionTrack.C1` | | `captionsTimeline` | docs/captions.md (as `timeline.captionTrack.C1[.locked/.enabled]`) |
| id | `text.tab.Captions` | | `captions` | docs/captions.md |
| id | `text.captions.add` | | `captions` | docs/captions.md (as `text.captions.add/split/merge/delete/export/search/track`) |
| id | `text.captions.search` | | `captions` | docs/captions.md |
| id | `graphics.NewTextLayer` | | `graphics` | docs/graphics.md |
| id | `graphics.NewRectangle` | | `graphics` | docs/graphics.md |
| id | `graphics.sourceText` | | `graphics` | docs/graphics.md |
| id | `graphics.layers.0` | | `graphics` | docs/graphics.md (as `graphics.layers.<n>`) |
| id | `graphics.textProperties` | | `graphics` | docs/graphics.md |
| id | `essentialGraphics.tab.browse` | | `essentialGraphics` | docs/graphics.md |
| id | `essentialGraphics.tab.edit` | | `essentialGraphics` | docs/graphics.md |
| id | `gfxTemplates.search` | | `essentialGraphics` | docs/graphics.md |
| id | `gfxTemplates.category` | | `essentialGraphics` | docs/graphics.md |
| id | `markerProperties.name` | | `markerEdit` | docs/agents.md (Edit Marker) |
| id | `markerProperties.comment` | | `markerEdit` | docs/agents.md |
| id | `markerProperties.apply` | | `markerEdit` | docs/agents.md |
| id | `markerProperties.cancel` | | `markerEdit` | docs/agents.md |
| id | `markerProperties.delete` | | `markerEdit` | docs/agents.md |
| id | `markers.search` | | `markersPanel` | docs/agents.md (Markers panel) |
| id | `markers.selectAll` | | `markersPanel` | docs/agents.md |
| id | `markers.manageColors` | | `markersPanel` | docs/agents.md |
| id | `palette.add` | | `projectColors` | docs/agents.md (Project Colors, as `palette.*`) |
| id | `about.tab.contributors` | | `about` | docs/contributors.md (as `about.tab.*`) |
| id | `export.preview.scrub` | | `export` | crates/ui-egui/README.md (Export mode) |
| id | `export.preview.timecode` | | `export` | crates/ui-egui/README.md |
| id | `program.review.text` | | `review` | docs/local-pipeline-upgrades.md (Comment on Frame) |
| id | `program.review.save` | | `review` | docs/local-pipeline-upgrades.md, docs/autocut-features.md |
| id | `program.review.clear` | | `review` | docs/local-pipeline-upgrades.md |
| id | `program.review.done` | | `review` | docs/local-pipeline-upgrades.md |
| id | `program.review.prev` | | `review` | docs/local-pipeline-upgrades.md |
| id | `program.review.next` | | `review` | docs/local-pipeline-upgrades.md |
| id | `program.review.picture` | | `review` | docs/local-pipeline-upgrades.md |
| id | `showcase.analyze` | | `showcase` | docs/control-protocol.md |
| id | `showcase.writeScript` | | `showcase` | docs/control-protocol.md |
| id | `showcase.build` | | `showcase` | docs/control-protocol.md |
| id | `showcase.buildExport` | | `showcase` | docs/control-protocol.md |
| id | `showcase.lookOpen` | | `showcase` | crates/autocut/README.md |
| id | `showcase.style` | | `showcase` | crates/autocut/README.md |
| id | `showcase.outroChannel` | | `showcase` | crates/autocut/README.md |
| id | `showcase.cancel` | live: shown only while a showcase job runs, which needs the analysis models | `showcase` | docs/control-protocol.md |
| id | `generate.run` | | `generate` | docs/autocut-agent-guide.md §12, docs/control-protocol.md, docs/generation.md |
| id | `generate.prompt` | | `generate` | docs/generation.md (as `generate.*`) |
| id | `generate.stop` | live: shown only while a generation runs, which needs the user's generation tools | `generate` | docs/autocut-agent-guide.md §12, docs/control-protocol.md |
| id | `quickShort.topic` | | `quickShort` | plan/ui-upgrade-2026-12.md §2 (Quick Short: ids and `ui.set` change in the re-home) |
| id | `quickShort.go` | | `quickShort` | plan/ui-upgrade-2026-12.md §2 (Quick Short) |
| id | `quickShort.cancel` | | `quickShort` | plan/ui-upgrade-2026-12.md §2 (Quick Short) |
| id | `dubPack.go` | | `dubPack` | plan/ui-upgrade-2026-12.md §2 (Dub Pack: ids and `ui.set` change in the re-home) |
| id | `dubPack.plan` | | `dubPack` | plan/ui-upgrade-2026-12.md §2 (Dub Pack) |
| id | `dubPack.cancel` | | `dubPack` | plan/ui-upgrade-2026-12.md §2 (Dub Pack) |
| id | `speedDuration.ok` | | `clipDialog` | crates/ui-egui clip dialogs' `<p>.ok`, docs/control-protocol.md (`clipDialog`) |
| id | `find.ok` | | `menuDialog` | menu dialogs' `<p>.ok`, docs/control-protocol.md (`menuDialog`) |
| id | `program.aim360` | | `aim360` | docs/360-video.md, crates/engine/src/aim360.rs |
| id | `mixer.A1.panValue` | | `mixer` | docs/control-protocol.md |
| id | `mixer.S1.soloSafe` | | `mixerSubmix` | docs/control-protocol.md |
| id | `mixer.A1.input` | | `mixer` | docs/control-protocol.md |
| id | `clipMixer.A1.pan` | | `clipMixer` | docs/control-protocol.md |
| id | `clipMixer.A1.solo` | | `clipMixer` | docs/control-protocol.md |
| id | `clipMixer.A1.value` | | `clipMixer` | docs/control-protocol.md |
| id | `essentialSound.section.Repair` | | `essentialSound` | docs/control-protocol.md (as `essentialSound.section.<Name>`) |
| id | `essentialSound.ducking.against.Dialogue` | | `essentialSoundMusic` | docs/control-protocol.md (as `essentialSound.ducking.against.<Type>`) |
| id | `essentialSound.generateDucking` | | `essentialSoundMusic` | docs/control-protocol.md |
| id | `audioGain.adjust` | | `audioGain` | docs/control-protocol.md |
| id | `audioGain.normalizeAll` | | `audioGain` | docs/control-protocol.md |
| id | `colorDialog.working.rec2100-pq` | | `colorManagement` | docs/control-protocol.md |
| id | `shortcuts.cancel` | | `shortcuts` | docs/control-protocol.md (as `shortcuts.*`) |
| id | `shortcuts.search` | | `shortcuts` | docs/control-protocol.md (as `shortcuts.*`) |
| id | `trimMonitor.incoming` | | `trim` | docs/control-protocol.md (as `trimMonitor.*`) |
| id | `trimMonitor.exit` | | `trim` | docs/control-protocol.md (as `trimMonitor.*`) |
| id | `slipMonitor.outTimecode` | | `slip` | docs/control-protocol.md |
| id | `slipMonitor.previousTimecode` | | `slip` | docs/control-protocol.md |
| id | `slipMonitor.nextTimecode` | | `slip` | docs/control-protocol.md |
| id | `slipMonitor.offsetTimecode` | | `slip` | docs/control-protocol.md |
| id | `program.compare.prev` | | `comparison` | docs/monitors.md |
| id | `program.compare.next` | | `comparison` | docs/monitors.md |
| id | `guides.add.horizontal` | | `addGuide` | docs/monitors.md |
| id | `guides.add.cancel` | | `addGuide` | docs/monitors.md |
| id | `guides.save.cancel` | | `saveGuides` | docs/monitors.md |
| id | `settings.timeline.autoScroll.pageScroll` | | `settingsAutoScroll` | docs/project-files.md (as `settings.<key>.<value>`, the items of an open dropdown) |
| id | `settings.labels.colors.rose.color.hex` | live: FilmCraft draws its own colour picker only off macOS; on macOS the system colour panel opens | `settingsLabelPicker` | docs/project-files.md (as `settings.<key>.hex`) |
| id | `recovery.recover` | live: shown with a recovery candidate, which needs another session's journal in the data folder | `recovery` | docs/project-files.md |
| id | `recovery.item.0` | live: needs a recovery candidate (another session's journal) | `recovery` | docs/project-files.md (as `recovery.item.<n>`) |
| id | `linkMedia.alignTimecode` | | `linkMedia` | docs/project-files.md |
| id | `linkMedia.relinkOthers` | | `linkMedia` | docs/project-files.md |
| id | `linkMedia.folder` | | `linkMedia` | docs/project-files.md |
| id | `linkMedia.browse` | | `linkMedia` | docs/project-files.md |
| id | `linkMedia.exactName` | | `linkMedia` | docs/project-files.md |
| id | `linkMedia.offlineAll` | | `linkMedia` | docs/project-files.md |
| id | `makeOffline.delete` | | `makeOffline` | docs/project-files.md |
| id | `proxies.browse` | | `proxies` | docs/project-files.md |
| id | `pm.handles` | | `projectManager` | docs/project-files.md |
| id | `pm.includeProxies` | | `projectManager` | docs/project-files.md |
| id | `pm.includePreviews` | | `projectManager` | docs/project-files.md |
| id | `pm.browse` | | `projectManager` | docs/project-files.md |
| id | `pm.mode.consolidate` | | `projectManager` | docs/project-files.md |
| id | `pm.seq.$seq` | | `projectManager` | docs/project-files.md (as `pm.seq.<id>`) |
| id | `timeline.caption.$caption` | | `captionsTimeline` | docs/captions.md (as `timeline.caption.<id>`) |
| id | `timeline.captionTrack.C1.locked` | | `captionsTimeline` | docs/captions.md |
| id | `timeline.captionTrack.C1.enabled` | | `captionsTimeline` | docs/captions.md |
| id | `text.captions.split` | | `captions` | docs/captions.md |
| id | `text.captions.merge` | | `captions` | docs/captions.md |
| id | `text.captions.delete` | | `captions` | docs/captions.md |
| id | `text.captions.export` | | `captions` | docs/captions.md |
| id | `text.captions.track` | | `captions` | docs/captions.md |
| id | `text.captions.$caption.in` | | `captions` | docs/captions.md (as `text.captions.<id>.in/out/text/goto/row`) |
| id | `text.captions.$caption.out` | | `captions` | docs/captions.md |
| id | `text.captions.$caption.text` | | `captions` | docs/captions.md |
| id | `text.captions.$caption.goto` | | `captions` | docs/captions.md |
| id | `text.captions.$caption.row` | | `captions` | docs/captions.md |
| id | `text.captions.style.size` | | `captions` | docs/captions.md (as `text.captions.style.*`) |
| id | `graphics.NewEllipse` | | `graphics` | docs/graphics.md |
| id | `graphics.deleteLayer` | | `graphics` | docs/graphics.md |
| id | `graphics.align.left` | | `graphics` | docs/graphics.md (as `graphics.align.<how>`) |
| id | `graphics.distribute.horizontal` | | `graphics` | docs/graphics.md (as `graphics.distribute.<axis>`) |
| id | `gfxTemplates.apply` | | `essentialGraphics` | docs/graphics.md |
| id | `gfxTemplates.install` | | `essentialGraphics` | docs/graphics.md |
| id | `markerProperties.author` | | `markerEdit` | docs/agents.md |
| id | `markerProperties.time` | | `markerEdit` | docs/agents.md |
| id | `markerProperties.duration` | | `markerEdit` | docs/agents.md |
| id | `markerProperties.addColor` | | `markerEdit` | docs/agents.md |
| id | `markerProperties.kind.chapter` | | `markerEdit` | docs/agents.md (as `markerProperties.kind.<kind>`) |
| id | `markerProperties.previous` | | `markerEdit` | docs/agents.md |
| id | `markerProperties.next` | | `markerEdit` | docs/agents.md |
| id | `markers.scope.Source` | | `markersPanel` | docs/agents.md (as `markers.scope.Sequence/Source`) |
| id | `markers.deleteSelected` | | `markersPanel` | docs/agents.md |
| id | `about.credits.sort` | | `aboutCredits` | docs/contributors.md (as `about.credits.*`) |
| id | `export.preview.toggle` | | `export` | crates/ui-egui/README.md (`export.preview.*`) |
| id | `program.review.mark.c1` | | `reviewComment` | docs/local-pipeline-upgrades.md (as `program.review.mark.<id>`) |
| id | `program.review.comment.c1` | | `reviewComment` | docs/local-pipeline-upgrades.md (as `program.review.comment.<id>`) |
| id | `showcase.analyzeOpen` | | `showcase` | docs/control-protocol.md (the Analyze form) |
| id | `generate.mode.image` | | `generate` | docs/generation.md (as `generate.*`) |
| id | `quickShort.source.selection` | | `quickShort` | plan/ui-upgrade-2026-12.md §2 (Quick Short) |
| id | `quickShort.template` | | `quickShort` | plan/ui-upgrade-2026-12.md §2 (Quick Short) |
| id | `quickShort.seconds` | | `quickShort` | plan/ui-upgrade-2026-12.md §2 (Quick Short) |
| id | `quickShort.platform` | | `quickShort` | plan/ui-upgrade-2026-12.md §2 (Quick Short) |
| id | `dubPack.out` | | `dubPack` | plan/ui-upgrade-2026-12.md §2 (Dub Pack) |
| id | `dubPack.voice` | | `dubPack` | plan/ui-upgrade-2026-12.md §2 (Dub Pack) |
| id | `dubPack.check` | | `dubPack` | plan/ui-upgrade-2026-12.md §2 (Dub Pack) |
| id | `speedDuration.cancel` | | `clipDialog` | crates/ui-egui clip dialogs' `<p>.cancel`, docs/control-protocol.md |
| id | `speedDuration.speed` | | `clipDialog` | crates/ui-egui clip dialogs' `<p>.<key>`, docs/control-protocol.md |
| id | `find.cancel` | | `menuDialog` | menu dialogs' `<p>.cancel`, docs/control-protocol.md (`menuDialog`) |
| id | `export.uploadGooglePhotos` | live: shown under the summary after an export finished and with Google Photos connected | `export` | crates/gphotos/README.md |
| id | `export.uploadYouTube` | live: shown after an export finished, with a YouTube channel connected | `export` | crates/youtube/README.md |
| id | `export.youtube.channel` | live: shown after an export finished, with a YouTube channel connected | `export` | crates/youtube/README.md |
| id | `mixer.A1.fx.0` | | `mixerEffects` | docs/control-protocol.md (as `mixer.<strip>.fx.<n>`) |
| id | `mixer.A1.send.0` | | `mixerEffects` | docs/control-protocol.md (as `mixer.<strip>.send.<n>`) |
| id | `mixer.A1.mode.Touch` | | `mixerModeMenu` | docs/control-protocol.md (popup entries below a control) |
| id | `mixer.transport.playback.toggle` | | `mixer` | docs/control-protocol.md (as `mixer.transport.<cmd>`) |
| id | `timeline.clipMenu.timeline.newAdjustmentClip` | | `clipMenu` | docs/control-protocol.md (Adjustment clips) |
| id | `project.newItem.timeline.newAdjustmentClip` | | `projectNewItem` | docs/control-protocol.md (Adjustment clips) |
| id | `lumetri.section.Basic Correction` | | `lumetri` | docs/control-protocol.md (as `lumetri.section.<section>`) |
| id | `lumetri.switch.Basic Correction` | | `lumetri` | docs/control-protocol.md (as `lumetri.switch.<section>`) |
| id | `panel.menu.LumetriColor.exportCube` | | `lumetriMenu` | docs/control-protocol.md (Colour) |
| id | `openDemoProject.save` | | `unsavedOpenDemo` | docs/control-protocol.md, docs/project-files.md (as `openDemoProject.*`) |
| id | `openDemoProject.dontSave` | | `unsavedOpenDemo` | docs/control-protocol.md, docs/project-files.md |
| id | `openDemoProject.cancel` | | `unsavedOpenDemo` | docs/control-protocol.md, docs/project-files.md |
| id | `openProject.save` | | `unsavedOpen` | docs/control-protocol.md, docs/project-files.md (as `openProject.*`) |
| id | `openProject.dontSave` | | `unsavedOpen` | docs/control-protocol.md, docs/project-files.md |
| id | `openProject.cancel` | | `unsavedOpen` | docs/control-protocol.md, docs/project-files.md |
| id | `closeProject.save` | | `unsavedClose` | crates/ui-egui clip dialogs (Close Project prompt), docs/control-protocol.md |
| id | `closeProject.dontSave` | | `unsavedClose` | crates/ui-egui clip dialogs, docs/control-protocol.md |
| id | `closeProject.cancel` | | `unsavedClose` | crates/ui-egui clip dialogs, docs/control-protocol.md |
| id | `quit.save` | | `unsavedQuit` | crates/ui-egui clip dialogs (Quit prompt), docs/control-protocol.md |
| id | `quit.dontSave` | | `unsavedQuit` | crates/ui-egui clip dialogs, docs/control-protocol.md |
| id | `quit.cancel` | | `unsavedQuit` | crates/ui-egui clip dialogs, docs/control-protocol.md |
| id | `program.layer.$topClip.0` | | `graphicsProgram` | docs/graphics.md (as `program.layer.<clip>.<layer>`) |
| id | `program.layer.$topClip.0.handle.0` | | `graphicsProgram` | docs/graphics.md (as `program.layer.<clip>.<layer>.handle.<n>`) |
| id | `program.layer.$topClip.0.anchor` | | `graphicsProgram` | docs/graphics.md |
| id | `graphics.textProperties.type` | | `textProperties` | docs/graphics.md |
| id | `graphics.textProperties.type.point` | | `textPropertiesType` | docs/graphics.md |
| id | `graphics.textProperties.type.paragraph` | | `textPropertiesType` | docs/graphics.md |
| id | `graphics.textProperties.ligatures` | | `textProperties` | docs/graphics.md |
| id | `graphics.textProperties.ok` | | `textProperties` | docs/graphics.md |
| id | `graphics.textProperties.cancel` | | `textProperties` | docs/graphics.md |
| id | `graphics.time.intro` | | `essentialGraphicsEdit` | docs/graphics.md (as `graphics.time.intro/outro`) |
| id | `graphics.time.outro` | | `essentialGraphicsEdit` | docs/graphics.md |
| id | `graphics.roll.mode` | | `essentialGraphicsEdit` | docs/graphics.md (as `graphics.roll.*`) |
| id | `exportTemplate.name` | | `exportTemplate` | docs/graphics.md (as `exportTemplate.*`) |
| id | `exportTemplate.ok` | | `exportTemplate` | docs/graphics.md |
| id | `exportTemplate.cancel` | | `exportTemplate` | docs/graphics.md |
| id | `replaceFonts.from` | | `replaceFonts` | docs/graphics.md (as `replaceFonts.*`) |
| id | `replaceFonts.to` | | `replaceFonts` | docs/graphics.md |
| id | `replaceFonts.ok` | | `replaceFonts` | docs/graphics.md |
| id | `replaceFonts.cancel` | | `replaceFonts` | docs/graphics.md |
| id | `proxies.preset.prores_proxy_quarter` | | `proxies` | docs/project-files.md (as `proxies.preset.<id>`) |
| id | `linkMedia.match.extension` | | `linkMedia` | docs/project-files.md (as `linkMedia.match.<fileName/extension/…>`) |
| id | `linkMedia.match.duration` | | `linkMedia` | docs/project-files.md |
| id | `markerProperties.preset.Rose` | | `markerEdit` | docs/agents.md (as `markerProperties.preset.<label>`) |
| id | `markerProperties.range` | | `markerEdit` | docs/agents.md |
| id | `export.destination.mediaFile` | | `export` | crates/instagram/README.md (as `export.destination.<id>`) |
| id | `export.destination.youtube` | | `export` | crates/instagram/README.md, crates/youtube/README.md |
| id | `text.captions.animated.bold` | | `captions` | docs/captions.md (as `text.captions.animated.*`) |
| id | `essentialSound.repair.noise.amount` | | `essentialSound` | docs/control-protocol.md |
| id | `essentialSound.volume.levelDb` | | `essentialSound` | docs/control-protocol.md |
| id | `project.item.$lastItem.offline` | | `offlineItem` | docs/project-files.md (as `project.item.<id>.offline`) |
| id | `guides.manage.row.0` | | `manageGuidesRow` | docs/monitors.md (as `guides.manage.row.<n>`) |
| id | `guides.manage.apply` | | `manageGuidesRow` | docs/monitors.md |
| id | `guides.manage.delete` | | `manageGuidesRow` | docs/monitors.md |
| id | `source.waveform` | | `sourceAudio` | docs/monitors.md |
| id | `mixer.A1.fx.0.studio_reverb` | | `mixerFxMenu` | docs/control-protocol.md (popup entries below a control) |
| id | `timeline.track.A1.keyframes.volume` | | `trackKeyframes` | docs/control-protocol.md (as `timeline.track.A1.keyframes[.<lane>]`) |
| id | `clipMixer.A1.keyframe` | | `clipMixer` | docs/control-protocol.md |
| id | `export.publish.title` | | `exportYoutube` | crates/instagram/README.md (as `export.publish.*`) |
| id | `export.publish.privacy` | | `exportYoutube` | crates/instagram/README.md (as `export.publish.*`) |
| id | `program.textEdit` | | `graphicsTextEdit` | docs/graphics.md |
| id | `graphics.prop.tracking.stopwatch` | | `graphics` | docs/graphics.md (as `graphics.prop.<id>.stopwatch`) |
| id | `graphics.prop.font` | | `graphics` | docs/graphics.md (as `graphics.prop.<parameter id>`) |
| id | `graphics.section.Text` | | `graphics` | docs/graphics.md (as `graphics.section.<name>`) |
| id | `graphics.pin.to` | | `graphics` | docs/graphics.md (as `graphics.pin.to/left/top/right/bottom`) |
| id | `gfxTemplates.item.builtin:title-centered` | | `essentialGraphics` | docs/graphics.md (as `gfxTemplates.item.<id>`) |
| id | `essentialSound.section.Repair.toggle` | | `essentialSound` | docs/control-protocol.md (as `essentialSound.section.<Name>.toggle`) |
| id | `essentialSound.preset.save` | | `essentialSound` | docs/control-protocol.md (as `essentialSound.preset[.save/.delete/.name/.ok]`) |
| id | `essentialSound.preset.delete` | | `essentialSound` | docs/control-protocol.md |
| id | `essentialSound.repair.humHz.0` | | `essentialSound` | docs/control-protocol.md (as `essentialSound.repair.humHz.<i>`) |
| id | `text.captions.style.font` | | `captions` | docs/captions.md (as `text.captions.style.*`) |
| id | `shortcuts.cell.sequence.addEdit` | | `shortcuts` | docs/control-protocol.md (as `shortcuts.cell.<command>`) |
| id | `linkMedia.link` | | `linkMedia` | docs/project-files.md |
| id | `linkMedia.preview` | | `linkMedia` | docs/project-files.md |
| id | `export.upload.status` | live: shown after an export finished | `export` | crates/gphotos/README.md |
| id | `export.youtube.connect` | live: shown after an export finished, with no YouTube channel connected | `export` | crates/youtube/README.md |
| id | `program.review.box` | | `reviewBox` | docs/local-pipeline-upgrades.md |
| id | `sourceSettings.ok` | | `sourceSettingsDialog` | docs/autocut-features.md (as `sourceSettings.*`) |
| id | `timeline.transitionDropPreview` | | `transitionDrag` | crates/ui-egui/README.md |
