# Engine API that upstream's new UI calls: what AutoCut ported (AV405) and what waits for U3

Written 14 December 2026 for AV405 of [ui-upgrade-2026-12.md](ui-upgrade-2026-12.md). It lists every
engine-side item upstream's craft-framework UI (`crates/ui-egui/src` at `6e6812107`) calls that
AutoCut's crates (at `e99a7aaaf`) lack, and sorts each one:

- **(a) Ported now:** useful on its own (a fix, an engine capability an agent or the CLI can use, or a
  small alias, helper or data type with no behaviour change).
- **(b) Deferred to U3:** only makes sense with the new UI or the craft framework, needs craft-libs
  crates AutoCut doesn't have, is part of an upstream feature the user hasn't chosen, or would change
  what a user or agent sees today.
- **(c) Already present** under another name or path.

## How the list was made

1. Every `filmcraft_*` path in upstream's UI (direct and grouped `use`, about 560 paths in 15
   crates) went into one throwaway module inside `filmcraft-engine`, and `cargo check` named the 98
   that don't resolve. The associated items among them (`Type::item`, which `use` can't name) were
   checked by hand; all but the ones listed below exist.
2. Methods: names the UI calls with `.name(` that upstream's non-UI crates define and AutoCut's
   crates don't define anywhere (29 names; 4 are false hits: `as_ref`, `copies`, `directory`,
   `modified`).
3. Fields: names the UI reads with `.name` that upstream's non-UI crates declare `pub` and AutoCut's
   don't (32 names, 1 false hit: `duplicate` is a command-id string).
4. The introducing commit of each item is the oldest one `git log -S<name> 6e6812107 -- crates/<crate>`
   finds. Items older than `8a88f5472` were seen in earlier syncs; the last column says what those
   decided where it matters.

Steps 2 and 3 only catch names AutoCut lacks everywhere: a method that exists on another type, or a
changed signature (for example `PreviewStore::mix_layout`, which AutoCut extends with a
`MixStream`), shows up only when the UI is compiled against AutoCut's engine. The U2 spike's compile
is the exact inventory; this list is its first draft.

## The items

