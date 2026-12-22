# FilmCraft interface

The egui frontend draws panels and dialogs, and dispatches project changes through the engine.
Interactive controls keep stable automation ids regardless of the interface language.

## Panel models

Some of AutoCut's panels keep their state, the engine commands their buttons run and the jobs they
follow in a model under `src/models/`, with no drawing; the panel in `src/panels/` only draws it
and hands back what the user did. The models use the engine, serde and the interface strings, never
egui, the app or the panels (a unit test scans them), so they can move to another interface as
they are. Their drafts keep the `UiState` serde names agents use with `ui.set`. Models: the
Showcase panel; the Templates panel with Save as Template; the Generate Audio panel and its music
preview; Export mode's Destinations and publishing form, its Upload to Google Photos and Upload to
YouTube, and its EXR bit depth, Video is VR and embedded captions rows (`models/export.rs`, whose
state is flattened into Export mode's); the Text to Speech panel with voice cloning, the emotion,
the Malayalam voice styles, the strict check and the model downloads; the Program monitor's
Comment and Track tools, Aim 360° Camera, the Platform Safe Zones and the Object Mask tool.

## Lined Script coverage

Lined Script opens project items in tabs. Its internal Help tab appears when the last script closes and can be reopened from the question-mark menu. Practice edits and marks reset when the user leaves Help.
USER asks HELP how to use a lined script. HELP walks through four numbered steps in dialogue.
The scene wraps and scrolls in small panels. The **?** button includes quick instructions and a link to the [Lined Script guide](../../docs/lined-script.md).
Toolbar controls wrap onto additional rows when the panel is narrow, keeping Scene/Page labels
with their menus and placing search and the document below the measured toolbar height.

Plain text copied from another app can be pasted directly into Lined Script. Paste inserts rows after the selected range (or appends). Choose **Blank** first to keep pasted text as a project script.
While editing a row, paste replaces the text selection at the caret. Each hard line break
adds a row, including blank and terminal rows, with CRLF treated as one break. Later rows
retain stable IDs, labels, candles and marks. A single Undo removes the paste while keeping
text typed beforehand. Clicking outside a Lined Script text field commits the edit and releases input
focus, including clicks into blank canvas or another panel. Oversized text, lines and invalid
offsets fail before any paste edit.

Trimming a take candle hides annotations outside its coverage while preserving their line IDs,
mark IDs and source times. Expanding coverage restores marks, row colors and off-screen passages.
Hidden marks cannot be selected or used to cue Source and do not choose the default thumbnail.
Scene and Page menus retain repeated labels as separate navigation points in script order.
Double-clicking a candle, its mark or a setup thumbnail cues the linked clip and activates Source
for playback shortcuts. Thumbnails open the displayed candle at its thumbnail frame (or first
visible mark, then source start). A single mark click cues Source while retaining Lined Script editing focus.
Setup thumbnails and take-number boxes sit above the first covered row; candle caps, endpoint
handles, off-screen notation and marks align with that row, including blank and wrapped lines.
Candles extend to the exact top and bottom boundaries of their covered rows. The short gray end
caps keep equal heights independently of the first row’s available space.
Clicking a script row anywhere across the canvas clears the active candle, thumbnail and mark
and selects that line; Shift-click extends the line range on press, retaining the endpoint if
the pointer slips or Shift is released before the mouse button. Clicking below the rows clears the
line selection too. Floating thumbnails, candles and marks retain their own click targets.
Backspace/Delete removes the selected mark, candle, or thumbnail's entire setup.
Deleting the final candle removes the empty setup. These commands retain script text and source
media, support Undo, and leave text-field editing alone. Selection clears after deletion to avoid
deleting another object on a repeated key press. Layout and search caches retain the document Arc,
so unrelated project edits do not rescan the script and document changes invalidate them safely.
Project clips can be dropped across the full canvas width. Selected rows anchor both the preview
and the new candle regardless of the pointer row. The dropped setup is centered at the pointer’s
horizontal position, including when scrolled, and stays separate even if its thumbnail overlaps
another setup when the pointer is outside its thumbnail. Dropping directly onto an online thumbnail
adds a candle to that setup, using selected rows or the last candle's coverage when no rows are selected.
A standard egui horizontal scrollbar spans the canvas when the take columns overflow,
using the Timeline's rounded track and thumb styling with scroll-only interaction. Without selected
rows, an explicit candle target takes precedence over creating a setup on the hovered line.
Missing-source thumbnails and candles are explicit recovery targets even with selected rows:
dropping an available Project clip reconnects them instead of creating another instance. Both
context menus also offer Rebind to Selected Project Clip, enabled for one compatible available
Project selection. Recovery reconnects matching candles across all scripts in one Undo step,
using the old Project source ID or retained footage fingerprint, never a filename match.
Matching footage preserves marks, coverage and styling; incompatible footage or a source span
excluding existing marks requires review before any candle changes. Without a retained source ID
or fingerprint, only the targeted candle can be identified safely. `script.rebindTake` exposes
this batch behavior through optional `allMatching:true`; its default remains a single take.
Script `layout.rs` shares row measurements and candle geometry across painting, endpoint targets and
off-screen notation. `selection.rs` owns document-local state transitions: switching scripts through
the toolbar, commands, creation/import or Find in Lined Script clears old edits, drags and replacement
confirmations while retaining view preferences and the section clipboard.
The `script_ui` integration tests cover endpoint drags, hidden-mark targets and repeated labels;
engine tests cover saved data, undo/redo, section copies and deleting hidden lines.
`script.addTake` accepts optional `x` for a new setup in viewport-width units (0–10,000).
Positions beyond the first viewport require this version when reopening; older builds restrict them to 0–1.

## Control input limits

The control channel bounds `ui.click` to 10 clicks and `ui.drag` to 1024 movement steps (#2784).
The MCP bridge sends null for omitted counts/steps, so the validator treats null like an absent
field: one click or 12 drag steps. Negative, fractional, non-numeric and over-limit values still
return errors before queuing any input. Zero clicks emit no button events; 0–1 drag steps use 2.
`control::input_bounds_tests` covers defaults, rejection, unchanged pending input and valid
gestures; `keyboard_ui` verifies that rejected requests leave the UI usable. See the
[control protocol](../../docs/control-protocol.md).

## Transition drop previews

Dragging a video or audio transition over a compatible clip shows its actual time span, the
selected cut and an In/Out label. Shared cuts center the span; isolated edges use a one-sided
span. The preview uses the engine's read-only transition planner, including Timeline duration
preferences, and release dispatches `effects.apply` with the same edge. Locked tracks and
incompatible clip types show no valid transition preview. Ordinary effects retain their clip
outline. `timeline.transitionDropPreview` exposes the span and edge to automation.

`transition_drop_ui` covers both edges of short video/audio clips, hover without project edits,
the committed span and undo. Set `FILMCRAFT_UI_SNAPSHOT_DIR` to render screenshots with wgpu.

## Localisation

Edit > Language offers English, Japanese, Spanish, Brazilian Portuguese, Ukrainian, Simplified
Chinese, German, Russian, French, Indonesian, Korean and Italian (all but Ukrainian and Russian cover
the whole interface; those two cover the core menus). The language is stored in the engine's `general.interfaceLanguage` preference,
restored on startup, and also available in Settings > General.
Its default, System Language (`system`), follows the operating system: the first of the user's
preferred languages that the interface has (the host supplies them through
`HostHooks::system_languages`: `sys-locale` on the desktop, `navigator.languages` on the web),
otherwise English.
The `app.language.*` UI commands and `prefs.set` reach it through the control channel.
Japanese requires a craft-fonts build or a suitable installed font.

English source strings are lookup keys in `src/i18n/<code>.tsv`. `tl!` translates literals, `tlf!`
fills translated templates, and `i18n::t` translates names from registries. Placeholder values
(including user filenames containing braces) are inserted literally. Catalog translations are
original work using ordinary language, without proprietary localisation resources.

Spanish, Japanese, Simplified Chinese, French, Brazilian Portuguese and German cover menus, panels, dialogs, settings and registry labels. Searches accept both the
translated label and its English source, including Unicode capitals. Project content, command ids
and preference values retain their original values. Engine errors, CLI and MCP messages remain
English. Ukrainian and Russian currently cover the core menus; they fall back to English elsewhere.

A string a catalog lacks shows in English, so a missing translation never fails a test or a
build. `cargo xtask i18n-report` prints each language's missing strings (menus, `tl!` literals and
registry names) and its entries whose source the interface no longer has; `cargo xtask ci` prints
the same report in its log.

Verification: `cargo test -p filmcraft-ui-egui` checks catalog syntax, duplicate keys, placeholders
and UI behaviour in other languages (switching, search, font coverage); `cargo xtask ci` runs the
workspace gates. Visual checks use the control channel to switch language and capture the resulting
panels.

## Source playback

`source_playback.rs` auditions media independently of Program playback. It reuses MediaSource
decoding, output mapping, the device clock and the desktop play-ahead buffer. Only one monitor
owns the device at a time. Source frame jobs use the existing frame server and Source resolution.
The live project, undo stack and timeline playhead are unchanged. See [monitor documentation](../../docs/monitors.md)
for behavior, commands, limitations and regression tests. Source playback tests use synthetic
demo media and fake audio outputs; no third-party assets are introduced.

Source drag controls snapshot the selected span and dispatch `timeline.place` for video, audio,
or linked video/audio. Full-clip marks are implicit until set by the user. The engine owns edits,
range validation and undo; the UI owns the drag gesture. See `source_drag_ui` and the engine's
`source_placement_tests` for regression coverage.

Source range handles use transient gesture previews and the engine's integer-frame
`source_monitor::adjust_range`; release dispatches one mark edit. Monitor command routing
keeps Source navigation, markers and marked-range playback separate from Program.

## Pane layout controls

Dock transactions and pointer targets use `craft-ui::docking`; bounded split geometry and
keyboard-accessible resize handles use `craft-ui::layout`. FilmCraft adapts its existing saved
dock tree and panel identities to the shared model. Panel tabs or their header grip can move
between tab groups, split at an edge, reorder, or float when released with Cmd/Ctrl. Floating
panels move by their empty header and resize from the bottom-right corner. Timeline sequence
tabs retain their sequence-opening, closing and horizontal reorder behavior; the header grip
moves the Timeline panel. Workspace saves retain floating groups alongside the legacy layout
JSON, and workspaces without floating data still load. Automation IDs and workspace commands
remain the integration boundary.

Tools and dock tabs expose their actual egui widget IDs, paint keyboard focus, and support
Tab/Shift-Tab traversal and Space/Enter activation. Control-injected keys can reach focused
widgets in a background window. The optional `--control-input-only` native launch mode isolates
automation from native widget/menu input; `ui.inspect` reports native and effective focus
separately. Focus and input-ownership regressions cover document/playhead preservation.

Compact monitor layouts separate the current and duration timecodes from zoom, resolution and
settings. Source video/audio drag choices retain their existing placement behavior. Transport
buttons use `craft-ui::layout::fit_toolbar`; commands beyond the available width remain available
through More, including their selected state and Source/Program routing. A scrolling fallback
retains all commands if even More cannot fit. `monitor_geometry` checks the painted readouts,
control bounds, overflow actions and Source drag payloads across monitor widths and themes.

## Marker properties

Upstream #1435 (AV220). Double-click a marker in the Timeline ruler, the Source or Program mini
timeline or the Markers panel, or choose **Edit Marker…** in its menu, to open Edit Marker
(`panels::marker_properties`). It edits name, author, time and duration, notes, colour and type,
and for Web Link markers a URL with an explicit Open Link button. Done is one `markers.edit`
(one undo step); Cancel and Escape discard the draft; Previous and Next save valid changes and
open the neighbouring marker of the same owner. Timecodes take complete `HH:MM:SS:FF` fields and
Done stays disabled until they are valid; unedited fields keep imported sub-frame ticks. The
owner (a sequence, or a Source clip or subclip) is captured when the dialog opens; a marker
changed or removed by another command closes the draft rather than overwriting it.

Markers and clips share the sixteen label presets (the user's colours from Settings ▸ Labels);
Red, Orange, Cyan and Pink are aliases of Rose, Mango, Teal and Magenta. An exact `#RRGGBB`
colour overrides the preset. The **+** swatch opens the shared opaque sRGB editor
(`widgets::color_picker`: the macOS Colors panel through `HostHooks::pick_color`, else egui's
picker with a hex field); Add color saves the swatch with `colors.addCustom` and selects it. The
project keeps at most 64 swatches, named and edited in Project Colors (`panels::palette_manager`,
Markers panel ▸ Manage Colors…). Clip and Project-panel Label menus list the same swatches
(`panels::custom_colors`); Add and apply saves and applies one in a single `edit.label`. Bright
custom clip fills get dark text.

The Markers panel (`panels::markers_panel`) switches between Sequence and Source, searches name,
notes and author, filters preset and custom colours, and selects with Command/Ctrl-click,
Shift-click and Select all; bulk colour changes and deletion are one undo step each. Range
markers draw half a flag at each end in the Timeline and both monitors.

## Export caption notice

Before a video export, Export mode shows `export.captions.warning` when enabled caption tracks have
visible text in the selected range and neither burn-in, a caption sidecar nor captions embedded in
the video stream would keep it. The warning appears even while the Captions section is collapsed and
applies to both Export and Send to Queue. `export.captions.burn` (Burn Captions Into Video) turns
burn-in on, the live region then reads "Caption burning is enabled." (shown only when burning has
text to draw), and focus moves to Send to Queue. See
[docs/captions.md](../../docs/captions.md#burn-in); the tests are
`export_ui::export_offers_to_burn_captions_that_would_be_omitted` and
`export_ui::caption_notices_follow_the_text_that_export_keeps`.

## Export preview

Export includes a seek bar, sequence timecode / last selected frame, Play/Stop, previous/next
frame and start/end buttons. Space, Left/Right and Shift+I/Shift+O address the sequence while
Export is open, even if Source previously had focus (an explicit `monitor` parameter still picks
the monitor, and an agent's `engine.execute` keeps the engine command's own meaning). The
`export.preview.*` commands work in Export mode only. Dragging the seek bar pauses playback.
Playback uses the existing sequence audio clock, prefetch and preroll; cached pictures remain
visible while the next frame renders.

The seek bar and playback respect Entire Source, Source In/Out (inclusive Out), Work Area and
Custom. Playback stops on the last selected frame (or, in reverse, on the first); Play there
restarts at the range start. If a range change excludes the playing frame, playback stops at the
nearest new boundary, including during preroll. Playback and in-range seeks do not show cached
pictures outside the selected range; explicitly positioned paused-frame inspection is preserved.
Export does not loop even if Program looping is enabled; the Program preference is preserved.
Navigation changes the shared sequence playhead without altering clips, marks, export settings,
dirty state or undo history. Audio-only formats keep audition and navigation controls.
Entering Export finishes any active editing/recording transport. Preview playback never starts
mixer automation, multicamera recording or voice-over capture, including with a mixer strip in
Write mode. The details below the picture (with the Google Photos and YouTube uploads) scroll on
smaller windows, leaving the Export buttons accessible.

The picture previews sequence composition at reduced resolution with output dimensions/aspect
and Fit/Fill/Stretch framing. It does not simulate encoder compression, output frame-rate
conversion, export-only overlays, colour conversion or audio encoding/processing. It auditions
the sequence mix; the Export Audio checkbox does not mute audition. Rendered-frame monitoring
during an export job is separate and is not added here.

Automation: `export.preview.seek {frame: i64}`, `.toggle`, `.first`, `.last`, `.stepBack` and
`.stepForward` are UI commands (`ui.menu.invoke`); the seek widget is `export.preview.scrub`,
the readout is `export.preview.timecode`. Invalid seek arguments fail without changing state.
Unit and headless UI regressions cover range boundaries, hostile values, keyboard routing,
play/stop, stepping, pointer scrubbing, range changes while playing, and preservation of
project/export state.
