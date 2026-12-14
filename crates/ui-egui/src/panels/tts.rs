//! Text to Speech panel: write what the narrator says, pick a language, voice, vocal pitch, delivery and pace,
//! hear it, and save it as a narration clip. Selecting a narration clip on the timeline loads its
//! script and settings here (and brings the panel forward), and Save regenerates it in place.
//! Every action is a `tts.*` command, so the panel, MCP and the control channel share one path.
//!
//! Synthesis runs as a background job (`tts.render`); when it finishes, the panel runs the action
//! (preview, create or edit), which then uses the cached audio, so the window never stalls. The
//! natural voices need a one-time download that the user confirms in the panel (size, source,
//! licence); it runs as a job with progress and Cancel.
//!
//! This file only draws and plays the preview on the app's audio output: the draft, the commands
//! and the jobs are the model's ([`crate::models::tts`]).
//!
//! Automation ids: `tts.language`, `tts.voice`, `tts.hearVoice`, `tts.advanced` (twirl),
//! `tts.pitch`, `tts.delivery` (Emotion), `tts.pace`, `tts.numbers` (a Malayalam script),
//! `tts.temperature`, `tts.emphasis`, `tts.speed`, `tts.expressiveness`, `tts.samplerReset`, `tts.insertTag` (a cloned
//! voice reading a Malayalam script), `tts.text`, `tts.addPause`, `tts.preview`, `tts.save`, `tts.new`,
//! `tts.download`, `tts.download.confirm`, `tts.download.cancel`, `tts.cloneOpen` (twirl),
//! `tts.cloneEngine`, `tts.cloneModel`, `tts.cloneName`, `tts.cloneConsent`, `tts.clone`,
//! `tts.cloneDownload.confirm`, `tts.cloneDownload.cancel`.
//!
//! **Cloned voices** (`clone:<name>`) are listed in the voice menu, with how each was made
//! (natural or timbre only, model and quality) under the menu when one is chosen. "Clone a voice"
//! makes one from the speech in the selected clips (`tts.cloneVoice`, a background job) once the
//! user has named it and confirmed it is their own voice or that the speaker agreed. It offers
//! the engine — *Natural* (VoxCPM: the model speaks in the speaker's own voice, accent and rhythm
//! included; VoxCPM1.5 faster, VoxCPM2 best quality) or *Fast* (OpenVoice: a Kokoro voice
//! re-voiced, timbre only) — and the chosen model's one-time download, confirmed in the panel
//! with its size, source and licence, with progress and Cancel.
//!
//! **Emotion** (Advanced; a narration's delivery) is the feeling a line is spoken with — warm,
//! excited, amazed, curious, calm, dramatic, conversational, or plain. The natural cloned voices
//! are asked for it; the other voices read plainly, and the menu says so. A cloned voice reading a
//! Malayalam script reads after its reference for that emotion (its **voice style**; the panel
//! says which references the voice has and which one the emotion reads after) with the emotion's
//! **Temperature**, **Emphasis**, **Speed** and **Expressiveness**, which the sliders override ("Use the emotion's
//! preset" goes back); **Insert tag** adds `[excited]`, `[calm]`, … `[breath]` to the script.

