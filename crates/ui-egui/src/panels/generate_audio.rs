//! Generate Audio panel: make sound effects and music beds in the app — a whoosh, an impact, a
//! riser, a drone, or music — and add them at the playhead. Sound effects are synthesized
//! (oscillators, noise, filters); every cue is written as a WAV file in a `Generated Audio` folder
//! beside the project and placed on a free audio track as one undo step (`audio.generate`, the
//! same command agents and the CLI use).
//!
//! **Find music by feel** (Sound ▸ Music): pick a mood and a genre (or one of the styles that fit
//! them, from `music.suggest`), the energy, length, tempo and key; Preview renders it in the
//! background and plays it (`music.preview`); Regenerate hears another variation; each stem
//! (drums, bass, melody, pad) can be muted or rebalanced, or placed on its own track; Add at
//! playhead places exactly what was heard. Instruments: the built-in oscillator voices, or a
//! SoundFont — GeneralUser GS, downloaded once after the user read its licence and agreed
//! (`music.downloadSoundfont`), or the user's own `.sf2` (`music.useSoundfont`). When the ACE-Step
//! neural model is installed, the Engine menu also offers it (`music.generateNeural`: a description,
//! rendered in the background and placed when ready).
//!
//! The same settings and seed always give the same sound; "New variation" picks another seed.
//!
//! This file only draws and plays the preview on the app's audio output: the draft, the commands
//! and the jobs are the model's ([`crate::models::generate_audio`]).
//!
//! Automation ids: `generateAudio.kind`, `generateAudio.length`, `generateAudio.intensity` (Energy
//! for music), `generateAudio.mood`, `generateAudio.key`, `generateAudio.tempo`,
//! `generateAudio.variation`, `generateAudio.add`; music: `generateAudio.engine`,
//! `generateAudio.genre`, `generateAudio.style.1`…`3`, `generateAudio.preview`,
//! `generateAudio.regenerate`, `generateAudio.stem.<drums|bass|melody|pad>.mute`,
//! `generateAudio.stem.<…>.level`, `generateAudio.stems`, `generateAudio.instruments`,
//! `generateAudio.soundfont.get`, `generateAudio.soundfont.confirm`,
//! `generateAudio.soundfont.cancel`, `generateAudio.soundfont.path`, `generateAudio.soundfont.use`,
//! `generateAudio.prompt` (neural).

use egui::{Rect, pos2};
use filmcraft_audio_dsp::music::{Genre, Stem, Style};
use filmcraft_audio_dsp::synth::{Kind, Mood};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::models::generate_audio::{
    self as model, ENGINE_NEURAL, ENGINE_PROCEDURAL, Event, GenerateAudioDraft, KEYS, LEVEL_DB, NEURAL_SECONDS, genre_name, mood_name,
};

const PAD: f32 = 14.0;
const FOOTER_H: f32 = 48.0;

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Whoosh => tl!("Whoosh"),
        Kind::Impact => tl!("Impact"),
        Kind::Riser => tl!("Riser"),
        Kind::Swish => tl!("Swish"),
        Kind::Chime => tl!("Chime"),
        Kind::Shutter => tl!("Shutter"),
        // "Pop" is also a text animation and a music genre: its own context
        Kind::Pop => crate::i18n::tr_ctx("sound effect", "Pop"),
        Kind::Thump => tl!("Thump"),
        Kind::Drone => tl!("Drone"),
        Kind::EngineRev => tl!("Engine Rev"),
        Kind::EngineLaunch => tl!("Engine Launch"),
        Kind::EngineFlyby => tl!("Engine Fly-by"),
        Kind::Music => tl!("Music"),
    }
}

