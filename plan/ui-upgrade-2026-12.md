# Upstream's new UI (the craft framework): how AutoCut adopts it — plan

Written 13 December 2026 from two read-only studies of the git history: upstream at `6e6812107` and
AutoCut at `11cbc7600`. Nothing was built for this plan.

**Decided by the user on 13 December 2026:**
- UI1: C, staged adoption.
- UI2: start Phase U0 right after the 13 December sync is merged and pushed.

UI3–UI6 are asked at their gates.

## Summary

- **What upstream did.** FilmCraft's UI now runs on the shared craft framework in `storytold/craft-libs`, the same one
  the sibling apps (PhotoCraft, PdfCraft, VectorCraft) use. The dock, menus, keymap, dialogs, Timeline, bins,
  transport bars, theme, icons, i18n, automation and the crash hook all come from that framework, through one `craft`
  facade crate.
  - The look is kept on purpose; the goal was "as production".
  - It landed as one PR, #5581 (1,637 commits, merged 7 December), on top of a foundation laid between 25 October and
    24 November: egui 0.37 from upstream's own egui and winit forks, the `app/*` split of `lib.rs`, and the minimal
    port #5214.
- **Where AutoCut stands.** AutoCut forked on 23 October and never took that foundation: it is on egui 0.36, with a
  3,403-line `lib.rs` against upstream's 454.
  - On top of that it has its own UI: 12 panel files (7,127 lines), about 2,300 lines inside 29 shared files, 905 i18n
    keys and 16 test binaries.
  - Upstream rewrote, moved or deleted almost every file that UI sits on: `widgets.rs`, `theme.rs`, `icons.rs`,
    `crash.rs`, `tts.rs`, `export_mode.rs`, `graphics.rs`, `text.rs`, the Timeline and the monitors.
- **So adopting is a re-home, not a merge.** AutoCut's panels have to be rebuilt on framework components. About 40–50
  engine-side items upstream's UI expects have to be ported first. The agent protocol changes in ways that break
  AutoCut's bridge today.
- **Recommendation: staged adoption.**
  1. Do the prep that pays off whatever is decided (Phase U0).
  2. Wait for upstream's first post-port release.
  3. Run a time-boxed spike, then decide.
  4. Only then re-home the surfaces, in waves, with a parity check before switching.

  Meanwhile non-UI fixes keep flowing in the normal syncs, as on 13 December.

## 1. What changes upstream (facts the plan relies on)

| Area | Upstream now | AutoCut today |
|---|---|---|
| Toolkit | egui/eframe 0.37 + 14 egui-family crates `[patch]`ed to `storytold/egui` (patches E1–E44: IME, bidi, AccessKit, retained paint, kittest hooks), winit to `storytold/winit` (W1–W43), cpal to `storytold/cpal` | egui 0.36 from crates.io; craft-ui `5c874d51` for docking only |
| Framework | `craft` facade at craft-libs `96d84422` (108 git crates in the lock); ui-egui enables 21 features | 8 craft-libs git crates, 15 EffectCraft git crates |
| Cargo.lock | 1,024 packages, 123 from git | 854 packages, 23 from git |
| ui-egui layout | 215 src files: `framework.rs`, `appearance.rs`, `menu_model.rs`, `panels/command_forms.rs` (hosted forms), `timeline/*` on `craft::timeline`, monitors on the framework `TransportBar`, `control_holds.rs`, `jobs.rs` | 138 src files, own widgets/theme/icons, own Timeline and monitors |
| Crash hook | `craft::platform::logs::crash` (`crash.rs` deleted) | `crates/ui-egui/src/crash.rs` (CLAUDE.md and AGENTS.md name it) |
| Keyboard | `craft::keymap`: one `profiles.json`; sets FilmCraft, Premiere Pro, Final Cut Pro, Avid | `active.json` + preset files |
| i18n | same TSV format and `tl!`, on `craft::i18n`; 17 catalogs (adds cs, pl, sv, tr, hi) | 12 catalogs; 905 AutoCut-only keys |
| Tests | 1 `tests/it` binary (116 modules) + 3; egui_kittest 0.37 from the fork + `craft` `ui-testing` | 111 binaries, 713 tests (about 20 GB of test executables in a mixed build) |
| Control channel | first frame must be `auth` (a per-line `token` is refused and the connection closed); `ui.set` refuses `projectPanel`, `clipDialog`, `menuDialog` (dialogs go through `ui.dialog.set|confirm|cancel`); `ui.inspect` has no `elements`; `ui.click {id}` runs the element's access action; `ui.find` takes a name; new `ui.accessTree`, `ui.window`, `ui.drop`, `ui.fileDrag`, `ui.pick`, … | token on every line; dialogs through `ui.set` drafts; 19 `ui.*` methods |
| Agent connection | "agent link": Settings › AI Integrations, `agent-connection.json`; `--bridge` deprecated | per-port owner-only token file written by the app |
| Automation ids | `Props::automation_key` plus composed child keys; some renamed (`audioGain.mode.*`, Keyboard Shortcuts, monitor transport); about 340 old literal patterns have no literal match | `app.auto.add` |
| Stability | 29–54 merges a day since the port; craft-libs pin moved about 20 times in 6 days; egui and winit forks 20+ commits past their pins; the port has shipped only in nightlies (latest `7d0359e78`, 11 December); `v0.21.1` is pre-port | |

