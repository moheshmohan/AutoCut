# Testing

```sh
cargo test --workspace                          # everything; oracle tests skip without ffmpeg
cargo test -p filmcraft-h264                    # one crate
cargo test --release -p filmcraft-hevc          # codec tests are much faster in release
cargo xtask ci                                  # all gates (fmt, clippy, tests, layers, assets, wasm)
cargo xtask ci --changed [--base REF]           # the gates for what changed since REF (default: upstream, else main)
cargo xtask fixtures                            # pre-generate the ffmpeg fixture matrix
FILMCRAFT_REQUIRE_ORACLES=1 cargo test --workspace   # CI: missing ffmpeg fails instead of skipping
```

**The full check without this computer (AutoCut fork).** `.github/workflows/autocut-gate.yml` runs the
steps of `cargo xtask ci` on GitHub's machines when `freeze-fix` or a `gate/**` branch is pushed to the
fork (or by hand from the Actions page): clippy on Linux and on macOS, then the tests in three parts
side by side. Tests that need ffmpeg, a GPU, Metal or VideoToolbox skip there, so those still need a
run on a Mac. A push cancels the run before it.

**Tests keep off the user's data.** A test binary (cargo builds them into its `deps` folder) has a
temporary data directory of its own (`autosave::test_data_dir`), so no test sees the models,
caches, sign-ins or settings downloaded into the real one — with the workspace's features the
AutoCut tests used to load the downloaded models, 14 GB a test, and were killed — or writes into
it. A measuring test that wants the downloaded models (the ignored `*_on_a_real_clip`, Object Mask
and Remove Object ones) is run with `FILMCRAFT_DATA_DIR` naming the real directory, for example
`FILMCRAFT_DATA_DIR="$HOME/Library/Application Support/FilmCraft"`.

**Tests keep off the machine's locks.** The same way, a test binary keeps its GPU and browser locks
([`filmcraft-locks`](../crates/locks/src/lib.rs)) in a temporary folder of its own, so a test that
takes the GPU for a fake job (the generation tests) neither waits on nor fails beside a real
narration or scene analysis holding the machine's lock. A test that really works the GPU takes the
machine's lock with `filmcraft_locks::acquire_machine` (the ACE-Step Metal comparison), and a
measuring run with `FILMCRAFT_DATA_DIR` set takes the machine's locks throughout, like the app.
`FILMCRAFT_LOCK_DIR` names the lock folder for everything, tests included. A CLI a test spawns is
not a test binary: it takes the machine's locks unless the test passes `FILMCRAFT_LOCK_DIR`.

**The UI tests are one binary.** `crates/ui-egui/tests/it/` links every UI test module into one
test executable, `it` (`main.rs` declares the modules, `support.rs` holds the harness, the frame
stepping and the control-channel round trip they share), instead of one executable per file:
about 20 GB less in a full gate's target folder, and one link. Run a module with
`cargo test -p filmcraft-ui-egui --test it timeline_trim_ui::`, one test with
`--test it timeline_trim_ui::<test> -- --exact`. Its modules run as threads of one process, so they
share its data directory, lock folder and process-wide statics: a test that changes process-wide
state other modules' tests would see stays a binary of its own beside `it/`, saying why at its top
(`robustness_ui.rs` injects frame-job panics process-wide; `play_ahead.rs` keeps wall-clock time).
A new UI test is a module in `it/`, its `Driver` implementing `support::Drive`.

## 1. Kinds of tests