fn kind_hint(k: Kind) -> &'static str {
    match k {
        Kind::Whoosh => tl!("A swept noise pass for transitions and fast moves."),
        Kind::Impact => tl!("A cinematic hit: a sub boom, a crack and a long tail."),
        Kind::Riser => tl!("Tension that builds to a cut and stops dead."),
        Kind::Swish => tl!("A soft, short brush of air: a gentler transition sound than the whoosh."),
        Kind::Chime => tl!("A soft bell on the key's tonic and fifth, for a new chapter or a reveal."),
        Kind::Shutter => tl!("A camera shutter: two quick mechanical clicks with a tiny metallic ring, for a snap cut or a photo."),
        Kind::Pop => tl!("A soft bubble pop, for a quick cut, a sticker or a reveal."),
        Kind::Thump => tl!("A soft, warm low hit: shorter than the impact, with no sub-bass boom."),
        Kind::Drone => tl!("A low, slowly moving chord under a scene."),
        Kind::EngineRev => tl!("A car engine blipped twice from idle, crackling as the revs fall."),
        Kind::EngineLaunch => tl!("A car engine on its launch limiter, launched and pulled through two gear changes."),
        Kind::EngineFlyby => tl!("A car passing flat out from left to right, its pitch falling as it goes by."),
        Kind::Music => tl!(
            "Music arranged to the exact length and ending on a bar: drums, bass, melody and pads in sections, at -20 LUFS so it sits under a voice. Find it by feel, preview it, then add it."
        ),
    }
}

/// A stem's name, translated.
fn stem_name(s: Stem) -> &'static str {
    match s {
        Stem::Drums => tl!("Drums"),
        // "Bass" is also an equalizer band: its own context
        Stem::Bass => crate::i18n::tr_ctx("music stem", "Bass"),
        Stem::Melody => tl!("Melody"),
        Stem::Pad => tl!("Pad"),
    }
}

/// What the panel asked for this frame (run after the widgets, when the draft is not borrowed).
enum Action {
    Add,
    Preview,
    StopPreview,
    UseSoundfont(String),
    DownloadSoundfont,
    CancelJob(u64),
}

/// Follow the panel's jobs ([`model::poll_jobs`]): play a preview when it is ready, report
/// downloads and generations.
fn poll(app: &mut FilmcraftApp) {
    for event in model::poll_jobs(&app.session, &mut app.ui.generate_audio) {
        apply(app, event);
    }
    model::end_preview_if_over(&mut app.ui.generate_audio);
}