User-visible additions on the new UI include:
- the Home page, New Project window and save prompt on New;
- Full Screen Program, grids, keyframe zoom, Alt-drag keys, Apply Preset / Reset effect;
- Shift+wheel track heights, workspaces management, project-wide marker and transcript search;
- background transcription, `.prproj` import, Hindi.

## 2. What AutoCut has that must survive

From the AutoCut inventory; S under a day, M a few days, L a week or more.

| Surface | Where it would go upstream | Effort | Risk |
|---|---|---|---|
| Showcase panel | `panels/showcase.rs`, a `PanelKind`, jobs via `jobs.rs` | L | M |
| Templates panel + Save as Template | `panels/templates.rs`, thumbnails via `app/textures.rs` | L | M |
| Generate panel + generated-result import | `panels/generate.rs`, `app/frame.rs` / `jobs.rs` | M–L | M |
| Generate Audio + music preview | `panels/generate_audio.rs`; the rewritten audio path | L | H |
| Recipes panel | `panels/recipes.rs` | M | L |
| Quick Short and Dub Pack dialogs | hosted forms in `command_forms.rs` | M | M (ids and `ui.set` change) |
| Destinations, publishing, YouTube and Google Photos export sections, EXR/VR/CEA-608 rows | `export_mode/*` | L | H |
| Program tools: Comment, Track Object, Aim 360, platform safe zones, Object Mask overlay | `monitor*.rs`, `masks.rs` | L | H |
| Text to Speech: cloning, delivery, Malayalam styles, strict check | `panels/tts.rs` + the `speech_model.rs` download pattern | L | H |
| Essential Sound voice tools, Speed Ramp/Stabilize, timeline clip-menu entries, scene search, eases, UI commands | existing upstream files | S each | L |
| Elements, animated captions, mask presets, Auto Redact, model-download asks, Feedback Bundle, recovery guard | existing upstream files / hosted forms | S–M each | M |
| 905 i18n keys | TSV union into upstream's catalogs | S | L |
| 16 test binaries + 14 tests in shared binaries | `tests/it/*.rs` modules with `driver!` | M | M |
| App wiring: AutoCut's services in `main.rs`, the control token file, default features, packaging as AutoCut.app | upstream's slimmer `main.rs`, `control_server.rs`, `agents.rs`, `os_window.rs` / `process_identity` | S–M | M |

What carries over for free:
- the 34 menu entries that come from the engine registry;
- every engine command behind these surfaces;
- the `UiState` serde and the automation `Registry` API.

What must be rewritten is drawing: about 9,400 lines.

## 3. How it fits the AutoCut ecosystem

- **The agent pipeline is safe either way.** AutoCut's automation runs on engine commands: CLI `exec`, MCP
  `command_run`, the headless MCP server, `autocut_*`, recipes and dub packs. FrameAtlas (loopback MCP), RAEA,
  EffectCraft (in-process adapter), the screen agent (Chrome picker, Insta360 Studio), Google Photos, YouTube and
  Instagram have no tie to `ui-egui`. Nothing there changes with the UI.