| Kind | Where | Examples |
|---|---|---|
| Unit | `src/` `#[cfg(test)]` modules, `src/tests.rs` | CABAC engines, VLC tables (prefix-freeness, Kraft sums), colour matrices, frame cache |
| Property (`proptest`) | `time`, `bitstream`, `edit`, `isobmff/tests/roundtrip.rs`, `interchange/tests/*` | tick↔frame round trips for every rate, DF timecode, edit invariants (no overlaps, durations conserved), mux→demux round trips, interchange export→import |
| Synthetic streams | `h264/src/synth_tests.rs`, `hevc/src/synth_tests.rs` | hand-built bitstreams for features the reference encoders don't emit; expected output known exactly |
| Scripted UI | `crates/ui-egui/tests/it/scripted.rs` | headless app (egui_kittest) driven over the control channel: razor/undo, insert, apply effect, playback, click by automation id (§4) |
| Agent UI contract | `crates/ui-egui/tests/it/agent_contract.rs`, the tables of [agent-ui-contract.md](agent-ui-contract.md) | every `ui.*` method, `ui.set` key, `ui.inspect` field and automation id that MCP, the CLI, the docs and other crates rely on, checked in the state where each appears; the parity proof after a UI swap |
| Control channel | `apps/filmcraft/src/control_server.rs`, `crates/automation/src/bridge.rs`, `crates/ui-egui/src/control_dialogs.rs` | `auth` first frame and the per-line token, refused and mangled first frames, junk after sign-in; the bridge against an app with and without `auth`; `ui.dialog.set\|confirm\|cancel` |
| Monitor view / Graphics menu | `crates/ui-egui/tests/it/view_ui.rs`, `crates/engine/src/graphics_tests.rs` | View menu items and checkmarks, playback/paused resolution, channel / comparison / multi-camera / waveform display modes, magnification and Hand-tool panning, guides dragged from the rulers (move, lock, remove, Add Guide…, templates in the preferences), snapping a graphic to the frame centre and a guide; align to frame / as group / to selection, distribute (centres and gaps), arrange, select next/previous graphic and layer, reset parameters / duration, vertical text, New Layer from file (`FILMCRAFT_UI_SHOTS=<dir>` writes `view-*.png`) |
| Settings | `crates/engine/src/settings_tests.rs`, `crates/ui-egui/tests/it/settings_ui.rs` | schema keys and defaults, persistence in the data directory, v1 → v2 migration and repair of bad values, validation, per-category reset; each wired setting (still / transition durations, step many, label defaults and colours, media scaling, timebase, recent projects, media cache policy, output mapping, smart quotes, auto-transcribe); the dialog: every category from its command and Cmd+,, edits by automation id, OK / Cancel / Escape / Reset…, theme, label names in Edit ▸ Label, tooltips, frame cache (`FILMCRAFT_UI_SHOTS=<dir>` writes `settings-*.png`) |
| Scopes and panels (M8.9 / M12.6) | `crates/scopes/src/tests.rs`, `crates/engine/src/{scopes,panels}_tests.rs`, `crates/ui-egui/tests/it/panels_ui.rs` | scope maths on generated frames (flat colours → exact histogram bins, ramps → waveform row = code value, 75 % bars → parade levels and vectorscope target cells for BT.601/709/2020, HLS hue angles, YC chroma, Clamp Signal, decimation, NaN); `scopes.read` on a colour matte (exact bins, 78.43 %) and on Bars and Tone (the six targets); metadata edits (one undo step, read-only fields refused, saved in the project), the event log (failed / disabled commands, repeats, jobs started / finished / failed / cancelled); every panel from Window ▸, the scopes' wrench menu, presets, five-scope grid, typing into a Metadata field, Timecode rows and modes, Events filter / Clear All, Progress cancel, Reference Monitor park / gang / scopes (`FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` writes `panels-*.png`); `perf_scopes_at_1080p` (ignored) times each scope |
| Keyframe navigator and Effect Controls ruler | `crates/engine/src/tests.rs` (`add_keyframe_toggles_the_keyframe_at_the_playhead`), `crates/ui-egui/tests/it/keyframes_ui.rs`, `lane_tests` in `crates/ui-egui/src/panels/effect_controls.rs` | `effects.addKeyframe` adds a keyframe at the playhead or removes the one there (the value falls back to the remaining keyframes; undo, redo, parameters that name nothing); headless: the Properties diamond turns animation on, adds and removes the keyframe at the playhead (Scale 50 % → 100 % again), its ◀ ▶ arrows and Effect Controls' step between keyframes, Crop is applied before its first keyframe; a click on the Effect Controls time ruler and a drag of the playhead's handle move the playhead, and no playhead is drawn off the clip; ruler labels are sequence timecode, and clip times, frame rates and panel widths at their limits don't panic (`FILMCRAFT_UI_SHOTS=<dir>` writes `keyframes-*.png`) |
| Golden images | `crates/golden/tests/golden.rs` | CPU renders vs committed PNGs; GPU vs CPU on the same scenes (§3) |
| Slip Monitor | `crates/engine/src/slip_tests.rs`, `crates/ui-egui/tests/it/slip_monitor_ui.rs`, `trim_preview_tests` in `crates/ui-egui/src/panels/timeline.rs` | `timeline.slipPreview` = what `timeline.slip` commits for every delta (linked pair at unequal media limits #529, speed 200 %, reversed, 30 fps media in a 25 fps sequence), neighbours static, no project change or undo step, hostile params; headless: Y + drag shows the four ids at once, In/Out follow every pointer step and the pictures show those decoded frames, release commits what was shown (one undo step, undo/redo), Escape leaves the project untouched, a fast drag keeps ≤ 8 frame jobs queued; `slip_monitor_screenshots` and `perf_slip_monitor_4k_long_gop` (ignored) render the view and time 4K H.264 / HEVC |
| Engine / command | `crates/engine/src/tests.rs` | run commands on the demo project, assert the sequence, undo/redo, disabled cases |
| Render | `crates/render/src/tests.rs` | compositing, opacity, Motion, cross dissolve midpoint, ½-res vs full, GPU plan vs reference, audio mix, audio-effect continuity |
| Multi-camera / sync | `crates/audio-dsp/src/sync.rs`, `crates/engine/src/multicam_tests.rs`, `crates/ui-egui/tests/it/multicam_ui.rs` | audio offsets within one sample: Rust-generated multi-mic speech (gains −20…+10 dB, SNR 40/25/10/3 dB, zero-phase colouring, fractional delays, a 0 dB-SNR room with a −4 dB echo) and ffmpeg-made camera/recorder files (pink-noise bursts, independent noise; exact lags recovered); timecode (± hours) and marker sync within a frame; Merge Clips; timeline Synchronize keeps frame-aligned starts, leaves clips with no reliable audio match in place (refusing a sync that would cut one); multicam structure, angle render (PSNR vs the camera), Switch Audio mix = the angle's track, live switching from a simulated playback clock (cuts, healing, one undo step), Ctrl+N cuts, flatten (frames identical), save/load; 20 angles: paging (auto / 2×2 / 3×3), page-relative keys, absolute cameras beyond 16, a page decoding only its angles at the cell scale (recording source), Auto-Adjust scale, Selection Top Down; headless: page arrows, angle 17–20 cells, grid-only view, Edit Cameras thumbnails; `perf_grid_of_four_1080p_angles` (ignored) prints the grid cost |
| Project panel and Media Browser (M12.7) | `crates/engine/src/{project_panel,media_browser}_tests.rs`, `crates/ui-egui/tests/it/project_panel_ui.rs` | view settings and their preference round trip; Metadata Display columns (custom fields, Freeform keys hidden), numeric vs text sorting, view presets (save / save as / restore / rename / delete, ten slots, persisted in `preferences.json`); Freeform moves keeping offsets, snapping, Align to Grid, Clip Size, stacks, arrangements, Reset (each one undo step, saved in the project); bin rename / nesting; the Media Browser against a fake filesystem (folders first, hidden and unsupported files left out, file-type filter, back / forward / up, recent directories, Favorites, import of a selection or a folder, Open in Source Monitor, ingest, probe columns). Headless: List view (sort by header, drag a column wider, inline rename), Icon view (hover scrub + I / O set the clip's In / Out, Shift+] / [), Freeform (drag a card, stack from the card menu, options dialog), panel menu, Metadata Display dialog, view presets, bins in place / tab / window, footer buttons, Media Browser navigation, Favorites, import, Shift+O, Edit Columns…, thumbnails, drag to the Timeline (`FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` writes `project-*.png`, `media-browser-*.png`) |
| Menu long tail (M3.11) | `crates/render/src/scene.rs`, `crates/engine/src/{scene_detect,sequence_extras,project_tools}_tests.rs`, `crates/interchange/src/ale.rs`, `crates/project/src/find.rs`, `crates/ui-egui/tests/it/menus_ui.rs` | Scene Edit Detection on synthetic frames (hard cuts vs pans, flashes, sensitivity) and on generated movies with known cut points (our own ProRes render of demo scenes; an ffmpeg-made H.264 concat of testsrc2 / SMPTE bars / Mandelbrot): cuts with linked audio, clip markers, subclips, one undo step, background job and cancel; Normalize Mix Track to a target peak; Simplify Sequence; Find / Find Next and search bins; Automate to Sequence (overlap, transitions, insert, unnumbered markers); ALE round trip; Project Settings and scratch disks; menu order and shortcuts against Premiere's; the dialogs by automation id |
| Mixer | `crates/render/src/mixer_tests.rs`, `crates/engine/src/mixer_tests.rs` | sample-exact fader gain and pan laws, automation at block boundaries (bit-identical however requests are cut), solo/mute/solo-safe, sends and submix routing, latency-compensation alignment, render-vs-playback identity, Touch ramp-back, recorder modes (Latch/Touch/Write), thinning, Audio Gain, transition curves; `perf_24_tracks_3_effects_realtime_factor` prints the realtime factor |
| 5.1 / multichannel | `crates/audio-dsp/src/channels.rs`, `crates/render/src/mixer_tests.rs`, `crates/export/src/surround_tests.rs`, `crates/engine/src/mixer_tests.rs`, `crates/ui-egui/tests/it/audio51_ui.rs` | BS.775 downmix / upmix coefficients exact, mixdown types; 5.1 panner point gains equal-power (Σg² = 1 over a 21×21 grid × 3 centre settings), speaker positions exact, 5.1 through the default puck bit-exact identity; graph: stereo/mono tracks into a 5.1 Mix (L/R, C, rear right, room centre −6 dB each, LFE = mean), 5.1 track through a 5.1 Mix and folded into stereo, a 5.1 submix, `pan51` automation block-invariant, six-channel meters; export: 6-ch WAV (`WAVE_FORMAT_EXTENSIBLE`, mask 0x3F) and ProRes MOV (6 × 24-bit PCM) decoded by ffmpeg **sample-exact**, ffprobe `channels` 6 / `channel_layout` 5.1; AAC 5.1 in MP4: every decoded channel's own tone ≥ 30 dB above the others' (no swapped channels), stereo export of a 5.1 Mix = BS.775 within 2·10⁻⁶; `sequence.settings {mix}`, `file.newSequence {mix, trackType}`, panner lanes, Write pass records the puck; UI: puck drag (one undo step), Center / LFE, six meter bars |
| Audio Clip Mixer automation, Track Mixer view | `crates/engine/src/mixer_tests.rs`, `crates/ui-egui/tests/it/audio51_ui.rs` | Touch: a 201-point fader ramp thins to ≤ 6 clip keyframes, values within 0.1 dB, live override while held, values outside the gesture unchanged, one undo step; Latch holds until stop; Write records volume and pan from the start; a gesture across two clips writes both; Read commits once without a pass; UI: Clip Mixer mode dropdown, a recorded fader drag writes clip keyframes; Show/Hide Tracks, Meter Input(s) Only, transport record button |
| Voice-over | `crates/engine/src/voiceover_tests.rs`, `crates/ui-egui/tests/it/voiceover_ui.rs`, `crates/ui-egui/tests/it/input_meter_ui.rs`, `apps/filmcraft/src/audio_in.rs` | synthetic click train lands in `mix_sequence` exactly at R + k·period (pre-roll dropped, exact sample count), punch-in between In/Out (ramp source, every sample checked), one undo step + undo/redo, take numbering, record-arm/targeting track choice, sync/discard/zero-length/locked cases, cue times; UI: right-click Mic → Voice-Over Record Settings dialog (edits persist on OK, Cancel discards), the Mic button starts and stops a take on its track with pre-roll and overlay, and records past the end of the timeline (also `voiceover_playback_tests` in `crates/ui-egui/src/lib.rs`); the Mixer's input meter follows the input while recording (peaks taken once a frame, only then), and the device input measures only the frames new since its last look |
| Text to Speech | `crates/tts/src/**/*.rs` (Kokoro tests need `FILMCRAFT_KOKORO_DIR`), `crates/tts-text`, `crates/engine/src/narration_tests.rs`, `crates/ui-egui/tests/it/tts_ui.rs` | built-in voices: determinism, finite samples, exact-silence pause markers, pace scales length, measured pitch per voice and per semitone, hostile scripts; engine: narration placed at the playhead with clip length = speech (sample-exact), never overwrites (busy tracks → next free track → new track), occupied/locked/unknown track refused with no change, edit keeps start/length/speed (longer speech: whole speech in the file; shorter: file padded with exact zeros), edits write beside the previous file, undo/redo restore the project exactly, enabled only with a narration clip (or `clip`), 16 hostile parameter sets refused without change, preview changes nothing, save/reload keeps narrations, the narration is audible in `mix_sequence`; UI: type + Add pause + Add to timeline, the new clip is selected and loaded, clicking the clip on the timeline loads its script, Save edits it in place as one undo step, Advanced twirl, panel opens beside Properties; natural voices: 50-sentence Whisper-base WER 2.1–3.6 % for all 9 voices (crate README), loaders fuzzed with hostile files, `tts.render` cache; the disk narration cache (`crates/tts/src/cache.rs`, `narration_tests.rs`): a later session synthesizes nothing (no job, bit-exact samples), other pace/voice/pitch/script miss, damaged entries removed and re-synthesized, LRU eviction at the cap, an unwritable cache never fails a narration, a re-made cloned voice gets a new identity; download refused without the feature |
| Malayalam narration check | `crates/tts/src/heard.rs`, `crates/tts/src/clone.rs` (feature `indicf5`), `crates/engine/src/narration.rs`, `crates/autocut/src/showcase.rs`, `crates/speech/tests/whisper_model.rs`, `crates/tts/examples/ml_lab.rs` | the normaliser (chillus and consonant + virama, two-part vowels, ZWJ/ZWNJ, punctuation, spaces), the character error rate and the sentence-start rate (a mumbled first word, speech in front of a sentence, a late change that leaves the start alone), the signal scan (empty, invalid, silent, a dropout, a burst at the start, clipping), long readings heard in pieces cut at pauses, the retake policy with a fake recogniser (stops at the first clear reading, keeps the best, reports every try with its seed, a failing recogniser or reading is an error, hostile policies refused), seeds never collide between utterances, attempts and takes, retakes read more carefully, the reference's Malayalam words reach IndicF5 intact (regression: they lost every virama), the engine's check strict by default / off / hostile, checked readings keyed apart with their reports, the showcase's line reports (clear, unclear, skipped once, off, hostile reports), the panel's status. Live: the Malayalam model's plain-text decoding equals Hugging Face transformers token for token on six clips (`WHISPER_ORACLE`, `crates/speech/tools/whisper_oracle.py` in a venv); the measurements behind the defaults: `ml_lab` (`crates/tts/README.md`) |
| Cloned voices | `crates/tts/src/clone.rs`, `crates/tts/src/openvoice/` (live round trip needs `FILMCRAFT_OPENVOICE_DIR`), `crates/tts/src/voxcpm/` (feature `voxcpm`; live tests need `FILMCRAFT_VOXCPM_DIR`), `crates/tts/src/wav.rs`, `crates/engine/src/voice_clone.rs`, `crates/ui-egui/tests/it/tts_ui.rs` | profiles (version 1 OpenVoice, version 2 VoxCPM) validate and round-trip, version 1 files written before VoxCPM still load, consent required, a profile under another voice's file name is refused, the voice sample is the densest 10–25 s between pauses (loudness −20 LUFS ± 1.5, long pauses shortened), gender from pitch (octave errors avoided), hostile parameters refused (engine, model, mode, cfg, steps, transcript); VoxCPM: config, tokenizer (BPE merges by rank, byte fallback, CJK split), safetensors (every truncation and byte flip, doctored headers, NaN) and WAV readers fuzzed; grouped attention and the Metal fused kernel against plain loops; KV-cache stepping equals a full causal pass; rope; sway schedule; windowed AudioVAE runs equal one pass and stay causal (V1 and V2); a tiny random V1/V2 model speaks deterministically with and without a prompt, caps runaway utterances and refuses texts past its context; prompt layouts (reference, continuation, both); natural voices speak scripts with pauses and pace; UI: engine and model choice, download confirmation with size, source and licence. Live (`FILMCRAFT_VOXCPM_DIR=<release>`): token ids equal the Hugging Face tokenizer's; **the PyTorch reference run as an oracle with the same noise** (`VOXCPM_ORACLE`, written by a script that runs the Apache-2.0 reference on the CPU in f32): the first patches agree to 1e-4 (VoxCPM1.5 zero-shot and continuation, VoxCPM2 reference + continuation), later ones drift where the scalar quantizer rounds a borderline value; per-part timings (`live_voxcpm_parts`); end to end in the engine (`live_natural_clone_is_intelligible_and_similar`, with `FILMCRAFT_WHISPER_DIR`, optionally `FILMCRAFT_VOXCPM_PROMPT`/`_PROMPT_TEXT` and `FILMCRAFT_OPENVOICE_DIR`): zero-shot and cloned speech heard by Whisper at ≤ 20 % WER, the clone's tone colour ≥ 0.6 from the speaker's. Quality: `cargo run --release -p filmcraft-engine --features neural-voices,whisper --example clone_eval` (in a scratch `FILMCRAFT_DATA_DIR`) clones from a real recording through the commands and reports similarity to held-out speech, Whisper WER and real-time factor (`crates/tts/README.md`); `examples/voxcpm_say.rs` and `examples/voice_similarity.rs` for single runs |
| Generated audio | `crates/audio-dsp/src/synth.rs`, `crates/engine/src/audio_generate_tests.rs`, `crates/ui-egui/tests/it/generate_audio_ui.rs` | every kind finite and in range, seed-reproducible, music at -20 LUFS; placed without overwriting as one undo step, files in `Generated Audio` beside the project; the panel's Add at playhead |
| SoundFont instruments | `crates/soundfont/src/` (tests, `bank.rs`), `crates/engine/src/soundfonts_tests.rs`, `crates/ui-egui/tests/it/generate_audio_ui.rs` (find music by feel), `crates/automation/tests/music_mcp.rs`, `apps/filmcraft-cli/tests/music.rs` | a tiny SoundFont made in code (never a download): every truncation, 6000 multi-bit flips, every 16/32-bit field set to extremes — the check refuses or the font loads, rustysynth never panics on a checked file; an odd sample chunk (rustysynth's unsound cast) refused; a font that fails inside rustysynth while playing silences the part and the track falls back to the oscillators; no matching preset or < 16 kHz plays bit-identically on the oscillators; the same seed gives the same plan, beats, chords and length with and without a font, stems sum to the mix, renders repeat exactly; level matching within 0.5 LU; engine: a user's `.sf2` chosen and kept in Preferences, unusable ones refused (choice unchanged), GeneralUser GS listed with its licence and never downloaded without `consent`, `music.preview` rendered then placed sample-for-sample by `audio.generate`, hostile preview params refused before any job; UI: mood / genre / styles / stems / instruments widgets, a user's font chosen in the panel, Preview, Regenerate, Add at playhead, the consent box cancelled; MCP: preview as a long call and again with no job. Listening: `cargo run --release -p filmcraft-soundfont --example render_samples -- <font.sf2> <dir>` |
| Neural music | `crates/acestep/src/` (feature `model`; live tests need `FILMCRAFT_ACESTEP_DIR`, `ACESTEP_ORACLE`), `crates/engine/src/music_neural.rs` | requests checked (prompt, 5–240 s, seed, tempo, key, metre, shift; hostile numbers and control tokens), catalogue pins (revision, SHA-256, flat names, open licences); configs checked against the architecture with caps; safetensors (every byte flip and truncation, doctored headers, NaN/Inf, table rows), the silence latent (released pickle byte for byte, flips, byte order) and the tokenizer (Qwen2 pre-tokenizer, merges, specials, template, truncation, NFC, other configurations refused) never panic; attention (every mask, chunked, Metal) against plain loops; rotary; patch and VAE convolutions against their definitions; windowed VAE equals one pass; tiny random encoder, DiT and package generate deterministically, cancel at every stage, refuse damaged packages; engine: hostile `music.generateNeural` params refused before any job, missing model explained with size/source/licence, download needs `consent`, a finished job lands as one undo step with seed and model in the item's metadata. Live: **the official reference run as an oracle** (`crates/acestep/tools/oracle.py`, CPU f32, same noise): identical tokens; text encoder 3e-6, conditions ≤ 1.5e-6, each velocity pass ≤ 5e-4, latents after 8 steps ≤ 8e-4, VAE 1e-5 (relative), on the CPU and on Metal (`ACESTEP_ORACLE_DEVICE=metal`); `examples/acestep_generate.rs` for clips, timings and real-time factor |
| Elements library | `crates/audio-dsp/src/sfx.rs`, `crates/project/src/elements.rs`, `crates/engine/src/elements_tests.rs`, `crates/ui-egui/tests/it/elements_ui.rs`, `apps/filmcraft-cli/tests/elements.rs` | every sound finite, deterministic and seed-dependent (swooshes rise/fall and pan their way, clicks and pops short, booms low); stickers and text presets valid templates that round-trip, text presets animated with protected intros; list by kind/query; insert as one undo step (sounds reuse their file and item, never overwrite another file; graphics take a track, a duration and property values); 29 hostile parameter sets refused without change; the bundled sticker SVGs equal the export of the vectors (`FILMCRAFT_BLESS=1` rewrites them) and every bundled file has a sidecar and an `ATTRIBUTION.md` row; Effects ▸ Elements search and Insert at Playhead; `exec` and MCP `command_run` |
| Showcase | `crates/autocut/src/showcase.rs`, `crates/autocut/tests/showcase_build.rs` | grouping counts a robot once per event, shot windows where it is in view, frame-exact joins (no overlap or gap), narration never overlaps, short footage slowed, the mix (dialogue, ambience ducking, limiter), YouTube chapter rules, batched script with template fallback |
| Remix | `crates/audio-dsp/src/remix.rs`, `crates/render/src/remix.rs`, `crates/engine/src/remix_tests.rs`, `crates/ui-egui/tests/it/remix_ui.rs` | generated rhythmic music (Rust-synthesised drums, bass, chord sections at 90–128 BPM, 22.05/44.1/48 kHz): tempo within 0.3 BPM, every beat within 10 ms (measured ≤ 8.9 ms); remix targets from 0.4× to 2.2× the source within one beat (measured ≤ 12 ms at default sliders), every cut on a detected beat, intro and outro kept, pieces ≥ 4 beats, deterministic; silence, tone and noise refused; rendering independent of request cuts, source-exact outside the 20 ms equal-power crossfades, no clicks; the engine's mix equals the source pieces (< 1e-5); undo, redo and revert exact; overlaps refused; Remix Properties dialog and Remix tool drag driven by automation id |
| Oracle | `crates/*/tests/*oracle*.rs`, `conformance.rs` | compare with ffmpeg/ffprobe (§2) |
| Robustness / fuzz | `*/tests/robustness.rs`, `*/tests/fuzz.rs` | seeded mutation and truncation of real and synthetic files; nothing may panic |
| Program monitor while dragging | `crates/ui-egui/tests/it/perf_ui.rs` | headless: a parameter changed on every UI pass (a value dragged in Effect Controls or Properties) and a backward scrub leave the Program monitor's picture at most one step behind (it shows the frame asked for the pass before while the frame due renders; it used to freeze until the mouse rested); a frame still rendering is kept when the same frame is asked for at a newer revision, so frames slower than a refresh (CPU effects) are shown too; `perf.stats` reports the picture's frame and revision against the playhead and the project |
| Trim Monitor pictures at a cut inside one take | `crates/ui-egui/tests/it/trim_monitor_frames_ui.rs`, `frames::tests` in `crates/ui-egui/src/frames.rs` | each picture asks for frames in its own frame-server view (`FrameServer::request_in_view`), so the outgoing and incoming frames of one media item at one size no longer cancel each other's decode; `the_other_pictures_running_decode_survives_a_request` pins it through the real request path with a decode held running (deterministic), and `a_decode_both_pictures_wait_for_survives_either_moving_on` keeps a frame both pictures asked for from being cancelled when one of them moves on, and `a_running_prefetch_a_picture_asks_for_survives_stopping_playback` keeps a frame playback was prefetching when a picture asks for it and playback stops; headless: both pictures arrive after the edit point is selected with no job cancelled or dropped, and follow a roll; ignored `perf_trim_monitor_4k_through_edit` prints settle times and started / given-up jobs for 4K H.264/HEVC (needs ffmpeg) |
| Performance | `*/tests/perf.rs` (`#[ignore]`) | §5 |

Commit `*.proptest-regressions` files so failing cases are re-run.

### Live checks on a real machine

Tests that need this machine's models, sign-ins or browser are opt-in (an environment variable
each, so `cargo test` stays offline). `cargo xtask live` runs them in one go and writes
`<target>/live/<time>/report.json`, each stage's output in `logs/`, and everything it makes
(projects, the export) beside them, never in `~/Movies`:

| Stage | Checks | Needs |
|---|---|---|
| `models` | prompt classifier, frame describer (`AUTOCUT_LIVE`) | Ollama + the AutoCut models |
| `screen` | the screen agent's grounding finds a drawn button (`AUTOCUT_SCREEN_LIVE`) | Ollama `qwen2.5vl:7b` |
| `whisper` | AutoCut removes the silences of natural speech (`AUTOCUT_WHISPER_LIVE`) | the Whisper model, macOS `say` |
| `voice` | a new line in a cloned voice (`--voice`, else the first natural clone) heard back by Whisper, ≥ 50 % of its words | a VoxCPM clone; takes the GPU lock |
| `analysis` | a clip (`--clip`, else one the analysis cache knows shows a robot) analysed twice, the second from the cache | Ollama |
| `showcase` | a short narrated showcase of that clip exported; its QA must report no errors | the above |
| `keychain` (`--google`) | a throwaway sign-in saved in, moved into (from a `tokens.json`) and removed from the macOS Keychain (`FILMCRAFT_LIVE_KEYCHAIN`) | a Mac with an unlocked login keychain |
| `album`, `upload` (`--google`) | the "FilmCraft live check" album made or found, the showcase uploaded into it | `photos auth --albums` |
| `picker` (`--picker`) | the picker agent's two searches in one session, then `photos tidy` | Chrome, Screen Recording; takes the browser lock — hands off the mouse |
| `youtube` (`--youtube`) | a channel connected (`youtube auth --default` opens the browser when none is: pick the channel in Google's account chooser), then a 5 s clip of the demo project uploaded **private** to the default channel, subscribers not notified | the OAuth client file, the YouTube Data API v3 enabled in its project; one upload of the day's 100 |
| `instagram` (`--instagram`) | the connected account and Instagram's count of its posts (`instagram limits`), then a 4 s 9:16 clip of the demo project uploaded to a Reel container and processed (`instagram publish --upload-only`): whether direct upload works for the app on Instagram Login. With `--instagram-publish` it is published as a Reel (delete it afterwards) | an account connected (`instagram token`, or `instagram setup` + `instagram auth`); one of the day's 400 containers (and of the 100 posts with `--instagram-publish`) |

`--only voice,showcase` runs some. Run it before trusting a build with a real video, and after
merging work on models, narration, analysis, Google Photos or YouTube. The YouTube adapter's
offline tests (`cargo test -p filmcraft-youtube`) run against a mock Google on `127.0.0.1`.
The Instagram stage (`--instagram`) never signs in and publishes nothing unless
`--instagram-publish` is given too; its offline tests (`cargo test -p filmcraft-instagram`) run
against a mock Instagram on `127.0.0.1`.

### Two builds of the models compared (a candle upgrade)

`crates/tts/tools/candle_smoke.py` runs every model on candle on one fixed input each, under the
GPU lock: Whisper and ECAPA (`smoke_speech`), Kokoro, VoxCPM, IndicF5 heard back by the strict
check, BigVGAN, IndicXlit and OpenVoice (`smoke_tts`), TransNetV2, SigLIP 2, the CLIP aesthetic
head and Qwen3-VL (`smoke_scenes`), MobileSAM, the detectors, Depth Anything, Real-ESRGAN, RIFE,
MI-GAN and AuraFace on the GPU and the CPU (`smoke_vision`), and ACE-Step (`acestep_generate`).
Build the examples once per side into a target folder of its own, `run` each, then `compare`
them: samples, maps and masks differ by how much, transcripts, cuts and answers whether at all,
and the times side by side (its docstring has the commands).

### Taste memory eval (`filmcraft-cli eval`)

`filmcraft-cli eval [--briefs eval/briefs] [--out target/eval] [--modes guided,plain] [--only NAME]
[--no-export] [--no-judge] [--judge-model NAME]` runs the fixed briefs in [`eval/briefs/`](../eval/briefs) — each a
pipeline (`direct` or `quick`), its options, a length and the procedural demo scenes to make as
its footage (code-drawn, small; never the user's media, nothing committed) — headless, twice:
with the taste-memory guidance (`guidance: true`: a fresh taste history for the run, open choices
dealt by `autocut.deal`, every video's fingerprint recorded) and without it (each pipeline's own
defaults). Each video is scored by `sequence.checkMotion` (PX1), `delivery.preflight` (its checks
by tier, and whether it would block) and `autocut.fingerprint` (how many of the six axes repeat
between consecutive briefs, how many pairs share four or more, how many values each axis takes),
and — when Ollama on this machine has the vision model (`--judge-model`, else `AUTOCUT_VLM_MODEL`'s) — a judge's 1–5
score of each export's frame sheet; without one the judge is skipped and the report says why
(never a cloud call). `target/eval/<when>/report.json` and `summary.md` compare the two runs and
the previous report, beside the exports, sheets and each run's data directory.

It builds and exports every brief twice (a few minutes), so it is not part of `cargo xtask ci`.
Run it when a pipeline's choices change — Direct, Quick Short, the showcase, or the taste, deal and
fingerprint code — and compare with the previous run. It is a CLI subcommand rather than an xtask
because it needs the engine and AutoCut, which the CLI already links and xtask must not (xtask
builds before every gate).

### 32-bit parser regressions

The `hostile_lengths` unit tests in `bitstream`, `vp9` and `av1` cover #2801: NAL and superframe
offset overflow, tile-size increment overflow and truncating an OBU's LEB128 size to `usize`.
They also check valid payloads, truncated inputs and bit mutations. The NAL splitter rejects
prefix widths outside 1–4 bytes with `BitError::InvalidNalLengthSize`, including zero (which
would otherwise make no progress). These tests need no external media or ffmpeg.

A native 64-bit run does not reproduce the original overflows. Run the tests on
`wasm32-wasip1` with a WASI runner as well as natively; `cargo xtask wasm` only checks compilation
for the browser target. For example, with Node.js supporting the `node:wasi` preview1 API:

```sh
rustup target add wasm32-wasip1
cat > /tmp/filmcraft-wasi-runner.cjs <<'EOF'
const { WASI } = require('node:wasi');
const fs = require('node:fs');
(async () => {
  const args = process.argv.slice(2);
  const wasi = new WASI({ version: 'preview1', args, env: process.env });
  const module = await WebAssembly.compile(fs.readFileSync(args[0]));
  const instance = await WebAssembly.instantiate(module, { wasi_snapshot_preview1: wasi.wasiImport });
  wasi.start(instance);
})().catch(error => { console.error(error); process.exitCode = 1; });
EOF
export CARGO_TARGET_WASM32_WASIP1_RUNNER="node /tmp/filmcraft-wasi-runner.cjs"
cargo test -p filmcraft-bitstream -p filmcraft-vp9 -p filmcraft-av1 --lib \
  --no-default-features --target wasm32-wasip1 hostile_lengths -- --test-threads=1
# Repeat with --release: wrapping arithmetic is also dangerous without overflow checks.
```

The WASI build disables proptest's subprocess-based fork/timeout features; native builds retain
them. The tests wrap parser calls in `catch_unwind`; on WASI an aborting panic still fails the
test process, so a trapped regression cannot count as a pass.

## 2. ffmpeg oracle tests

ffmpeg and ffprobe are **external processes** used to generate fixtures and to check results. They
are never linked or shipped ([AGENTS.md](../AGENTS.md) §2).

- The tools are found by `filmcraft-testkit` (a dev-dependency-only crate, `crates/testkit`), in
  this order: `FILMCRAFT_FFMPEG` / `FILMCRAFT_FFPROBE` (explicit paths; a wrong path is an error),
  then every directory on `PATH` (`ffmpeg` and `ffmpeg.exe`), then well-known install directories
  (`/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin`, `C:\ffmpeg\bin`, …).
- If a tool is missing the test prints `SKIPPED (<test>): ffmpeg not found …` and passes. Set
  **`FILMCRAFT_REQUIRE_ORACLES=1`** (CI) to make every such skip a failure. In new tests use
  `let ff = filmcraft_testkit::require_ffmpeg!();` (also `require_ffprobe!`, `require_oracles!`).
- Some oracles need a recent ffmpeg: the APV tests (`crates/apv/tests/oracle.rs`) skip when
  `ffmpeg -formats` does not list `apv` (ffmpeg ≥ 8.0), naming the detected version.
- Fixtures are generated on first use into `<workspace>/target/fixtures/<crate>/`
  (`filmcraft_testkit::fixtures_dir`; independent of `CARGO_TARGET_DIR`, so agents with private
  target dirs share them; `FILMCRAFT_FIXTURES_DIR` overrides the root) and reused afterwards.
  Generators write to a per-process/thread temporary name (`testkit::temp_path`) and rename it into
  place, so concurrent tests never see half-written files. Delete the directory to regenerate.
  Never commit media.
- Every crate's `tests/common/mod.rs` delegates discovery and fixture paths to testkit, except
  `crates/codecs/src/tests.rs`, which still has its own lookup (the crate was being edited
  concurrently; migrate it when convenient).
- `cargo xtask fixtures [crate…]` pre-generates the whole fixture matrix up front (useful before a
  parallel test run or on a fresh machine). It runs each crate's ignored `generate_fixtures` test —
  the same generators the oracle tests call — for `h264`, `hevc`, `isobmff`, `matroska`, `dnx`,
  `prores`, `mpeg2v`, `ac3` and `codecs` (MXF, Ogg and MPEG TS / PS), and prints one `made` / `cached` / `skipped` line per fixture plus a summary. The
  `aac`, `opus` and `h264enc` oracles generate small per-test signals on demand and are not part of
  the matrix.
- Fixture sources are synthetic: `testsrc2`, `mandelbrot`, SMPTE bars, noise and fades, sine tones.
  H.264 and HEVC fixtures need ffmpeg built with libx264 and libx265. VideoToolbox fixtures are
  generated only on macOS. The Media Foundation parity tests (`crates/platform/tests/media_foundation.rs`,
  Windows only) make their 640x360, 1080p and 2160p H.264 / HEVC / Main 10 fixtures with ffmpeg and skip
  without a Direct3D 11 video device or the HEVC / VP9 / AV1 codec extensions of the Microsoft Store. The VP9 and
  AV1 fixtures (libvpx-vp9, libaom-av1; 360p, 1080p, 2160p, hidden alt-ref frames, two GOPs) need an ffmpeg with those encoders.

The NVENC tests (`crates/platform/tests/nvenc.rs` and `nvenc_export.rs` for H.264, `nvenc_rgba_input.rs` for
the GPU's RGB → 4:2:0 conversion, `nvenc_hevc.rs`,
`nvenc_hevc_export.rs`, `nvenc_hevc_probe.rs` and `nvenc_hevc_warm.rs` for H.265, `nvenc_hevc_main10.rs` and
`nvenc_hevc_hdr_export.rs` for Main 10 HDR; Windows only) skip, printing `SKIPPED`, without an NVIDIA GPU
with NVENC (H.265: when the HEVC probe says there is no HEVC encoder; Main 10: when the Main 10 probe says
there is no 10-bit encoder; on a machine that has one, a configuration NVENC refuses fails the test). The FFI layout tests in
`crates/platform/src/nvenc/abi_tests.rs` were generated from a C program built with MSVC
(`cl` after `vcvars64.bat`) against NVIDIA's MIT-licensed `nvEncodeAPI.h` (12.1); the header and the
program are not in the repository. To regenerate them, put the header in a scratch directory and
write a program that prints, for every type, field, constant and GUID of `src/nvenc/ffi.rs` that the
asserts name (H.264, HEVC and the HEVC picture parameters with their SEI payload array), `sizeof` / `alignof` / `offsetof`, the enum and macro values cast to
64-bit integers and the GUIDs as 128-bit hex; for the bit-fields of the `flags` words, which
`offsetof` cannot take, zero a structure, set that one field to its maximum and print the 32-bit word.
Compare the numbers with the asserts (a difference is drift, which must be understood before
anything is "fixed" to match) and add asserts for anything new.

### Pass criteria per codec

| Crate | Oracle check | Criterion |
|---|---|---|
| `h264` | decode every fixture single-threaded and frame-threaded; compare with `ffmpeg -f rawvideo -pix_fmt yuv420p` | **bit-exact**, every frame |
| `hevc` | same, `yuv420p` / `yuv420p10le` | **bit-exact** (8- and 10-bit) |
| `h264enc` | `ffmpeg -v warning -err_detect +crccheck+bitstream+buffer+explode` decodes our stream | no output at all (a `corrupt decoded frame` warning fails; a negative control checks dropped and truncated slices are reported), exact frame count, **bit-identical to the encoder's reconstruction**; B-frame order checked with ffprobe; rate-control targets |
| `prores` decode | ffmpeg `prores_ks` / `prores_aw` fixtures, compared at native depth | within **±1 LSB** (different integer IDCT); alpha bit-exact |
| `prores` encode | ffmpeg decodes with `-xerror` | no errors; agrees with our decoder within ±1 |
| `dnx` decode | ffmpeg VC-3 fixtures (13 DNxHD CIDs, DNxHR LB/SQ/HQ/HQX/444), compared at native depth | within **±2 LSB**, ≤ 100 samples per million beyond ±1 (ffmpeg's integer IDCT; we evaluate the exact IDCT) |
| `dnx` encode | ffmpeg decodes with `-xerror` | no errors; agrees with our decoder within ±2; HQ luma PSNR ≥ 45 dB |
| `aac` decode | ffmpeg's decode of the same stream | max abs error ~1e-7 (float) |
| `aac` encode | ffmpeg decodes our stream | no errors, no clipping, CBR within ±5% of target; SNR reported |
| `isobmff` | `ffprobe -show_packets` on ffmpeg-made MP4/MOV | packet offsets, sizes, pts/dts, durations, key flags and stream parameters equal; remuxed files decode with `ffmpeg -v error` silent |
| `matroska` | `ffprobe -show_packets` | every packet (stream, size, key flag, pts, duration) equal; seeks land on the latest keyframe ≤ target |
| `audio-dsp` loudness | `tests/loudness_oracle.rs`: signals generated in Rust (997 Hz sine, pink noise at 48/96 kHz, speech-like bursts at 48/44.1 kHz, stereo with silence and sub-gate passages, an fs/4 inter-sample-peak tone) written as float WAV and measured with `ffmpeg -af ebur128=peak=true:metadata=1` | momentary and short-term every 100 ms **±0.1 LU**, integrated **±0.1 LU**, LRA **±0.5 LU**, true peak **±0.2 dB** (against the analytic value when one exists). Measured: ΔM/ΔS ≤ 0.0005 LU, ΔI ≤ 0.007 LU, ΔLRA ≤ 0.04 LU, ΔTP ≤ 0.045 dB against ffmpeg. On the fs/4 tone ffmpeg's own true peak is +0.6 dB high (−0.32 vs the analytic −0.92 dBTP); ours is −0.05 dB |
| `audio-dsp` effects | `src/effects/premiere_tests.rs`, `src/design.rs`, registry tests in `src/effects/mod.rs`: generated tones, noise and impulses | every effect: neutral settings = delayed identity (≤ 2·10⁻⁴), bit-exact determinism, latency constant and equal to where an impulse lands, block-size independence, finite / denormal-free tails at extreme settings, > 1× realtime; per effect a level or frequency-response check (measured tone vs analytic `response_db` within 0.1–0.2 dB, Butterworth vs closed form 10⁻⁶ dB, Chebyshev/elliptic ripple and stop-band bounds, LR4 crossover sum flat within 0.02 dB, comb-notch depth, echo positions to the sample, Schroeder RT60 of generated impulses within 25 %, click repair −20 dB) |
| `mxf` (via `codecs/tests/mxf_oracle.rs`) | ffmpeg-written OP1a / OP-Atom / D-10 files decoded by ffmpeg | H.264 (long GOP, B pictures without temporal offsets) **bit-exact** every frame and at 25 random seeks; DNxHR ±2, ProRes ±1; PCM / AES3 **sample-exact**; frame count = ffprobe packets; timecode (25 fps, 29.97 DF); MPEG-2 long GOP, XDCAM HD422 (1080i 4:2:2) and D-10 / IMX (720×608 4:2:2) within ±4 (`mpeg2v` criterion); truncation/mutation never panics |
| `mpeg2v` | ffmpeg-encoded MPEG-1/2 elementary streams (progressive, TFF/BFF interlaced, 4:2:2 intra and long GOP, 1080i, escapes + custom matrices, MPEG-1) and our synthetic streams with field pictures / 16x8 / dual prime / concealment vectors, decoded by ffmpeg (`-xerror`) | per frame max ±4 and PSNR ≥ 58 dB, ≤ 3 % of samples differing (ffmpeg's integer IDCT vs our IEEE 1180-accurate one; measured max ±1-3, 65-75 dB); frame count, display order, picture types, interlacing and field order **exact** (ffprobe); IEEE 1180 procedure passes |
| MPEG TS / PS (via `codecs/tests/mpeg_oracle.rs`) | ffmpeg-written TS (MPEG-2 + MP2, H.264 + AAC, HEVC + LATM AAC), BDAV `.m2ts` / `.mts` (H.264 + Blu-ray LPCM / AC-3), VOB (MPEG-2 + MP2 / DVD LPCM 16 and 24-bit / AC-3), MPEG-1 system streams, `.m2v`; MPEG-2 in MOV (XDCAM `xd5c`), MP4 (`mp4v`), MKV | frame count and every frame's **PTS exact** (ffprobe); H.264 / HEVC **bit-exact**, MPEG-2 within the `mpeg2v` criterion; random seeks = sequential decode; LPCM **sample-exact**; AAC ≤ 2.1·10⁻⁷, MP2 (symphonia) ≤ 3.2·10⁻⁵, AC-3 ≤ 5·10⁻³ (decoder-specific dither; measured 2.3·10⁻³); random-access audio = sequential |
| `ac3` | ffmpeg AC-3 encodes (2/0 with coupling and rematrixing, 1/0 32 kHz, 3/2+LFE 448 kb/s, noise) decoded by ffmpeg | SNR per channel ≥ 40-60 dB on tonal content (measured 66-94 dB), ≥ 18 dB on noise (27.7 dB, the same as between two of our own dither seeds) |
| `ogg` (via `codecs/tests/ogg_oracle.rs`) | ffmpeg (libopus, Vorbis) files decoded by libopus / ffmpeg | length **exact** (pre-skip, end trimming); SNR ≥ 50 dB CELT (measured 77.7), ≥ 10 dB SILK, Vorbis 139 dB; random seeks within 6·10⁻⁶ of the continuous decode |
| MP4 audio at another rate (`codecs/tests/mp4_oracle.rs`) | ffmpeg-written AAC in MP4 (48 kHz, edit list skipping the priming) | reads resampled to 44.1 kHz in frame-sized requests equal the native decode interpolated at the same times (difference < 10⁻⁴, peak ≤ the source level) |
| image sequences / BWF (`codecs/tests/media_oracle.rs`) | ffmpeg-written PNG/TIFF/BMP/JPEG stills read by ffmpeg's image2 demuxer; ffmpeg BWF (`-write_bext`) | PNG/TIFF/BMP **exact**, JPEG ±12 (measured 3); missing frames hold the previous one; BWF TimeReference = ffprobe's, start timecode, samples exact |
| `export` | our own demuxer/decoder reads the file back; ffprobe counts frames when present | expected size, duration, colour, audio level; exact frame count |
| `export` settings and presets (M6.5) | `export/src/settings_tests.rs`, engine `export_tests.rs`: every built-in preset exports a slice of the demo sequence; ffprobe reads codec, profile, size, rate, audio format and data rate; our decoders read pixels back | codec / profile / container / size / `r_frame_rate` / sample format exact; H.264 bitrate ≤ VBR max × 1.1 and ≥ ½ target over 3 s; ProRes ≤ 1.5 × nominal; DNxHR within 25 % of nominal; loudness normalization within **0.5 LU** of the target (WAV and AAC), true peak ≤ ceiling + 0.1 dB; image sequences numbered `<name>000…`; limiter, overlays, metadata (`title`/`copyright` tags), MOV multiplexer, two-pass/CBR progress |

Each codec README has the full fixture matrix and the measured results.

## 3. Rendering: CPU reference and GPU parity

- The CPU compositor in `filmcraft-render` is the reference. Its tests check computed values
  (opacity blends, dissolve midpoints, Motion placement, ½-resolution against downsampled full
  resolution) and that `render::plan` matches `render_sequence`.
- `crates/gpu/src/tests.rs` composites the same frame plan (a YUV layer plus a transformed,
  semi-transparent RGBA layer) on the GPU and on the CPU. It requires a 99th-percentile channel
  difference of ≤ 6 and a mean of < 1.5 (8-bit levels). It skips when no GPU adapter is available.
- Effects implemented only on the CPU need no GPU test: the plan pre-renders those layers on the
  CPU.
- **Golden images** (`crates/golden`, a test-only crate): `tests/golden.rs` builds small procedural
  projects (demo-generator footage, bars, no media files) at 320×180 and renders one frame of each
  through the CPU compositor: Motion transform + opacity, four blend modes (Multiply, Screen,
  Overlay, Difference), Gaussian Blur, Lumetri basic correction, Crop, Cross Dissolve at 50 %, Dip
  to Black at 25 %, Wipe at 50 %, Timecode / Clip Name burn-in text, graphic clips (also a built-in
  graphics template with overridden properties and per-character styles with a pinned box), and colour
  management: S-Log3/S-Gamut3.Cine footage interpreted into Rec. 709 (`log_to_rec709`) and
  Rec. 2100 PQ footage tone mapped into Rec. 709 (`hdr_tone_map`; the footage is demo frames
  re-encoded by the test's `Encoded` source). Each frame is compared
  with `crates/golden/goldens/<scene>.png` by `filmcraft_testkit::golden`:
  **PSNR ≥ 45 dB, max abs ≤ 12, 99th-percentile per-pixel max channel difference ≤ 2** (8-bit
  sRGB levels; `Tolerance::RENDER`). On failure the actual frame and a ×8 difference image go to
  `<workspace>/target/golden-failures/`. Six `vfx_*` scenes cover the M5.11 effects (Corner Pin over Turbulent
  Displace, Ultra Key, Wonder Glow + Glint, Spacer + Stroke + Long Shadow over Gradient, VR Rotate Sphere,
  Channel Mix + Color Emboss + Rounded Crop); per-effect unit tests live in `crates/render/src/vfx/tests.rs`
  (identity at neutral parameters, determinism, range, a known value each, temporal/track effects through
  the compositor). `scenes_are_distinct` guards against blank or duplicate
  scenes.
- **Video transitions** (`crates/render/src/transitions/tests.rs`) are checked for every transition
  (84 modern, 21 Legacy, 7 hidden Obsolete): p = 0 is exactly the outgoing frame and p = 1 exactly
  the incoming one, near both ends the output is close to that frame (continuity), the midpoint differs
  from both, the output is finite and deterministic (also on 1×1 / odd sizes and NaN progress), every
  parameter visibly changes the picture, and every direction differs. Golden *fingerprints* (4×4 mean
  RGB grid at p = 0.25/0.5/0.75, ±4 levels) live in `src/transitions/goldens.txt`; re-bless with
  `FILMCRAFT_BLESS=1 cargo test -p filmcraft-render golden_fingerprints` and review the diff.
  `FILMCRAFT_TRANSITION_SHEETS=<dir> cargo test -p filmcraft-render contact_sheets -- --ignored`
  writes one contact-sheet PNG per folder for eyeballing (never commit them).
- **Blessing:** `FILMCRAFT_BLESS=1 cargo test -p filmcraft-golden` rewrites the references (and
  writes a `.attribution` sidecar for any new one; it prints the `ATTRIBUTION.md` row to add).
  References are original work rendered by FilmCraft, must stay under 50 KB (enforced on bless: an
  oversized image is rejected before anything is written, so an existing reference stays as it was),
  and every one needs its sidecar and index row (`cargo xtask assets`). Look at a re-blessed PNG
  before committing it.
- The same scenes run through `plan_frame` + `GpuCompositor` when a GPU adapter exists
  (`gpu_matches_cpu_on_golden_scenes`, same p99 ≤ 6 / mean < 1.5 criterion; skipped otherwise).
  This found a real bug: the GPU upload cache was keyed by pixel-buffer address without keeping
  the buffer alive, so a new frame allocated at a freed frame's address was drawn with the stale
  texture (fixed; regression test `upload_cache_keeps_buffers_alive`).

## 4. UI: control channel and screenshots

### Scripted UI tests (headless)

`crates/ui-egui/tests/it/scripted.rs` runs the real `FilmcraftApp` under
[`egui_kittest`](https://docs.rs/egui_kittest) (`build_eframe`): no window, no GPU, no OS event loop.
A small `Driver` (its stepping and requests from `support::Drive` in `it/support.rs`) opens the demo
project, sends requests through the same control channel agents use (`ControlRequest` →
`control::handle`, exactly as the TCP server does) and steps egui frames until each reply arrives.
Synthetic input queued by `ui.click` / `ui.drag` / `ui.key` is moved into the next frame by the
app's own `raw_input_hook`, so clicks by automation id work headless. Covered:

| Test | Asserts |
|---|---|
| `demo_project_opens_headless_and_registers_widgets` | active sequence, > 50 registered widgets, panel and tool ids, 6 clips on V1 (`sequence.inspect`) |
| `razor_then_undo_through_the_control_channel` | `timeline.razor` adds a clip, the timeline can locate it on screen, `edit.undo` via `ui.menu.invoke`, redo |
| `insert_from_source_ripples_the_sequence` | `source.open` + marks + `source.insert` lengthens the sequence |
| `apply_effect_appears_in_effect_controls` | `effects.apply` adds Gaussian Blur in the model and `effectControls.effect.gaussian_blur` appears in the panel; undo removes it |
| `playback_toggle_and_stop` | `playback.toggle` / `ui.playback stop` and `ui.inspect` playback state |
| `clicking_a_tool_button_by_automation_id` | `ui.click {id: "tools.Razor"}` changes the tool (real egui input path) |
| `unknown_methods_and_commands_fail_cleanly` | errors come back as `{"ok": false}` |

`crates/ui-egui/tests/it/mixer_ui.rs` drives the Audio Track Mixer, Audio Clip Mixer, timeline track
keyframes and the Audio Gain dialog by automation id and with multi-frame pointer drags (press, move
over several frames, release). With `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` it also renders the window
offscreen through wgpu (`Harness::render`) and writes `mixer-*.png`; this works without a visible
window (for example on a locked screen, where `ui.screenshot` cannot capture).
`crates/ui-egui/tests/it/essential_sound_ui.rs` does the same for the Essential Sound panel (type buttons,
switches, a slider drag as one undo step, section bypass, Auto-Match, ducking, Browse presets;
`essential-sound-*.png`).
`crates/ui-egui/tests/it/clip_audio_ui.rs` covers the audio of video clips (#223): the linked audio's
Volume, Channel Volume and Panner in Effect Controls and Properties, and the Volume line on audio
clips in the Timeline (a drag is one undo step, Pen-tool keyframes, keyframe drags, a click or
right-click on the line still reaches the clip; `FILMCRAFT_UI_SHOTS=<dir>` writes `volume-*.png`).

Essential Sound engine tests (`crates/engine/src/essential_sound_tests.rs`) build projects from
generated speech-like and tonal WAVs: Auto-Match lands within ±0.5 LU of the target (measured: 0.000 LU,
with and without a repair/clarity chain) and measures a mono clip as one channel (3.01 LU below the
same signal as dual mono, within 0.1 LU of a one-channel meter over the file); ducking on a dialogue +
music project gives keyframes within 60 ms of the expected times (measured 20 ms) and −15.00 dB in the
mix; each repair stage improves its metric through the render path (hum −39 dB, rumble −22 dB, noise
floor −13 dB, sibilance −19 dB, reverb tail −10 dB); the mix is bit-identical however requests are cut
and the WAV export equals it.
`perf_full_dialogue_chain_realtime_factor` (ignored; run with `--release`) prints the realtime factor of
all nine Dialogue effects on one clip (22× on one core).

`crates/ui-egui/tests/it/export_ui.rs` drives Export mode: the settings column and Summary, editing a
setting turning the preset into Custom, the Preset Manager (search, favourite star, save, apply,
delete), the queue panel (Send to Queue, Up/Down, Cancel, Start, Retry, Clear) with real encodes,
the Export button and the header's Quick Export popup (`export-*.png` snapshots).

`crates/ui-egui/tests/it/color_ui.rs` drives colour features the same way (`color-*.png` snapshots):
Lumetri Input/Look LUT menus and section switches, the Interpret Footage ▸ Color Management and
Sequence Color Management dialogs, and the HDR scopes of a PQ sequence.

Colour science tests: `filmcraft-color` (curve round trips and published reference values per
camera log curve, BT.709/BT.2087 matrices, BT.2390 EETF, HLG → SDR (the SDR-gamma OOTF against
measured AVFoundation values, BT.2446-1 Method A against f64 references), gamut mapping, LUT tetrahedral vs a
brute-force barycentric reference, `.cube`/`.3dl` round trips), `filmcraft-gpu`
(`gpu_lut_matches_cpu_tetrahedral`: WGSL vs CPU, max |Δ| ≈ 2e-7; `hdr_input_gpu_matches_cpu`: HDR
input colour management within two codes of the CPU), `render::colorman`,
`render::color_match`, engine `color_tests.rs`, and `export::tests::hdr_exports_signal_pq_and_hlg`
(PQ/HLG exports read back by our demuxer and by ffprobe: `color_transfer`, `color_primaries`,
`color_space`, mastering display and content light side data); the export integration test
`hlg_sdr` sends procedural HLG patches through the monitors, the GPU layer plan and PNG / H.264 /
ProRes SDR exports at either HLG to SDR choice.

Not covered headless: `ui.screenshot` (needs a real viewport), the wgpu monitor path (the harness
runs the CPU texture path), audio output, and wall-clock playback advance (kittest frames do not
advance real time). Playing sound is covered without a device: `play_ahead` tests drive the
mixed-ahead ring with a wall-clock device (order, underruns stay in time, mixer panic, stop), and
`cargo run --release -p filmcraft-ui-egui --example bench_audio -- <project.fcproj>` plays a real
project's sequences through a simulated 48 kHz device and counts dropouts, mixing in the callback
(`direct`, as before) against mixing ahead (`ahead`). Use `Driver` for new UI regressions: a module in
`crates/ui-egui/tests/it/` whose `Driver` implements `support::Drive` has `d.exec(command, params)`,
`d.ok(method, params)`, `d.frames(n)`.

### Interactive checks

For visual work, drive the real app:

```sh
cargo run --release -p filmcraft -- --control 9877
```

Then script it over the control channel or MCP: run commands, click by automation id,
`ui.inspect` / `ui.elements` to assert state, and `ui.screenshot {"path": "…"}` to capture the window
or a single panel (`{"panel": "Timeline"}`). Look at every screenshot. Examples are in
[agents.md](agents.md). The headless path (`filmcraft-cli run script.jsonl`, MCP `--demo`) covers
engine behaviour without a window.

## 5. Performance

| Benchmark | Command |
|---|---|
| H.264 decode, 1080p, threads sweep | `cargo test --release -p filmcraft-h264 --test perf -- --ignored --nocapture` |
| HEVC decode, 1080p / 2160p | `cargo test --release -p filmcraft-hevc --test perf -- --ignored --nocapture` |
| ProRes decode/encode | `cargo test --release -p filmcraft-prores --test perf -- --ignored --nocapture` |
| Encoder speed / PSNR / bitrate | `cargo run --release -p filmcraft-h264enc --example h264enc_synth -- …` |
| Export to H.264 + AAC on the CPU (1080p clip through `file.exportMedia`, wall time per run, `--keep out.mp4` to compare files) | `cargo run --release -p filmcraft-engine --example bench_export -- --runs 7` |
| Decode a real file through the media stack | `cargo run --release -p filmcraft-cli -- bench-decode file.mp4 --frames 120` |
| Coding-tool coverage of the fixtures | `cargo test --release -p filmcraft-h264 --test conformance coverage_report -- --ignored --nocapture` (same for `hevc`) |
| **Whole-app suite**: decode fps per codec, playback, scrubbing, timeline UI, export, project save/open, peak RSS | `cargo xtask bench` ([performance.md](performance.md)) |

`cargo xtask bench` (the example `crates/ui-egui/examples/bench/`) runs six sections, each in its
own process under `/usr/bin/time` so peak RSS is per section: `decode` (every frame of 1080p and
2160p H.264, HEVC, VP9, AV1 and ProRes through the media stack), `playback` (the scenarios below),
`scrub` (random seeks and playhead drags: time until the exact frame is on screen), `timeline`
(the real app under `egui_kittest` with a 1000-clip / 20-track sequence: update, tessellation and
wgpu render ms per frame), `export` (H.264 + AAC and ProRes) and `project` (save / open 5000 clips).
Options: `--sections decode,scrub`, `--only <substring>` (fixture or scenario), `--repeat N`,
`--quick`, `--cpu`, `--hw auto|off` (Settings ▸ Playback ▸ Hardware decoding; default `auto`, as the app), `--label NAME` (output `target/bench/bench-<label>.{json,md}`),
`--section NAME --json FILE` (one section in-process, e.g. under a profiler). Fixtures are made
with ffmpeg in `target/fixtures/playback/` (or `$FILMCRAFT_FIXTURES/playback`). The suite's
`playback` section plays `h264-1080`, `stack3` and `stack3-blend` at Full, `h264-2160` at Full, 1/2 and 1/4 and with
draft decoding (Settings ▸ Playback ▸ Draft decoding) at 1/2 and 1/4, and `hevc-2160`, `vp9-2160`
and `av1-2160` at Full, 1/2 and 1/2 draft; its `draft` column counts the frames decoded in draft
mode.

The perf tests check bit-exactness before they time anything. Results go in the crate README's
performance table, with machine and thread count. Headline numbers go in
[ROADMAP.md](../ROADMAP.md). Measure on an idle machine: parallel agent builds distort timings.

### Playback benchmark

`cargo xtask bench-playback` (the example `crates/ui-egui/examples/bench_playback.rs`) plays
sequences headlessly through the Program monitor's own frame scheduler: the `FrameServer` worker
pool, `schedule_playback` (prefetch order and stale-job dropping), its caches, and the
`PlaybackMeter` that counts shown/dropped frames in the app. On the GPU path it also composites
each plan with `filmcraft-gpu`, as the monitor does on the UI thread.

```sh
cargo xtask bench-playback                                   # every scenario, GPU path, Full and Half
cargo xtask bench-playback --scenario stack3 --res full --cpu
cargo xtask bench-playback --json target/bench-playback.json # machine-readable results
```

| Scenario | What plays |
|---|---|
| `h264-1080` | one 1080p23.976 H.264 clip (testsrc2 + grain, ~45 Mbit/s, 250-frame GOP) |
| `stack3` | three 1080p H.264 clips on V1–V3; V2/V3 scaled, positioned, rotated, 70–85 % opacity |
| `stack3-blend` | `stack3` with V2 in Screen and V3 in Overlay (blend modes on the GPU) |
| `h264-2160` | one 2160p23.976 H.264 clip |
| `demo` | the built-in demo project (procedural footage, transitions, effects) |
| `after-preview` | 1080p H.264 + Lumetri/Sharpen/Levels/Tint: a live play, Render Effects In to Out, then two plays of the green segment |
| `seek-storm` | 40 jumps to random frames 150 ms apart (scrubbing), time until the exact frame shows |

Options: `--res full,half,quarter`, `--cpu` (CPU compositor + texture conversion instead of the
GPU path), `--seconds`, `--refresh` (display Hz), `--workers`, `--repeat`, `--json <file>`.
Fixtures are made with ffmpeg in `target/fixtures/playback/` (set `FILMCRAFT_FIXTURES` to share one
set between worktrees).

Columns: **shown/drop** as counted in the app (a frame is shown when its exact picture was on
screen at a refresh while it was due; frames passed over without a refresh count as dropped);
**ontime** = due frames whose job finished before they were due; **lat** = queue→ready per job,
**svc** = worker time per job; **cpu/j**, **src/j**, **srcC/j** = worker thread CPU, source fetch
(decode) wall and thread CPU per job; **ui** = time on the UI thread to present a frame (GPU upload
and draw, or texture conversion); **cpu ms/f** = process CPU per frame and **cores** = the cores that
needs at the sequence frame rate; **seeks/dec** = decoder restarts and samples decoded; **waste** =
jobs for frames that were never due.

Wall-clock columns (shown/drop, ontime, latencies) depend on machine load, so each row prints the
load average. CPU columns (thread and process CPU time) and the structural counters (seeks,
samples decoded, wasted jobs) do not, and are what to compare between runs on a busy machine.

Results on an M4 Pro (14 cores), GPU path, 8 s plays, median of 2 alternating runs of the M4.6
baseline (commit `5170376`) and the result of M4.6, on a machine shared with parallel agent
builds (**load average 86–207**, so wall-clock columns are pessimistic; CPU ms/frame is not):

| Scenario | shown/dropped before | after | CPU ms/frame before → after | decoder seeks |
|---|---|---|---|---|
| h264-1080 Full / Half | 106/86, 118/74 | **192/0, 192/0** | 80 → 46, 95 → 46 | 3–4 → 1 |
| stack3 (3 × 1080p) Full / Half | 185/7, 174/18 | **192/0, 192/0** | 136 → 109, 117 → 111 | 4 → 3 (one per source) |
| h264-2160 Full / Half | 0/192, 0/192 | 5/187, 19/173 | 110 → 135, 170 → 145 | 4–5 → 1–2 |
| demo Full / Half | 63/129, 124/68 | 97/95, 152/40 | 140 → 80, 93 → 40 | |
| after-preview, 1st play after render (Full) | 80/112 | **190/2** | 119 → 26 | 104 → 0 |
| after-preview, 2nd play (Full) | 145/47 | **192/0** | 76 → 26 | 132 → 0 |
| after-preview, live effects (Half) | 18/174 | 69/123 (frames skipped evenly) | 109 → 95 | |
| seek-storm (40 jumps, 150 ms each) | 0/40 shown | 6/40 | 827 → 666 per jump | |

At load ~25–60 the same final build plays h264-1080, stack3 and h264-2160 at Full with 0 dropped
in 3 of 3 runs (192/0) and render previews 192/0. The 4K fixture needs ~4 cores of decode per
real-time second (≈160 ms CPU per frame at 170 Mbit/s); the demo project's procedural footage
~190 ms per Full-resolution frame.

### Audio mixer throughput

`perf_24_tracks_3_effects_realtime_factor` (24 tracks, 72 inserts and a compressed submix on one
core) must run at least 4x realtime in release builds (1x in debug). On Unix it times the test
thread's CPU time, so it runs with the rest of the suite. Hosts without a per-thread CPU clock
(Windows) fall back to wall time, which depends on load, so there it is ignored by default; run it
explicitly with
`cargo test --release -p filmcraft-render --lib perf_24_tracks_3_effects_realtime_factor -- --ignored --nocapture`
and record the machine with the result.