/// Do what the model asked: say something, or play the latest preview and say what it is.
fn apply(app: &mut FilmcraftApp, event: Event) {
    match event {
        Event::Status(status) => app.ui.status = status,
        Event::Play { what, warning } => {
            let played = app.play_music_preview();
            app.ui.status = model::played(&mut app.ui.generate_audio, played, &what, warning);
        }
    }
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    poll(app);
    model::refresh(&mut app.session, &mut app.ui.generate_audio);
    let t = app.tokens;
    ui.painter().rect_filled(rect, 0.0, t.panel_bg);
    let has_seq = app.session.active_sequence().is_some();
    let progress = |id: Option<u64>| id.and_then(|j| model::job_progress(&app.session, j));
    let (font_dl, preview_busy, neural_busy) =
        (progress(app.ui.generate_audio.soundfont_job), app.ui.generate_audio.preview_job, progress(app.ui.generate_audio.neural_job));
    let mut actions: Vec<Action> = Vec::new();
    let auto = &mut app.auto;
    let d = &mut app.ui.generate_audio;
    let body = Rect::from_min_max(pos2(rect.min.x + PAD, rect.min.y + 8.0), pos2(rect.max.x - PAD, rect.max.y - FOOTER_H));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).id_salt("generate-audio-body"));
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut child, |ui| {
        ui.set_max_width(ui.available_width() - 6.0);
        let w = ui.available_width();
        let label = |ui: &mut egui::Ui, text: &str| {
            ui.label(egui::RichText::new(text).color(t.text).size(12.5).strong());
            ui.add_space(2.0);
        };
        label(ui, tl!("Sound"));
        let kind = d.kind();
        let cb = egui::ComboBox::from_id_salt("generate-audio-kind").selected_text(kind_name(kind)).width(w).show_ui(ui, |ui| {
            for k in Kind::ALL {
                if ui.selectable_label(k == kind, kind_name(k)).on_hover_text(kind_hint(k)).clicked() {
                    d.choose_kind(k);
                }
            }
        });
        auto.add("generateAudio.kind", visible(ui, cb.response.rect), tl!("Sound"));
        let kind = d.kind();
        ui.label(egui::RichText::new(kind_hint(kind)).color(t.text_dim).size(11.0));
        if kind == Kind::Music {
            music_section(ui, d, auto, &t, w, &mut actions, MusicJobs { font: font_dl.clone(), preview: preview_busy, neural: neural_busy.clone() });
            return;
        }
        ui.add_space(10.0);
        label(ui, tl!("Length"));
        ui.spacing_mut().slider_width = w - 70.0;
        let s = ui.add(egui::Slider::new(&mut d.seconds, 0.2..=kind.max_seconds()).logarithmic(true).max_decimals(1).suffix(" s"));
        auto.add("generateAudio.length", visible(ui, s.rect), tl!("Length"));
        ui.add_space(10.0);
        label(ui, tl!("Intensity"));
        let s = ui.add(egui::Slider::new(&mut d.intensity, 0.0..=1.0).fixed_decimals(2));
        auto.add("generateAudio.intensity", visible(ui, s.rect), tl!("Intensity"));
        if kind == Kind::Drone {
            ui.add_space(10.0);
            label(ui, tl!("Key"));
            key_combo(ui, d, auto, w);
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let b = ui.button(tl!("New variation"));
            auto.add("generateAudio.variation", visible(ui, b.rect), tl!("New variation"));
            if b.clicked() {
                d.new_variation();
            }
            let note = match d.seed {
                Some(s) => tlf!("variation {n}", n = s),
                None => tl!("each cue a new variation").into(),
            };
            ui.label(egui::RichText::new(note).color(t.text_faint).size(11.0));
        });
    });
    // footer: Add at playhead
    let neural = d.neural_active();
    let fy = rect.max.y - FOOTER_H + 10.0;
    let r = Rect::from_min_size(pos2(rect.min.x + PAD, fy), egui::vec2(rect.width() - PAD * 2.0, 28.0));
    let text = if neural { tl!("Generate and add at playhead") } else { tl!("Add at playhead") };
    let b = ui.put(r, egui::Button::new(egui::RichText::new(text).strong()).fill(if has_seq { t.accent } else { t.field_bg }));
    app.auto.add("generateAudio.add", r, tl!("Add at playhead"));
    if b.clicked() && has_seq {
        actions.push(Action::Add);
    }
    if !has_seq {
        b.on_hover_text(tl!("Open a sequence first"));
    }
    for a in actions {
        run(app, a);
    }
}

/// Jobs the music section shows.
struct MusicJobs {
    font: Option<(f32, String)>,
    preview: Option<u64>,
    neural: Option<(f32, String)>,
}

fn key_combo(ui: &mut egui::Ui, d: &mut GenerateAudioDraft, auto: &mut crate::automation::Registry, w: f32) {
    let cb = egui::ComboBox::from_id_salt("generate-audio-key").selected_text(d.key.clone()).width(w).show_ui(ui, |ui| {
        for k in KEYS {
            if ui.selectable_label(d.key == k, k).clicked() {
                d.key = k.into();
            }
        }
    });
    auto.add("generateAudio.key", visible(ui, cb.response.rect), tl!("Key"));
}