- **What does change: driving the live app.**
  - The bridge-mode MCP server (`ui_*` tools, port 9877) and `crates/automation/src/bridge.rs` need the `auth`
    handshake.
  - Runbooks and docs that name `ui.set {generate|showcase|quickShort|dubPack}` or specific ids need the new
    contract: agent guide §12, `control-protocol.md`, `testing.md`, `monitors.md`, `generation.md`,
    `local-pipeline-upgrades.md`.
  - The new access tree (`ui.accessTree`, `ui.find` by name, access actions) is a better surface for agents than
    pixel clicks. That is a gain for an agent-first editor.
- **Sibling apps.** PhotoCraft, PdfCraft and VectorCraft use the same framework. After adoption, one UI system, one
  keymap model and one agent protocol cover the suite.
- **Fonts.** The framework builds without craft-fonts (#5653) and loads fonts through `craft::ui::fonts`. That fits the
  Fonts rule. Malayalam and Devanagari fallbacks are being added to AutoCut's current UI in the 13 December sync (lane
  `up-ui`), and would carry over.
- **Never crash.** The crash hook moves to `craft::platform::logs::crash`; `catch_unwind` stays in `app.rs` and
  `app/gpu.rs`. CLAUDE.md, AGENTS.md and `docs/agents.md` must point to the new place.
- **Dependencies and builds.**
  - Adoption brings 108 craft-libs git crates and the egui/winit/cpal/winprint forks.
  - The licences checked are permissive (MIT/Apache-2.0, ISC and BSD for icons and brotli); `winprint` is still to check.
  - Offline builds need a `cargo fetch` per pin.
  - Packaging must keep remapping git checkout paths (it already does for `~/.cargo/git`).
  - The repo's rule is no new dependencies without the user's OK, so this is decision UI4.
- **Packaging identity.** Upstream's `os_window.rs`, `build_flavor`, `process_identity` and `launch_profile` set the app
  id, so the AutoCut.app rename (`AUTOCUT_APP_NAME`, bundle id, icon) has to be re-checked.
- **Upstream syncs afterwards.** Once on the framework, upstream UI fixes cherry-pick again; today most can't apply.
  The price is lockfile churn on every repin, so AutoCut should move pins only to upstream's release pins.
- **Build capacity.** The bigger tree costs build time and disk. The spike measures it before anything is decided:
  packaging already needs about 40 GB free, and the gate runs one at a time.

## 4. Options

| | A. Stay on AutoCut's UI | B. Adopt now (nightly `7d0359e78`) | C. Staged adoption (recommended) |
|---|---|---|---|
| Work now | none | about 6–10 weeks of lanes, all at once | U0 prep (1–2 lane-weeks), useful under A too |
| Risk | grows slowly: upstream UI fixes and features must be re-written by hand, and fewer apply each month | high: upstream still re-pins daily; protocol and ids still moving | low until the spike; then measured |
| Agent impact | none | everything at once | protocol shim first, so runbooks move before the UI does |
| Long-term cost | highest (permanent fork of the UI) | lowest | lowest |
| Rollback | n/a | hard | each phase is separate; the previous release stays installable |

## 5. Phases (option C)

Ids AV400–AV449 are reserved for this plan.

### Phase U0: prep that pays off whatever is decided (can start after the 13 December lanes merge)

- [x] **AV400 Agent protocol, both ways.**
  - Server: the fork's control channel accepts the `auth` first frame as well as the per-line token, and gains
    `ui.dialog.set|confirm|cancel` over today's dialog drafts (`quickShort`, `dubPack`, `clipDialog`, `menuDialog`).
  - Client: `crates/automation` `bridge.rs` speaks `auth` when the server asks for it.
  - Tests on both sides. Agents and runbooks can then use the new contract against today's app.
- [x] **AV401 The agent UI contract.**
  - One list (`docs/agent-ui-contract.md`, plus a test that checks every entry against a live harness) of every
    `ui.*` method, `ui.set` key and automation id that runbooks, docs, MCP tools and recipes rely on.
  - The test is what proves parity after a swap.
- [x] **AV402 One test binary.** Move `crates/ui-egui/tests/*.rs` (111 binaries) into `tests/it/` modules with a
  shared `support.rs`, as upstream did. This saves about 20 GB of test executables and lots of link time per gate.
  Upstream test ports then land as modules.