| Item | Upstream path @ sha | Group | Done, or why deferred |
|---|---|---|---|
| `commands::clip_mismatch`, `matchSequence` on `timeline.place`, `source.insert`, `source.overwrite` | engine `commands.rs` @ `83841fc74` | a | Ported. Agents and the CLI can now pass `matchSequence: true` so a first clip in an empty sequence gives it the clip's frame size, rate and pixel aspect in the same undo step. Off by default, so existing calls behave as before. The dialog that asks (Settings ▸ Timeline ▸ Show Clip Mismatch Warning) is UI and comes with U3; the setting stays listed as not wired. |
| `render::layer_matrix(project, seq, item, src, src_par, mt)` | render `lib.rs` @ `02bdac14d`, `65ce5cf03` | a | Ported, with both upstream tests. Since AV347 brought Auto Reframe's cover (`reframe_cover`), the render scales such a clip up, but AutoCut's mask outlines and transform handles (and the clicks on them) still place it with `motion_matrix` alone. The 12-13 sync skipped #5953 because "the fork has no reframe_cover", which AV347 changed. The UI half (`panels/masks.rs`, `panels/transform_handles.rs` calling `layer_matrix`) is a small AutoCut UI fix still to make. |
| `Session::next_job_id` | engine `lib.rs` @ `164dab97f` | a | Ported. Replaces nine copies of `max + 1` and `jobs.len() + 1` (cutout, scene detection, narration and every job made through it, export, Project Manager, proxies, masks, both preview renders). Ids stay the same (one past the highest); a job holding `u64::MAX` no longer overflows (a panic in debug builds), and previews no longer count jobs instead of reading their ids. |
| `clip_ops::is_attribute_effect` | engine `clip_ops/edit_menu.rs` @ `26bcdbb9d` | a (and c) | Was AutoCut's private `clip_ops::is_standard` with the same body; renamed and made public. Paste / Remove Attributes unchanged. |
| `narration::natural_voices_available` | engine `narration.rs` @ `a64b3d37d` | a | Ported; `tts.voices`' `package.available` now reads it (same value). |
| `media_watch::has_media_files` | engine `media_watch.rs` @ `60a9e3b8f` | a | Ported with its upstream test: a per-frame check that stops at the first file. AutoCut's UI could use it in place of listing every file (a UI change, not made here). |
| `interchange::EXTENSIONS` | engine `interchange.rs` @ `9f8138860` | a | Ported as AutoCut's seven extensions (no `prproj`: AutoCut has no `.prproj` import); `detect` reads it. Upstream's Media Browser listing of AAF and OMF files from the same commit changes what `mediaBrowser.list` returns, so it is (b). |
| `media_browser::format_size` | engine `media_browser.rs` @ `30788b294` | a | Was private in AutoCut; made public, with a test. |
| `project::graphic_design::{char_style_at, range_styles}` | project `graphic_design.rs` @ `e2d43a79a`, `7800a0467` | a | Ported with upstream's tests (and hostile bounds). Read-only helpers over AutoCut's existing `StyleRun`s. |
| `Param::text_ref_at` | project `keyframe.rs` @ `320cae243` | a | Ported on AutoCut's `Param::locate` (no indexing), with upstream's test and a check against `value_at`. |
| `text::picker_families` | text `fonts.rs` @ `05eae6e53` | a | Ported and re-exported at the crate root, as upstream. AutoCut's font menus could call it to list system fonts on first open (#3002; a UI change, not made here). |
| `voiceover::post_input_meter`, `AudioInput::take_peaks`, `AudioInput::device_channels` | engine `voiceover.rs` @ `27352dd36`, `246bd32f6` | a | Ported with upstream's test; both trait methods have defaults, so no input changes. The Mixer's input meter in AutoCut never moves while recording (nothing posts to `LiveMix::post_input_meter`). The rest of that fix is the cpal input measuring its peaks (`apps/filmcraft/src/audio_in.rs`) and the Mixer panel calling `post_input_meter` each frame: app and UI work still to do. |
| `JobKind`, `Job::kind`, `Job::new` | engine `lib.rs` @ `e5ddde533` | b | Adding a field changes every `Job { .. }` literal, including those in `crates/ui-egui/tests` that AV402 is moving, and upstream's `jobs` JSON gains `kind`. Port with U3, when the tests have moved. |
| `export::Progress::hold_eta` | export `lib.rs` @ `e5ddde533` | b | For the new UI's `ui.debug.job` capture holds only. |
| `previews::MixOutput` | engine `previews.rs` @ `dcce46796` | b | A refactor of `mix_layout`'s arguments. AutoCut's `mix_layout` also takes a `MixStream` (AutoCut's own), so upstream's call needs adapting in U3 anyway; porting it now only moves two calls in `ui-egui/src/lib.rs` that other lanes edit. |
| `Session::set_agent_settings`, `autosave::Integrations`, `Preferences::integrations`, `connect_agents` | engine `lib.rs`, `autosave.rs` @ `ac8cafcb0`, `4f91e5bae` | b | Upstream's agent link (Settings ▸ AI Integrations). Decision UI5. |
| `EngineError::UnsavedChanges` | engine `lib.rs` @ `0593de366` | b | Upstream refuses New/Open over unsaved changes without `force`; AutoCut answers `discardedChanges` instead (12-13 sync). Changes what agents see. |
| `dolby_vision::{BaseLayer, DolbyVisionSummary, CAPTION, showable}` | engine `dolby_vision.rs` @ `4ca0d4f3c` | b (refusal: c) | Re-exports craft-libs `craft_media::dolby_vision`. Refusing profile 5 is already in AutoCut (AV206). |
| `MediaPool::picture_key` | engine `media_pool.rs` @ `cd5e255e9` | b | Built on the media-pool generations (held, "ask"). |
| `project_panel::PROXY_WORDS`, `MediaClip::proxy_is_stale` | engine `project_panel.rs`, project `item.rs` @ `01e88f575` | b | Stale-proxy detection (held, "ask"; needs the generations). |
| `MediaClip::timecode_start` | project `item.rs` @ `243204c70` | b | Subclips reading rate and timecode from their media (held, "ask"). |
| `recent_projects::{RecentProject, recent_projects}`, `RecentProject::exists`, `Session::demo_open`, `Services::documents_dir`, prefs `hide_demo_project`, `new_project_folder` | engine `recent_projects.rs`, `lib.rs`, `settings/prefs.rs` @ `30788b294`, `f229fa4b6`, `d7c692a52`, `79f44efc4`, `b8fb62100` | b | Home page and New Project window (held, "ask"); new settings keys. |
| `media_browser::probe_background` | engine `media_browser.rs` @ `56ef6be10` | b | Probes on a worker thread so the Media Browser opens without freezing. Needs the panel to call it (a UI change); a candidate for a separate AutoCut fix. |
| `media_browser::{forget_probe, clear_probes}` | engine `media_browser.rs` @ `d6d1f2b47`, `8ed18e918` | b | OS-drag track preview (held, "ask") and the web host's exhausted probes. |
| `export_tools::single_frame_in_out` | engine `export_tools.rs` @ `cc57ebb95` | b | Part of a warning added to export results (a one-frame In/Out); changes command output. |
| `marker_color_commands::color_of` | engine `marker_color_commands.rs` @ `339d39df8` | b | One Add Marker command per colour (held, "ask"). |
| `project::find::markers::custom_colors` | project `find/markers.rs` @ `af7574595` | b | Project-wide marker search (held, "ask"). |
| `transcript_search::{Report, QueryError}`, `Report::into_report` and its fields | engine `transcript_search.rs` @ `7731c1c5e` | b | Search across all project transcripts (held, "ask"). |
| `transcript_export::Format` | engine `transcript_export.rs` @ `e97df0234` | b | Writes `.docx` through craft-docx (craft-libs). |
| `transcript::{find_model, model_ready, model_status, models_generation, model_leftovers, downloading, pinned_transcription}`, `speech_models::licences`, `covers`, `stated_by` | engine `transcript.rs`, `speech_models.rs` @ `c26620243`, `9304e1d86` | b | Speech-to-text on craft-asr; AutoCut keeps `crates/speech`. |
| `transcript::running_job`, `transcribe_jobs` | engine `transcript.rs` @ `2b493eb23` | b | Transcribing in the background (held, "ask"). |
| `stabilizer::{needs_analysis, running}` | engine `stabilizer.rs` @ `ce466220f` | b | Warp Stabilizer analysed in a saved, cancellable job (held, "ask"); AutoCut analyses at render time. |
| `rolls::RollLimits` | engine `rolls.rs` @ `1431dd22c` | b | The new Timeline's per-frame roll limits; AutoCut's timeline asks only while dragging. |
| `shortcuts::{DroppedKey, follow_twins_after_edit, panel_label}`, `Shortcuts::{keymap, editing_copy, end_preview, overrides_for_current, register_fixed, notify_changed, take_dropped_first}` | engine `shortcuts.rs` @ `86741b6ce`, `ec45242f1`, `540bc59de`, `bb9fc887c`, `a9c64942e`, `ceeb0b2c6`, `1268b7ebc`, `3564266f7` | b | On `craft::keymap` (craft-libs). |
| `LabelPrefs::is_shipped_name`, `save_label_preset`, label `message` | engine `settings/labels.rs` @ `b25e84e3c`, `c29c39db5` | b | Label-colour presets saved by name (held with the marker-colour series). |
| `appearance` `last_suite` | engine `settings/prefs.rs` @ `28c565d19` | b | The framework's appearance settings. |
| `presets::Presets::library_dir` | engine `presets.rs` @ `ba8d04a31` | b | The `.prfpset` preset library (deferred in the 11-08 sync). |
| `Session::placement_lanes` | engine `commands.rs` @ `698c15773` | b | The Timeline's drop preview; it must mirror `place_item`, so it goes with the Timeline re-home. |
| `render::render_sequence_rgba8` | render `lib.rs` @ `e009c0352` | b | A monitor fast path that reworks the render canvas; its gain needs the monitor (`ui-egui/src/frames.rs`) to call it. Worth a separate measured port. |
| `render::plan::DeviceCaps` (`NONE`), gpu stats `cpu_adjustments`, `gpu_adjustments` | render `plan.rs`, gpu @ `fc0e73e34` | b | Adjustment layers composited on the GPU: a render and GPU feature whose output needs checking on its own. |
| gpu stats `resident_layers` | gpu @ `5a38c3ab9` | b | Linux NVDEC resident frames. |
| `export::cqp_available`; settings `lookahead`, `spatial_aq`, `multipass` | export `registry.rs`, `settings.rs` @ `d8a36d49e`, `f8bd5465d` | b | NVENC rate control (Windows/Linux only; skipped 12-04). |
| `ExportSettings::effective_multiplexer` | export `settings.rs` @ `1f058b8c5` | b | Matroska export (held, "ask"). |
| `CharStyle::{strikethrough, stroke, stroke_type, stroke_width, stroke_color, stroke2*}` | project `graphic_design.rs` @ `f6e329bb6`, `f3f1afd16` | b | New per-character text styles: they change saved projects. |
| `project::{search_aliases, vtransition::COLOR_PRESETS_FOLDER_KEY, vtransition::effect_folder_label}`, settings `Field::unavailable` | project `effect.rs`, `vtransition.rs`, engine `settings` @ `41977bab4` | b | Upstream's app-wide panel renaming, deferred in the 11-11 sync (saved UI, automation and strings). |
| `export::{Report, DEFAULT_CRF, format_eta, hdr_available, presets::find_builtin}` | export | c | In `filmcraft_export`, which `filmcraft_engine::export` re-exports. |
| `project::{Track, ItemId, ClipId, BinId, TrackId, MediaRef::Generator}` | project | c | Present at the same paths. |
| `text::fonts::CRAFT_FONTS` | text `build.rs` | c | Generated by AutoCut's `crates/text/build.rs` too. |
| `gpu::{GpuCompositor, PreparedPlan, prepare_with}` | gpu | c | Present. |

## Small AutoCut UI follow-ups the ports make possible

None of these were made in AV405 (it leaves `crates/ui-egui` and the app alone). Under option C
they can wait for the re-home; under A they are worth doing by hand:
- **Overlays on Auto Reframe clips** (a bug since AV347): `panels/masks.rs` and
  `panels/transform_handles.rs` call `filmcraft_render::layer_matrix` where they place the clip's
  pixels (upstream `02bdac14d`, `65ce5cf03`). Done 14 December as AV349, with the Transform
  effect's box and the Comment tool's click (AutoCut's own) as well.
- **The Mixer's input meter while recording:** the cpal input measures `take_peaks`
  (`apps/filmcraft/src/audio_in.rs`), and the Mixer panel calls `voiceover::post_input_meter` each
  frame (upstream `27352dd36`). Done 14 December as AV352.
- **The Clip Mismatch Warning dialog:** ask on the first clip into an empty sequence and pass
  `matchSequence` (upstream `83841fc74`); then the setting can be listed as wired.
- **Font menus** call `filmcraft_text::picker_families` (upstream `05eae6e53`), and the per-frame
  growing-files check calls `media_watch::has_media_files` (upstream `60a9e3b8f`). The
  growing-files check was done 14 December as AV351 (a scan still lists the files on the
  interface thread when it starts, every few seconds; upstream lists them on the worker).

## Found while making the list

- **Mask numbers at `usize::MAX`.** `masks.add` and the object-mask namer take the highest
  `Mask (n)` / `Object (n)` number and add one without a check (`masks.rs`, `object_mask.rs`;
  upstream has the same line). A project whose mask is named `Mask (18446744073709551615)` panics a
  debug build there; release builds wrap to `Mask (0)`. Not changed here (outside AV405). Fixed
  14 December as AV350: past the top, a new mask takes the first free number.