use egui::{Align2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use filmcraft_project::{Delivery, NumberStyle, VocalPitch};
use serde_json::Value;

use crate::FilmcraftApp;
use crate::icons::{self, Icon};
use crate::models::tts::{self as model, ENGINE_NATURAL, ENGINE_TIMBRE, Event, Knob};
use crate::theme::Tokens;

const PAD: f32 = 14.0;
const FOOTER_H: f32 = 48.0;

/// Do what the model asked: say something, or play the preview and say what the check found.
fn apply(app: &mut FilmcraftApp, event: Event) {
    match event {
        Event::Status(s) => app.ui.status = s,
        Event::Play { check } => {
            let played = app.play_tts_preview().map(|_| ());
            if let Some(s) = model::played(played, check) {
                app.ui.status = s;
            }
        }
    }
}

/// Load the selected narration clip into the draft when the selection moves to a different one,
/// and bring the panel forward. Runs every frame, also when the panel is hidden; it also finishes
/// a pending action whose synthesis job is done.
pub fn follow_selection(app: &mut FilmcraftApp) {
    for event in model::poll(&mut app.session, &mut app.ui.tts) {
        apply(app, event);
    }
    if model::follow_selection(&app.session, &mut app.ui.tts) {
        app.show_panel(crate::dock::PanelKind::TextToSpeech);
    }
}

/// What the panel asked for this frame (run after the widgets, when the draft is not borrowed).
enum Action {
    Run(&'static str, Value, bool),
    New,
    Download,
    CancelDownload,
    /// Clone a voice named this from the selected clips.
    Clone(String),
    /// Download this cloning model (confirmed).
    DownloadCloneModel(String),
    CancelCloneJob,
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let painter = ui.painter().clone();
    painter.rect_filled(rect, 0.0, t.panel_bg);
    let models = filmcraft_engine::transcript::models_dir();
    let voices = filmcraft_tts::voices_in(models.as_deref());
    let installed = model::natural_installed_in(models.as_deref());
    let busy = app.ui.tts.busy();
    let download = model::download_progress(&app.session, &app.ui.tts);
    let editing = app.ui.tts.editing();
    // the clone section's job (read before the draft is borrowed)
    let clone_progress = model::clone_progress(&app.session, &app.ui.tts);
    let mut actions: Vec<Action> = Vec::new();
    let auto = &mut app.auto;
    let d = &mut app.ui.tts;

    let body = Rect::from_min_max(pos2(rect.min.x + PAD, rect.min.y + 8.0), pos2(rect.max.x - PAD, rect.max.y - FOOTER_H));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).id_salt("tts-body"));
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut child, |ui| {
        ui.set_max_width(ui.available_width() - 6.0);
        let w = ui.available_width();
        // mode line: editing a clip, or writing a new narration
        ui.horizontal(|ui| {
            let mode = if editing.is_some() { tl!("Editing the selected narration") } else { tl!("New narration") };
            ui.label(egui::RichText::new(mode).color(t.text_dim).size(11.5));
            if editing.is_some() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let b = ui.small_button(tl!("New"));
                    auto.add("tts.new", visible(ui, b.rect), tl!("New narration"));
                    if b.clicked() {
                        actions.push(Action::New);
                    }
                });
            }
        });
        ui.add_space(6.0);
        // the language spoken (not the interface's)
        let language = crate::i18n::tr_ctx("speech", "Language");
        label(ui, &t, language);
        let cb = egui::ComboBox::from_id_salt("tts-language").selected_text(model::language_name(&d.language)).width(w).show_ui(ui, |ui| {
            for (id, name) in filmcraft_tts::LANGUAGES {
                if ui.selectable_label(d.language == *id, crate::i18n::t(name)).clicked() {
                    d.language = id.to_string();
                }
            }
        });
        auto.add("tts.language", visible(ui, cb.response.rect), language);
        ui.add_space(10.0);
        label(ui, &t, tl!("Voice"));
        let cloned_list = filmcraft_engine::voice_clone::cloned_json();
        let cloned = model::cloned_voices(&cloned_list);
        let cb = egui::ComboBox::from_id_salt("tts-voice").selected_text(model::voice_name(&voices, &cloned, &d.voice)).width(w).show_ui(ui, |ui| {
            if !cloned.is_empty() {
                ui.label(egui::RichText::new(tl!("Your cloned voices")).color(t.text_faint).size(11.0));
                for c in &cloned {
                    if ui.selectable_label(d.voice == c.id, &c.name).on_hover_text(&c.summary).clicked() {
                        d.voice = c.id.clone();
                    }
                }
            }
            for (engine, heading) in [("neural", tl!("Natural voices")), ("basic", tl!("Basic voices (built in)"))] {
                ui.label(egui::RichText::new(heading).color(t.text_faint).size(11.0));
                for v in model::voices_of(&voices, &d.language, engine) {
                    let r = ui.selectable_label(d.voice == v.id, model::voice_label(v)).on_hover_text(v.description);
                    if r.clicked() {
                        d.voice = v.id.to_string();
                    }
                }
            }
        });
        auto.add("tts.voice", visible(ui, cb.response.rect), tl!("Voice"));
        if let Some(c) = cloned.iter().find(|c| c.id == d.voice) {
            ui.label(egui::RichText::new(&c.summary).color(t.text_faint).size(11.0));
        }
        // clone a voice from the selected clip
        ui.add_space(4.0);
        let twirl = ui.add(
            egui::Label::new(
                egui::RichText::new(format!("{} {}", if d.clone_open { "▾" } else { "▸" }, tl!("Clone a voice"))).color(t.text_dim).size(11.5),
            )
            .sense(Sense::click()),
        );
        auto.add("tts.cloneOpen", visible(ui, twirl.rect), tl!("Clone a voice"));
        if twirl.clicked() {
            d.clone_open = !d.clone_open;
        }
        if d.clone_open {
            let models = filmcraft_engine::voice_clone::models_json();
            let model_id = d.clone_model_id();
            let chosen = model::clone_model(&models, &model_id);
            egui::Frame::new().fill(t.field_bg).stroke(egui::Stroke::new(1.0, t.field_border)).corner_radius(4.0).inner_margin(8.0).show(ui, |ui| {
                ui.set_width(w - 18.0);
                let (natural, fast) = (tl!("Natural: your accent and rhythm"), tl!("Fast: timbre only"));
                let cb = egui::ComboBox::from_id_salt("tts-clone-engine")
                    .selected_text(if d.timbre_only() { fast } else { natural })
                    .width(w - 18.0)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(!d.timbre_only(), natural)
                            .on_hover_text(tl!("VoxCPM speaks directly in the cloned voice: timbre, accent, rhythm and delivery."))
                            .clicked()
                        {
                            d.choose_clone_engine(ENGINE_NATURAL);
                        }
                        if ui
                            .selectable_label(d.timbre_only(), fast)
                            .on_hover_text(tl!(
                                "A natural Kokoro voice re-voiced into the cloned timbre (OpenVoice). Faster; the accent and rhythm stay Kokoro's."
                            ))
                            .clicked()
                        {
                            d.choose_clone_engine(ENGINE_TIMBRE);
                        }
                    });
                auto.add("tts.cloneEngine", visible(ui, cb.response.rect), tl!("Cloning engine"));
                if !d.timbre_only() {
                    let named = model::clone_model(&models, &d.clone_model);
                    let current = if named.id.is_empty() { d.clone_model.clone() } else { named.name };
                    let cb = egui::ComboBox::from_id_salt("tts-clone-model").selected_text(current).width(w - 18.0).show_ui(ui, |ui| {
                        for m in model::natural_models(&models) {
                            if ui.selectable_label(d.clone_model == m.id, m.label()).on_hover_text(&m.description).clicked() {
                                d.choose_clone_model(m.id);
                            }
                        }
                    });
                    auto.add("tts.cloneModel", visible(ui, cb.response.rect), tl!("Cloning model"));
                }
                let hint = if d.timbre_only() {
                    tl!("Uses the speech in the selected clip (3 s or more). The timbre is copied; the accent and rhythm are the natural voice's.")
                } else {
                    tl!(
                        "Uses the best 10–25 s of speech in the selected clip. The voice speaks with your timbre, accent and rhythm; a clear recording works best."
                    )
                };
                ui.label(egui::RichText::new(hint).color(t.text_dim).size(11.0));
                let name = ui.add(egui::TextEdit::singleline(&mut d.clone_name).hint_text(tl!("Name, e.g. My voice")).desired_width(w - 18.0));
                auto.add("tts.cloneName", visible(ui, name.rect), tl!("Cloned voice name"));
                let consent = ui.checkbox(&mut d.clone_consent, tl!("This is my voice, or the speaker agreed to it being cloned"));
                auto.add("tts.cloneConsent", visible(ui, consent.rect), tl!("Consent to clone"));
                let running = d.clone_job.is_some();
                if let Some((frac, status, _)) = clone_progress.clone().filter(|(_, _, download)| *download) {
                    // the model download in progress
                    ui.label(egui::RichText::new(status).color(t.text).size(11.5));
                    ui.add(egui::ProgressBar::new(frac).show_percentage());
                    let b = ui.small_button(tl!("Cancel"));
                    auto.add("tts.cloneDownload.cancel", visible(ui, b.rect), tl!("Cancel download"));
                    if b.clicked() {
                        actions.push(Action::CancelCloneJob);
                    }
                } else if !chosen.installed && d.clone_confirm && !running {
                    let (ask, from) = chosen.ask();
                    ui.label(egui::RichText::new(ask).color(t.text).size(12.0).strong());
                    ui.label(egui::RichText::new(from).color(t.text_dim).size(11.0));
                    ui.horizontal(|ui| {
                        let ok = ui.button(tl!("Download"));
                        auto.add("tts.cloneDownload.confirm", visible(ui, ok.rect), tl!("Download cloning model"));
                        if ok.clicked() {
                            actions.push(Action::DownloadCloneModel(model_id.clone()));
                        }
                        if ui.button(tl!("Cancel")).clicked() {
                            d.clone_confirm = false;
                        }
                    });
                } else {
                    let b = ui.add_enabled(d.can_clone() || (!chosen.installed && !running), egui::Button::new(model::clone_button(d, &chosen)));
                    auto.add("tts.clone", visible(ui, b.rect), tl!("Clone a voice"));
                    if b.clicked() {
                        if chosen.installed {
                            actions.push(Action::Clone(d.clone_name.trim().to_string()));
                        } else {
                            d.clone_confirm = true;
                        }
                    }
                    if let (true, Some((_, status, _))) = (running, &clone_progress) {
                        ui.label(egui::RichText::new(status).color(t.text_dim).size(11.0));
                    }
                }
            });
        }
        if d.natural_voice() && !installed {
            ui.add_space(6.0);
            egui::Frame::new().fill(t.field_bg).stroke(egui::Stroke::new(1.0, t.field_border)).corner_radius(4.0).inner_margin(8.0).show(ui, |ui| {
                ui.set_width(w - 18.0);
                match &download {
                    Some((frac, status)) => {
                        ui.label(egui::RichText::new(status).color(t.text).size(11.5));
                        ui.add(egui::ProgressBar::new(*frac).show_percentage());
                        let b = ui.small_button(tl!("Cancel"));
                        auto.add("tts.download.cancel", visible(ui, b.rect), tl!("Cancel download"));
                        if b.clicked() {
                            actions.push(Action::CancelDownload);
                        }
                    }
                    None if d.confirm_download => {
                        let (ask, from) = model::voices_download_ask();
                        ui.label(egui::RichText::new(ask).color(t.text).size(12.0).strong());
                        ui.label(egui::RichText::new(from).color(t.text_dim).size(11.0));
                        ui.horizontal(|ui| {
                            let ok = ui.button(tl!("Download"));
                            auto.add("tts.download.confirm", visible(ui, ok.rect), tl!("Download"));
                            let no = ui.button(tl!("Cancel"));
                            if ok.clicked() {
                                actions.push(Action::Download);
                            }
                            if no.clicked() {
                                d.confirm_download = false;
                            }
                        });
                    }
                    None => {
                        ui.label(egui::RichText::new(tl!("Natural voices need a one-time download.")).color(t.text).size(11.5));
                        let b = ui.button(model::voices_download_button());
                        auto.add("tts.download", visible(ui, b.rect), tl!("Download natural voices"));
                        if b.clicked() {
                            d.confirm_download = true;
                        }
                    }
                }
            });
        }
        let voice_ready = !d.natural_voice() || installed;
        ui.add_space(4.0);
        let (r, resp) = ui.allocate_exact_size(vec2(130.0, 22.0), Sense::click());
        let col = if resp.hovered() { t.accent_hover } else { t.accent };
        icons::paint(ui.painter(), Rect::from_center_size(pos2(r.min.x + 8.0, r.center().y), vec2(14.0, 14.0)), Icon::Play, col);
        ui.painter().text(pos2(r.min.x + 22.0, r.center().y), Align2::LEFT_CENTER, tl!("Hear this voice"), Tokens::semibold(12.0), col);
        auto.add("tts.hearVoice", visible(ui, r), tl!("Hear this voice"));
        if resp.clicked() && voice_ready && !busy {
            actions.push(Action::Run("tts.preview", d.sample_params(), true));
        }
        ui.add_space(8.0);
        let (hr, open) = crate::widgets::section_header(ui, egui::Id::new("tts-advanced"), tl!("Advanced"), d.advanced_open, &t, true);
        auto.add("tts.advanced", visible(ui, hr.rect), tl!("Advanced"));
        d.advanced_open = open;
        if open {
            ui.add_space(4.0);
            // pitch and delivery side by side, so the script box keeps its place
            let half = ((w - 8.0) / 2.0).max(60.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(half);
                    label(ui, &t, tl!("Vocal pitch"));
                    let cb = egui::ComboBox::from_id_salt("tts-pitch").selected_text(model::pitch_name(d.pitch)).width(half).show_ui(ui, |ui| {
                        for p in VocalPitch::ALL {
                            if ui.selectable_label(d.pitch == p, model::pitch_name(p)).clicked() {
                                d.pitch = p;
                            }
                        }
                    });
                    auto.add("tts.pitch", visible(ui, cb.response.rect), tl!("Vocal pitch"));
                });
                ui.vertical(|ui| {
                    ui.set_width(half);
                    label(ui, &t, tl!("Emotion"));
                    // natural cloned voices take it: in English (VoxCPM2) and in Malayalam (IndicF5)
                    let cb = egui::ComboBox::from_id_salt("tts-delivery").selected_text(model::delivery_name(d.delivery)).width(half).show_ui(ui, |ui| {
                        for v in Delivery::ALL {
                            if ui.selectable_label(d.delivery == v, model::delivery_name(v)).clicked() {
                                d.delivery = v;
                            }
                        }
                    });
                    let r = cb.response.on_hover_text(model::delivery_hint(&cloned_list, d));
                    auto.add("tts.delivery", visible(ui, r.rect), tl!("Emotion"));
                });
            });
            ui.add_space(10.0);
            label(ui, &t, tl!("Pace"));
            ui.spacing_mut().slider_width = w - 56.0;
            let s = ui.add(egui::Slider::new(&mut d.pace, filmcraft_tts::MIN_PACE..=filmcraft_tts::MAX_PACE).step_by(0.05).fixed_decimals(2).suffix("×"));
            auto.add("tts.pace", visible(ui, s.rect), tl!("Pace"));
            let (r, _) = ui.allocate_exact_size(vec2(w - 56.0, 14.0), Sense::hover());
            for (x, l) in [(0.0, "0.5×"), (1.0 / 3.0, "1×"), (1.0, "2×")] {
                let px = r.min.x + 6.0 + (r.width() - 12.0) * x;
                ui.painter().text(pos2(px, r.center().y), Align2::CENTER_CENTER, l, Tokens::ui(10.5), t.text_faint);
            }
            // a Malayalam script: how its digits are said
            if d.malayalam_script() {
                ui.add_space(10.0);
                label(ui, &t, tl!("Numbers"));
                let cb = egui::ComboBox::from_id_salt("tts-numbers").selected_text(model::numbers_name(d.numbers)).width(half).show_ui(ui, |ui| {
                    for n in NumberStyle::ALL {
                        if ui.selectable_label(d.numbers == n, model::numbers_name(n)).clicked() {
                            d.numbers = n;
                        }
                    }
                });
                let r = cb.response.on_hover_text(tl!(
                    "How digits are said in Malayalam: years, prices and numbers from 100 up in English words (2021: twenty twenty-one), as Malayali creators say them, or every number in Malayalam words"
                ));
                auto.add("tts.numbers", visible(ui, r.rect), tl!("Numbers"));
            }
            // a cloned voice reading Malayalam: its voice styles and IndicF5's sampler
            if d.malayalam() {
                ui.add_space(10.0);
                label(ui, &t, tl!("Voice style"));
                let have = model::voice_styles(&cloned_list, &d.voice);
                let r = ui.label(egui::RichText::new(model::style_line(d, &have)).color(t.text_dim).size(11.0));
                r.on_hover_text(tl!(
                    "Add a style reference with `filmcraft-cli voice style set` (tts.voiceStyles): an excited or calm stretch of the speaker's own Malayalam. A style without one reads after the nearest the voice has (amazed → excited → conversational, dramatic → calm → warm), else the main reference."
                ));
                ui.spacing_mut().slider_width = w - 56.0;
                for knob in Knob::ALL {
                    ui.label(egui::RichText::new(knob.label(d)).color(t.text).size(11.5));
                    let now = knob.now(d);
                    let (lo, hi) = knob.range();
                    let mut v = now;
                    let r = ui.add(egui::Slider::new(&mut v, lo..=hi).step_by(0.01).fixed_decimals(2)).on_hover_text(knob.hint());
                    // a value the user moved (the slider also snaps a preset's f32 to its grid,
                    // which is no change)
                    if r.changed() {
                        knob.moved(d, now, v);
                    }
                    auto.add(knob.id(), visible(ui, r.rect), knob.name());
                }
                ui.horizontal(|ui| {
                    let b = ui.add_enabled(d.sampler_set(), egui::Button::new(tl!("Use the emotion's preset")).small());
                    auto.add("tts.samplerReset", visible(ui, b.rect), tl!("Use the emotion's preset"));
                    if b.clicked() {
                        d.reset_sampler();
                    }
                    let cb = egui::ComboBox::from_id_salt("tts-insert-tag").selected_text(tl!("Insert tag")).width(110.0).show_ui(ui, |ui| {
                        for tag in model::style_tags() {
                            if ui.selectable_label(false, format!("[{tag}]")).clicked() {
                                d.insert_tag(tag);
                            }
                        }
                    });
                    let r = cb.response.on_hover_text(tl!(
                        "[excited] … [calm] … switch the voice style for the sentences after the tag; [plain] goes back; [breath] is a short pause of room tone. Tags are not read aloud."
                    ));
                    auto.add("tts.insertTag", visible(ui, r.rect), tl!("Insert style tag"));
                });
            }
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(tl!("Text")).color(t.text).size(12.5).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (ir, i) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                icons::paint(ui.painter(), ir, Icon::Info, t.text_faint);
                i.on_hover_text(tl!("Add pause inserts [pause 1s]. Change the number for a longer or shorter pause, e.g. [pause 500ms] or [pause 2s]."));
                let b = ui.small_button(tl!("Add pause"));
                auto.add("tts.addPause", visible(ui, b.rect), tl!("Add pause"));
                if b.clicked() {
                    d.add_pause();
                }
            });
        });
        ui.add_space(4.0);
        let te = egui::TextEdit::multiline(&mut d.text)
            .hint_text(tl!("Type what you want the voice to say"))
            .desired_width(w)
            .desired_rows(8)
            .char_limit(filmcraft_tts::MAX_TEXT_BYTES);
        let r = ui.add(te);
        auto.add("tts.text", visible(ui, r.rect), tl!("Text"));
    });

    // footer: Preview | Save
    let fy = rect.max.y - FOOTER_H + 10.0;
    let half = (rect.width() - PAD * 2.0 - 10.0) / 2.0;
    let can_say = d.can_say(installed);
    let pr = Rect::from_min_size(pos2(rect.min.x + PAD, fy), vec2(half, 28.0));
    if button(ui, &t, pr, Icon::Play, if busy { tl!("Synthesizing…") } else { tl!("Preview") }, false, can_say, "tts-preview").clicked() && can_say {
        actions.push(Action::Run("tts.preview", d.params(), true));
    }
    auto.add("tts.preview", pr, tl!("Preview"));
    let sr = Rect::from_min_size(pos2(pr.max.x + 10.0, fy), vec2(half, 28.0));
    let can_save = can_say && app.session.active_sequence().is_some();
    if button(ui, &t, sr, Icon::Plus, if editing.is_some() { tl!("Save") } else { tl!("Add to timeline") }, true, can_save, "tts-save").clicked() && can_save {
        let (cmd, p) = d.save();
        actions.push(Action::Run(cmd, p, false));
    }
    auto.add("tts.save", sr, tl!("Save"));

    for a in actions {
        match a {
            Action::New => model::new_narration(&mut app.session, &mut app.ui.tts),
            Action::Run(cmd, p, play) => {
                let event = model::start(&mut app.session, &mut app.ui.tts, cmd, p, play);
                apply(app, event);
            }
            Action::Download => {
                if let Some(e) = model::download_voices(&mut app.session, &mut app.ui.tts) {
                    app.ui.status = e;
                }
            }
            Action::Clone(name) => app.ui.status = model::clone_voice(&mut app.session, &mut app.ui.tts, &name),
            Action::DownloadCloneModel(m) => {
                if let Some(e) = model::download_clone_model(&mut app.session, &mut app.ui.tts, &m) {
                    app.ui.status = e;
                }
            }
            Action::CancelCloneJob => model::cancel_clone_job(&app.session, &app.ui.tts),
            Action::CancelDownload => model::cancel_download(&app.session, &app.ui.tts),
        }
    }
}