- [x] **AV403 Model/view split for the six large AutoCut surfaces** (Showcase, Templates, Generate Audio,
  Destinations, Program tools, TTS).
  - State, command calls and job polling move into egui-free models with unit tests; only drawing stays in the panel.
  - Under C the models move across as they are; under A the panels just get easier to test.
- [x] **AV404 i18n gaps.** `generate.rs` and `generate_audio.rs` have no `tl!` (English only); `showcase.rs` has 7. Put
  every AutoCut string through the catalogs, so the 905+ keys union into upstream's TSVs mechanically later.
- [x] **AV405 Engine API catch-up, the non-UI half.** Of the 40–50 engine items upstream's UI expects (`JobKind`,
  `Session::set_agent_settings`, `autosave::Integrations`, `previews::MixOutput`, `export::Report`,
  `render::plan::DeviceCaps`, `MediaPool::picture_key`, `commands::clip_mismatch`, …), port the ones that are useful
  on their own, through the normal upstream syncs. List the rest for U3.
  - Done 14 December: the list, what was ported and what waits for U3 (with reasons) are in
    [ui-upgrade-engine-api.md](ui-upgrade-engine-api.md).

**Phase U0 done on 14 December 2026** (local `main`, one full gate before the push):
- AV400: the control channel takes upstream's `auth` first frame and `ui.dialog.set|confirm|cancel`
  (Quick Short, Dub Pack, clip dialogs and save prompts, menu dialogs). The per-line token still
  works, and the bridge falls back to it for 0.16.0. Left out: the challenge pair (upstream's doc has
  no proof format). The line limit stays 4 MiB (upstream: 1 MiB).
- AV401: `docs/agent-ui-contract.md` lists 463 names agents rely on; `tests/it/agent_contract.rs`
  checks 450 of them (13 need a live app or an account).
- AV402: 109 of the 111 UI test files are one `it` binary (`robustness_ui` and `play_ahead` keep
  their own process); the same 723 tests run.
- AV403: models apart from the drawing for Showcase, Templates, Generate Audio, Export mode's
  Destinations and publishing, Text to Speech, and the Program monitor's Comment, Track Object,
  Aim 360°, Platform Safe Zones and Object Mask (`crates/ui-egui/src/models/`, with a test that keeps
  them free of the toolkit).
- AV404: those panels, plus Generate and Recipes, in all 12 catalogs (AI-assisted, not
  native-reviewed).
- AV405: 13 engine items ported, 33 listed for U3 in [ui-upgrade-engine-api.md](ui-upgrade-engine-api.md).
- Found on the way and fixed: AV349 overlays on Auto Reframe clips, AV350 mask-name overflow,
  AV351 the per-frame media list, AV352 the Mixer's input meter, AV353 a load-sensitive UI test,
  AV354 made-up names in tests and docs.

### Phase U1: wait for a stable point (calendar, not work)

- Gate: upstream's first post-port release (v0.22.x, or a cut of `origin/release`), with its craft-libs, egui and
  winit pins. Then a week without a framework repin on the release branch.
- Each weekly sync record (`plan/upstream-sync-*.md`) notes the protocol and framework API changes since the last one.

### Phase U2: spike (time-boxed to one lane-week; the branch is thrown away)

- [ ] **AV410 Spike.**
  1. A worktree from AutoCut `main`. Take upstream's `ui-egui`, `apps/filmcraft` and `crates/automation` at the
     release pin, plus the `craft` facade and the egui/winit/cpal forks.
  2. Compile against AutoCut's engine and list every gap exactly: the compiler is the inventory.
  3. Re-home one low-risk panel (Recipes) and one dialog as a hosted form (Quick Short).
  4. Run the AV401 contract test and the agent guide's UI steps through MCP.
  5. Measure: build time, gate time, disk, binary size, offline fetch size, `cargo xtask wasm`, memory and playback
     on a copy of a real project.
  6. Check the AutoCut.app identity.
- Output: `plan/ui-spike-<date>.md` with go/no-go numbers. **Decision gate for the user.**

### Phase U3: engine and app catch-up (after a "go")

- [ ] **AV411–AV420.** The remaining engine items from AV405 (group b of
  [ui-upgrade-engine-api.md](ui-upgrade-engine-api.md)), the app wiring and the dependency switch:
  - the `craft` facade and the forks, behind the user's OK (UI4);
  - AutoCut's services in upstream's `main.rs`;
  - the control token file next to the agent link (UI5);
  - the crash hook path in CLAUDE.md, AGENTS.md and `docs/agents.md`;
  - `xtask layers` and `wasm` for the framework.