/// Find music by feel.
fn music_section(
    ui: &mut egui::Ui,
    d: &mut GenerateAudioDraft,
    auto: &mut crate::automation::Registry,
    t: &crate::theme::Tokens,
    w: f32,
    actions: &mut Vec<Action>,
    jobs: MusicJobs,
) {
    let label = |ui: &mut egui::Ui, text: &str| {
        ui.label(egui::RichText::new(text).color(t.text).size(12.5).strong());
        ui.add_space(2.0);
    };
    let neural_installed = d.neural_installed();
    if neural_installed {
        ui.add_space(10.0);
        label(ui, tl!("Engine"));
        let name = |e: &str| if e == ENGINE_NEURAL { tl!("ACE-Step 1.5 (neural, background)") } else { tl!("Procedural (instant, previewable)") };
        let cb = egui::ComboBox::from_id_salt("generate-audio-engine").selected_text(name(&d.engine)).width(w).show_ui(ui, |ui| {
            for e in [ENGINE_PROCEDURAL, ENGINE_NEURAL] {
                if ui.selectable_label(d.engine == e, name(e)).clicked() {
                    d.engine = e.into();
                }
            }
        });
        auto.add("generateAudio.engine", visible(ui, cb.response.rect), tl!("Engine"));
    }
    let neural = neural_installed && d.engine == ENGINE_NEURAL;

    ui.add_space(10.0);
    label(ui, tl!("Mood"));
    let current = d.mood();
    let cb = egui::ComboBox::from_id_salt("generate-audio-mood").selected_text(mood_name(current)).width(w).show_ui(ui, |ui| {
        for m in Mood::ALL {
            if ui.selectable_label(m == current, mood_name(m)).clicked() {
                d.choose_mood(m);
            }
        }
    });
    auto.add("generateAudio.mood", visible(ui, cb.response.rect), tl!("Mood"));
    ui.add_space(8.0);
    label(ui, tl!("Genre"));
    let g = d.genre();
    let gname = g.map_or_else(|| tlf!("Any ({genre})", genre = genre_name(Style::of(d.mood(), None).genre)), |g| genre_name(g).to_string());
    let cb = egui::ComboBox::from_id_salt("generate-audio-genre").selected_text(gname).width(w).show_ui(ui, |ui| {
        if ui.selectable_label(g.is_none(), tl!("Any (the mood's usual)")).clicked() {
            d.choose_genre(None);
        }
        for x in Genre::ALL {
            if ui.selectable_label(g == Some(x), genre_name(x)).clicked() {
                d.choose_genre(Some(x));
            }
        }
    });
    auto.add("generateAudio.genre", visible(ui, cb.response.rect), tl!("Genre"));

    if !d.cache.styles.is_empty() {
        ui.add_space(8.0);
        label(ui, tl!("Styles that fit"));
        let rows = d.cache.styles.clone();
        for (i, s) in rows.iter().enumerate() {
            let chosen = d.is_chosen_style(i, s);
            let mood = Mood::from_id(&s.mood).map_or_else(|| cap(&s.mood), |m| mood_name(m).to_string());
            let genre = Genre::parse(&s.genre).map_or_else(|| s.genre.clone(), |g| genre_name(g).to_string());
            let title = format!("{mood} · {genre} · {:.0} BPM", s.bpm);
            let r = ui.selectable_label(chosen, egui::RichText::new(title).size(12.0)).on_hover_text(tlf!("{feel}\nFor: {uses}", feel = s.feel, uses = s.uses));
            ui.label(egui::RichText::new(format!("{} — {}", s.feel, s.uses)).color(t.text_faint).size(10.5));
            auto.add(&format!("generateAudio.style.{}", i + 1), visible(ui, r.rect), &tlf!("Style {n}", n = i + 1));
            if r.clicked() {
                d.choose_style(s);
            }
        }
    }

    ui.add_space(10.0);
    label(ui, tl!("Energy"));
    ui.spacing_mut().slider_width = w - 70.0;
    let s = ui.add(egui::Slider::new(&mut d.intensity, 0.0..=1.0).fixed_decimals(2));
    auto.add("generateAudio.intensity", visible(ui, s.rect), tl!("Energy"));
    ui.add_space(8.0);
    label(ui, tl!("Length"));
    let range = if neural { NEURAL_SECONDS } else { 0.2..=Kind::Music.max_seconds() };
    let s = ui.add(egui::Slider::new(&mut d.seconds, range).logarithmic(true).max_decimals(1).suffix(" s"));
    auto.add("generateAudio.length", visible(ui, s.rect), tl!("Length"));
    ui.add_space(8.0);
    label(ui, tl!("Tempo"));
    let s = ui.add(egui::Slider::new(&mut d.bpm, 40.0..=200.0).step_by(1.0).suffix(" BPM"));
    auto.add("generateAudio.tempo", visible(ui, s.rect), tl!("Tempo"));
    ui.add_space(8.0);
    label(ui, tl!("Key"));
    key_combo(ui, d, auto, w);

    if neural {
        ui.add_space(10.0);
        label(ui, tl!("Description"));
        let hint = d.neural_prompt();
        let e = ui.add(egui::TextEdit::multiline(&mut d.prompt).hint_text(hint).desired_rows(2).desired_width(w - 4.0));
        auto.add("generateAudio.prompt", visible(ui, e.rect), tl!("Description"));
        ui.label(
            egui::RichText::new(tl!("ACE-Step renders in the background (seconds to a minute) and places the music at the playhead when it is ready."))
                .color(t.text_dim)
                .size(11.0),
        );
        if let Some((f, status)) = &jobs.neural {
            ui.label(egui::RichText::new(status).color(t.text).size(11.5));
            ui.add(egui::ProgressBar::new(*f).show_percentage());
        }
        return;
    }

    // preview / regenerate
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        let busy = jobs.preview.is_some();
        let text = if busy {
            tl!("Rendering…").to_string()
        } else if d.previewing {
            format!("■ {}", tl!("Stop"))
        } else {
            format!("▶ {}", tl!("Preview"))
        };
        let b = ui.add_enabled(!busy, egui::Button::new(text));
        auto.add("generateAudio.preview", visible(ui, b.rect), tl!("Preview"));
        if b.clicked() {
            actions.push(if d.previewing { Action::StopPreview } else { Action::Preview });
        }
        let b = ui.add_enabled(!busy, egui::Button::new(tl!("Regenerate")));
        auto.add("generateAudio.regenerate", visible(ui, b.rect), tl!("Regenerate"));
        if b.clicked() {
            d.new_variation();
            actions.push(Action::Preview);
        }
        let note = match d.seed {
            Some(s) => tlf!("variation {n}", n = s),
            None => tl!("a new variation").into(),
        };
        ui.label(egui::RichText::new(note).color(t.text_faint).size(11.0));
    });

    // stems
    ui.add_space(10.0);
    label(ui, tl!("Stems"));
    // a grid keeps the level sliders aligned whatever the stem names' widths
    egui::Grid::new("generate-audio-stems").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
        ui.spacing_mut().slider_width = (w - 170.0).max(60.0);
        for (i, stem) in Stem::ALL.iter().enumerate() {
            let id = stem.id();
            let mut on = !d.muted.get(i).copied().unwrap_or(false);
            let name = stem_name(*stem);
            let c = ui.checkbox(&mut on, egui::RichText::new(name).size(12.0));
            auto.add(&format!("generateAudio.stem.{id}.mute"), visible(ui, c.rect), &tlf!("{stem} on", stem = name));
            if let Some(m) = d.muted.get_mut(i) {
                *m = !on;
            }
            if let Some(level) = d.levels.get_mut(i) {
                if !level.is_finite() {
                    *level = 0.0;
                }
                let s = ui.add_enabled(on, egui::Slider::new(level, LEVEL_DB).step_by(0.5).suffix(" dB"));
                auto.add(&format!("generateAudio.stem.{id}.level"), visible(ui, s.rect), &tlf!("{stem} level", stem = name));
            }
            ui.end_row();
        }
    });
    let c = ui.checkbox(&mut d.stems, tl!("Place stems on their own tracks"));
    auto.add("generateAudio.stems", visible(ui, c.rect), tl!("Place stems on their own tracks"));

    // instruments
    ui.add_space(10.0);
    label(ui, tl!("Instruments"));
    instruments(ui, d, auto, t, w, actions, &jobs);
}