/// The part of `r` the scroll area shows (what a click can reach).
fn visible(ui: &egui::Ui, r: Rect) -> Rect {
    r.intersect(ui.clip_rect())
}

fn label(ui: &mut egui::Ui, t: &Tokens, text: &str) {
    ui.label(egui::RichText::new(text).color(t.text).size(12.5).strong());
    ui.add_space(2.0);
}

#[allow(clippy::too_many_arguments)]
fn button(ui: &mut egui::Ui, t: &Tokens, r: Rect, icon: Icon, text: &str, primary: bool, active: bool, id: &str) -> egui::Response {
    let resp = ui.interact(r, egui::Id::new(id), Sense::click());
    let p = ui.painter();
    let (bg, fg) = match (primary, active) {
        (true, true) => (if resp.hovered() { t.accent_hover } else { t.accent }, egui::Color32::WHITE),
        (_, false) => (t.field_bg, t.text_faint),
        (false, true) => (if resp.hovered() { t.hover } else { t.field_bg }, t.text),
    };
    p.rect_filled(r, 4.0, bg);
    if !primary {
        p.rect_stroke(r, 4.0, Stroke::new(1.0, t.field_border), StrokeKind::Inside);
    }
    let g = p.layout_no_wrap(text.to_string(), Tokens::semibold(12.5), fg);
    let total = 18.0 + g.size().x;
    let x0 = r.center().x - total / 2.0;
    icons::paint(p, Rect::from_center_size(pos2(x0 + 7.0, r.center().y), vec2(14.0, 14.0)), icon, fg);
    p.galley(pos2(x0 + 18.0, r.center().y - g.size().y / 2.0), g, fg);
    resp
}