### Phase U4: re-home the surfaces, in waves (lanes by area, at most two building at once)

- [ ] **AV421–AV428, wave A (low risk).**
  - Recipes, Elements, Essential Sound voice tools, Speed Ramp/Stabilize/Maintain Pitch, timeline clip-menu entries,
    scene search, eases, UI commands.
  - The i18n union; drafts and `ui.set` keys; PanelKinds, with a migration for saved `workspaces.json` ids.
- [ ] **AV429–AV436, wave B (medium).**
  - Showcase, Templates, Generate.
  - Quick Short and Dub Pack as hosted forms.
  - Auto Redact, model-download asks and Feedback Bundle; mask presets and Object Mask; animated captions and text
    animation; the recovery guard (first check whether upstream's `recovery.rs` already covers it); the icons
    (find out whether the framework takes app-local icons).
- [ ] **AV437–AV442, wave C (high).** Destinations and the Export sections, the Program-monitor tools, Text to Speech,
  and Generate Audio's music preview. These are the surfaces the user works with every day, so each gets a screenshot
  comparison and a hand check by the user before it counts as done.

### Phase U5: agent layer and docs

- [ ] **AV443–AV445.**
  - MCP `ui_*` tools on the new protocol (`ui.elements` fields, access actions).
  - The runbooks, agent guide §12, `control-protocol.md`, `testing.md` and the other UI docs.
  - Recipes that click ids, moved to the contract names.

### Phase U6: parity and switch

- [ ] **AV446–AV449.**
  - Parity checklist: every surface in §2 by hand, `ui.screenshot` comparisons old vs new, the AV401 contract test,
    and a full pass on copies of real projects (review build, Dub Pack dialog, publish pre-flight dry run, 360 tools).
  - Packaging as AutoCut.app with no home paths.
  - A release.
  - The last old-UI release stays installable for rollback.

**Rough size:**
- U0: 1–2 lane-weeks.
- U2: 1 lane-week.
- U3: 1–2 weeks.
- U4: 3–5 lane-weeks: six L surfaces; with two lanes, about 2–3 weeks of wall time.
- U5 and U6: about 1 week each.
- Builds share the Mac with the dub and other work, so wall time depends on build capacity more than on writing.

## 6. Decisions for the user

- **UI1 Direction.** C staged adoption (recommended); A stay on AutoCut's UI for good and hand-port what matters; or B
  adopt now on the nightly.
- **UI2 Start Phase U0 now?** Recommendation: yes, right after the 13 December sync merges. Every U0 item is useful
  even if the answer to UI1 later becomes A.
- **UI3 Stable point.** Wait for upstream's first post-port release (recommended), or take nightly `7d0359e78` for the
  spike now.
- **UI4 Dependencies.** Accept craft-libs (108 git crates) and the storytold egui, winit and cpal forks, pinned only to
  upstream release pins. Needed for adoption; asked again at the spike gate with the measured costs.
- **UI5 Agent connection.** Keep AutoCut's token file, move to upstream's agent link, or both during the switch
  (recommended: both, then the agent link).
- **UI6 Rollback.** Keep the last old-UI release installable (recommended); no dual-UI builds.

## 7. Risks

- **Upstream churn.** Pins and protocol keep moving. Mitigation: U1's release gate, and pins only from releases.
- **Agent breakage.** Runbooks, MCP and recipes rely on ids and `ui.set` keys. Mitigation: AV400 and AV401 first, so
  the contract moves before the UI.
- **Losing behaviour in the re-home.** The Malayalam TTS styles, strict check, publishing and Program tools are the
  riskiest. Mitigation: AV403's models carry the logic, and wave C needs the user's hand check.
- **Build and disk cost.** Mitigation: AV402's single test binary, plus the spike's measurements before any "go".
- **Engine API gap larger than the 40–50 estimate** (a grep heuristic). The spike's compile gives the real list.
- **App identity and packaging.** Checked in the spike.
- **Unknowns to settle in the spike:**
  - whether the framework allows app-defined icons and custom form content (Showcase and Templates thumbnail grids);
  - whether the control wire format matches byte for byte after `auth`;
  - `winprint`'s licence.