/// The instruments the music plays on: the choice, what plays now, the GeneralUser GS download.
fn instruments(
    ui: &mut egui::Ui,
    d: &mut GenerateAudioDraft,
    auto: &mut crate::automation::Registry,
    t: &crate::theme::Tokens,
    w: f32,
    actions: &mut Vec<Action>,
    jobs: &MusicJobs,
) {
    let fonts = d.cache.fonts.clone().unwrap_or(Value::Null);
    let gugs = &fonts["soundfonts"][0];
    let installed = gugs["installed"] == json!(true);
    let selected = fonts["selected"].as_str().unwrap_or("auto").to_string();
    let choice_name = |c: &str| match c {
        "auto" => tl!("Automatic (GeneralUser GS when installed)").to_string(),
        "oscillators" => tl!("Built-in oscillator voices").to_string(),
        "generaluser-gs" => "GeneralUser GS".to_string(),
        path => tlf!("SoundFont: {name}", name = std::path::Path::new(path).file_name().map_or(path.to_string(), |n| n.to_string_lossy().into_owned())),
    };
    let cb = egui::ComboBox::from_id_salt("generate-audio-instruments").selected_text(choice_name(&selected)).width(w).show_ui(ui, |ui| {
        for c in ["auto", "oscillators"] {
            if ui.selectable_label(selected == c, choice_name(c)).clicked() && selected != c {
                actions.push(Action::UseSoundfont(c.into()));
            }
        }
        let r = ui.add_enabled(installed, egui::Button::selectable(selected == "generaluser-gs", choice_name("generaluser-gs")));
        if r.clicked() && selected != "generaluser-gs" {
            actions.push(Action::UseSoundfont("generaluser-gs".into()));
        }
        if !installed {
            r.on_disabled_hover_text(tl!("Download it first (below)"));
        }
    });
    auto.add("generateAudio.instruments", visible(ui, cb.response.rect), tl!("Instruments"));
    let active = &fonts["active"];
    let now = match active["kind"].as_str() {
        Some("soundfont") => tlf!("Playing on {name}", name = active["name"].as_str().unwrap_or(tl!("a SoundFont"))),
        _ => tl!("Playing on the built-in oscillator voices").to_string(),
    };
    ui.label(egui::RichText::new(now).color(t.text_dim).size(11.0));
    if let Some(e) = active["error"].as_str().or(active["warning"].as_str()) {
        ui.label(egui::RichText::new(e).color(t.text_dim).size(11.0));
    }

    if !installed {
        ui.add_space(6.0);
        egui::Frame::new().fill(t.field_bg).stroke(egui::Stroke::new(1.0, t.field_border)).corner_radius(4.0).inner_margin(8.0).show(ui, |ui| {
            ui.set_width(w - 18.0);
            let size = gugs["missingBytes"].as_u64().or(gugs["size"].as_u64()).unwrap_or(0) as f64 / 1e6;
            match (&jobs.font, d.soundfont_job) {
                (Some((f, status)), Some(job)) => {
                    ui.label(egui::RichText::new(status).color(t.text).size(11.5));
                    ui.add(egui::ProgressBar::new(*f).show_percentage());
                    let b = ui.small_button(tl!("Cancel"));
                    auto.add("generateAudio.soundfont.cancel", visible(ui, b.rect), tl!("Cancel download"));
                    if b.clicked() {
                        actions.push(Action::CancelJob(job));
                    }
                }
                _ if d.confirm_soundfont => {
                    ui.label(
                        egui::RichText::new(tlf!(
                            "Download GeneralUser GS {version}? {size} MB, once.",
                            version = gugs["version"].as_str().unwrap_or(""),
                            size = format!("{size:.0}")
                        ))
                        .color(t.text)
                        .size(12.0)
                        .strong(),
                    );
                    ui.label(
                        egui::RichText::new(tlf!(
                            "By {author}, from {source}. Licence: {license}. {provenance} Every file is checked against a pinned SHA-256.",
                            author = gugs["author"].as_str().unwrap_or(""),
                            source = gugs["source"].as_str().unwrap_or(""),
                            license = gugs["license"].as_str().unwrap_or(""),
                            provenance = gugs["provenance"].as_str().unwrap_or("")
                        ))
                        .color(t.text_dim)
                        .size(11.0),
                    );
                    egui::ScrollArea::vertical().id_salt("generate-audio-licence").max_height(140.0).show(ui, |ui| {
                        ui.label(egui::RichText::new(gugs["licenseText"].as_str().unwrap_or("")).monospace().size(10.0).color(t.text));
                    });
                    ui.horizontal(|ui| {
                        let ok = ui.button(tl!("I agree — download"));
                        auto.add("generateAudio.soundfont.confirm", visible(ui, ok.rect), tl!("Agree and download"));
                        let no = ui.button(tl!("Cancel"));
                        auto.add("generateAudio.soundfont.cancel", visible(ui, no.rect), tl!("Cancel"));
                        if ok.clicked() {
                            actions.push(Action::DownloadSoundfont);
                        }
                        if no.clicked() {
                            d.confirm_soundfont = false;
                        }
                    });
                }
                _ => {
                    ui.label(egui::RichText::new(tl!("Real instruments: GeneralUser GS, a free General MIDI SoundFont.")).color(t.text).size(11.5));
                    let b = ui.button(tlf!("Get GeneralUser GS ({size} MB)…", size = format!("{size:.0}")));
                    auto.add("generateAudio.soundfont.get", visible(ui, b.rect), tl!("Get GeneralUser GS"));
                    if b.clicked() {
                        d.confirm_soundfont = true;
                    }
                }
            }
        });
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let e = ui.add(egui::TextEdit::singleline(&mut d.soundfont_path).hint_text(tl!("Your own .sf2 file (path)")).desired_width((w - 70.0).max(80.0)));
        auto.add("generateAudio.soundfont.path", visible(ui, e.rect), tl!("SoundFont file"));
        let b = ui.add_enabled(!d.soundfont_path.trim().is_empty(), egui::Button::new(tl!("Use")));
        auto.add("generateAudio.soundfont.use", visible(ui, b.rect), tl!("Use SoundFont file"));
        if b.clicked() {
            actions.push(Action::UseSoundfont(d.soundfont_path.trim().to_string()));
        }
    });
}

/// `s` with its first letter in capitals (a mood id the taxonomy does not know, as the engine
/// gave it).
fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn run(app: &mut FilmcraftApp, a: Action) {
    match a {
        Action::Add => app.ui.status = model::add(&mut app.session, &mut app.ui.generate_audio),
        Action::Preview => {
            app.stop_music_preview();
            let event = model::preview(&mut app.session, &mut app.ui.generate_audio);
            apply(app, event);
        }
        Action::StopPreview => {
            app.stop_music_preview();
            model::stop_preview(&mut app.ui.generate_audio);
        }
        Action::UseSoundfont(c) => app.ui.status = model::use_soundfont(&mut app.session, &mut app.ui.generate_audio, &c),
        Action::DownloadSoundfont => app.ui.status = model::download_soundfont(&mut app.session, &mut app.ui.generate_audio),
        Action::CancelJob(id) => model::cancel_job(&app.session, id),
    }
}

/// The part of `r` the scroll area shows (what a click can reach).
fn visible(ui: &egui::Ui, r: Rect) -> Rect {
    r.intersect(ui.clip_rect())
}
