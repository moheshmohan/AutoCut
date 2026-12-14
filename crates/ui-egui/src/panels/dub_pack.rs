//! File ▸ Export ▸ Dub Pack…: voice-over tracks of the active sequence in other languages for
//! YouTube's multi-language audio (`dub.make`, or `dub.plan` for the dry run; background jobs
//! with the usual progress and cancel). The dialog picks the languages (the settings' list
//! first ticked), the folder, the cloned voice, the format, the range and whether every line is
//! heard back.
//!
//! The draft is UI state (`ui.set {dubPack: {...}}` merges into it and opens the dialog; `null`
//! closes it). Automation ids: `dubPack.lang.<code>` (one per language), `dubPack.defaults`,
//! `dubPack.none`, `dubPack.count`, `dubPack.out`, `dubPack.browse`, `dubPack.voice`,
//! `dubPack.format.<m4a | wav>`, `dubPack.check`, `dubPack.from`, `dubPack.to`, `dubPack.info`,
//! `dubPack.cancel`, `dubPack.plan`, `dubPack.go`.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::native_dialogs::FileDialog;

/// The Dub Pack dialog's choices.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DubPackDraft {
    /// The languages ticked (pack codes).
    pub languages: Vec<String>,
    /// The folder the pack is written to.
    pub out: String,
    /// `clone:<name>`; empty: the settings' voice.
    pub voice: String,
    /// `m4a` or `wav`.
    pub format: String,
    /// Hear every line back and read unclear ones again.
    pub check: bool,
    /// The range, seconds (empty: the whole sequence).
    pub from: String,
    pub to: String,
    /// Why the pack did not start.
    pub error: String,
}

impl Default for DubPackDraft {
    fn default() -> Self {
        DubPackDraft {
            languages: filmcraft_engine::dub::DEFAULT_LANGUAGES.iter().map(|s| s.to_string()).collect(),
            out: String::new(),
            voice: String::new(),
            format: "m4a".into(),
            check: true,
            from: String::new(),
            to: String::new(),
            error: String::new(),
        }
    }
}

/// A seconds field: empty is none; otherwise a number of seconds, 0 or more.
fn seconds(s: &str) -> Result<Option<f64>, String> {
    let t = s.trim();
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<f64>()
        .ok()
        .filter(|x| x.is_finite() && *x >= 0.0)
        .map(Some)
        .ok_or_else(|| tl!("The range is in seconds from the start of the sequence").to_string())
}

/// The command's parameters for the draft (`plan`: the dry run, which needs no folder).
pub fn params(d: &DubPackDraft, plan: bool) -> Result<Value, String> {
    let langs: Vec<&str> = d.languages.iter().map(String::as_str).filter(|c| filmcraft_engine::dub::language(c).is_some()).collect();
    if langs.is_empty() {
        return Err(tl!("Choose at least one language").into());
    }
    let mut p = json!({"languages": langs});
    let out = d.out.trim();
    if out.is_empty() && !plan {
        return Err(tl!("Choose a folder first").into());
    }
    if !out.is_empty() {
        p["out"] = json!(out);
    }
    if let Some(f) = seconds(&d.from)? {
        p["from"] = json!(f);
    }
    if let Some(t) = seconds(&d.to)? {
        p["to"] = json!(t);
    }
    if !plan {
        let v = d.voice.trim();
        if !v.is_empty() {
            p["voice"] = json!(v);
        }
        p["format"] = json!(if d.format == "wav" { "wav" } else { "m4a" });
        p["check"] = json!(if d.check { "strict" } else { "off" });
    }
    Ok(p)
}

/// `ui.set {dubPack}`: merge `patch` into the draft (opening the dialog), or close it with `null`;
/// a value that does not fit is refused and nothing changes.
pub fn patch(app: &mut FilmcraftApp, patch: &Value) -> Result<(), String> {
    if patch.is_null() {
        app.ui.dub_pack = None;
        return Ok(());
    }
    if !patch.is_object() {
        return Err("`dubPack` is an object of the dialog's choices, or null".into());
    }
    let mut cur = serde_json::to_value(app.ui.dub_pack.clone().unwrap_or_default()).unwrap_or_default();
    if let (Some(c), Some(p)) = (cur.as_object_mut(), patch.as_object()) {
        for (k, v) in p {
            c.insert(k.clone(), v.clone());
        }
    }
    let d: DubPackDraft = serde_json::from_value(cur).map_err(|e| format!("bad `dubPack`: {e}"))?;
    if d.languages.len() > filmcraft_engine::dub::MAX_LANGUAGES * 2 {
        return Err("too many languages".into());
    }
    app.ui.dub_pack = Some(d);
    Ok(())
}

/// Press one of the open dialog's buttons: `go` (Make Pack), `plan` (Plan Only) or `cancel`. The
/// buttons, Escape and `ui.dialog.confirm|cancel` all come here. A pack that cannot start keeps the
/// dialog open with the reason in its `error`. Other actions, or no open dialog, change nothing.
pub fn act(app: &mut FilmcraftApp, action: &str) {
    let Some(mut d) = app.ui.dub_pack.clone() else { return };
    let plan = match action {
        "cancel" => {
            app.ui.dub_pack = None;
            return;
        }
        "go" => false,
        "plan" => true,
        _ => return,
    };
    let cmd = if plan { "dub.plan" } else { "dub.make" };
    match params(&d, plan).and_then(|p| app.session.execute(cmd, p).map_err(|e| e.to_string())) {
        Ok(_) => {
            app.ui.status = if plan { tl!("Planning a dub pack…").into() } else { tl!("Making a dub pack…").into() };
            app.ui.dub_pack = None;
        }
        Err(e) => {
            d.error = e;
            app.ui.dub_pack = Some(d);
        }
    }
}

/// Open the dialog (File ▸ Export ▸ Dub Pack…): the settings' languages ticked.
pub fn open(app: &mut FilmcraftApp) -> Result<Value, String> {
    filmcraft_engine::find_command("dub.make").map_or(Ok(()), |c| (c.enabled)(&app.session))?;
    let mut d = app.ui.dub_pack.clone().unwrap_or_default();
    if let Ok(v) = app.session.execute("dub.settings", json!({})) {
        if let Some(l) = v["languages"].as_array() {
            d.languages = l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
        }
        if d.voice.is_empty()
            && let Some(voice) = v["settings"]["voice"].as_str()
        {
            d.voice = voice.to_string();
        }
    }
    d.error.clear();
    app.ui.dub_pack = Some(d);
    Ok(json!({"dialog": "dubPack"}))
}

pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(mut d) = app.ui.dub_pack.clone() else { return };
    let mut close = false;
    let mut run: Option<bool> = None;
    let mut browse = false;
    let mut elems: Vec<(String, egui::Rect, String)> = Vec::new();
    let all = filmcraft_engine::dub::languages();
    egui::Window::new(tl!("Dub Pack"))
        .id(egui::Id::new("Dub Pack"))
        .collapsible(false)
        .resizable(false)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(crate::widgets::dialog_center(ctx))
        .show(ctx, |ui| {
            ui.set_min_width(520.0);
            ui.weak(tl!("Voice-over tracks in other languages for YouTube: translated, read by your cloned voice, timed to the picture and mixed over the music and effects."));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(tl!("Languages:"));
                let n = d.languages.len();
                let count = tlf!("{n} languages selected", n = n);
                let r = ui.weak(&count);
                elems.push(("dubPack.count".into(), r.rect, count));
                let b = ui.small_button(tl!("Defaults"));
                elems.push(("dubPack.defaults".into(), b.rect, tl!("Defaults").into()));
                if b.clicked() {
                    d.languages = filmcraft_engine::dub::DEFAULT_LANGUAGES.iter().map(|s| s.to_string()).collect();
                }
                let b = ui.small_button(tl!("None"));
                elems.push(("dubPack.none".into(), b.rect, tl!("None").into()));
                if b.clicked() {
                    d.languages.clear();
                }
            });
            egui::ScrollArea::vertical().max_height(220.0).id_salt("dub-pack-languages").show(ui, |ui| {
                egui::Grid::new("dub-pack-langs").num_columns(3).spacing([16.0, 4.0]).show(ui, |ui| {
                    for (i, l) in all.iter().enumerate() {
                        let mut on = d.languages.contains(&l.code);
                        // language names are each language's own, and the English one beside it
                        let label = format!("{} — {} ({})", l.native, l.name, l.code);
                        let r = ui.add_enabled(l.speakable(), egui::Checkbox::new(&mut on, &label));
                        elems.push((format!("dubPack.lang.{}", l.code), r.rect, label));
                        if r.changed() {
                            d.languages.retain(|c| *c != l.code);
                            if on {
                                d.languages.push(l.code.clone());
                            }
                        }
                        if i % 3 == 2 {
                            ui.end_row();
                        }
                    }
                });
            });
            ui.add_space(6.0);
            egui::Grid::new("dub-pack").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label(tl!("Folder:"));
                ui.horizontal(|ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut d.out).hint_text(tl!("Choose the folder the pack is written to")).desired_width(320.0).char_limit(4096));
                    elems.push(("dubPack.out".into(), r.rect, d.out.clone()));
                    let b = ui.button(tl!("Browse…"));
                    elems.push(("dubPack.browse".into(), b.rect, tl!("Browse…").into()));
                    if b.clicked() {
                        browse = true;
                    }
                });
                ui.end_row();
                ui.label(tl!("Voice:"));
                let r = ui.add(egui::TextEdit::singleline(&mut d.voice).hint_text(tl!("Your cloned voice (clone:<name>); empty: the one in your settings")).desired_width(320.0).char_limit(120));
                elems.push(("dubPack.voice".into(), r.rect, d.voice.clone()));
                ui.end_row();
                ui.label(tl!("Format:"));
                ui.horizontal(|ui| {
                    for (v, l) in [("m4a", "AAC (.m4a)"), ("wav", "WAV")] {
                        let r = ui.radio_value(&mut d.format, v.to_string(), l);
                        elems.push((format!("dubPack.format.{v}"), r.rect, l.into()));
                    }
                });
                ui.end_row();
                ui.label(tl!("Range:"));
                ui.horizontal(|ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut d.from).hint_text(tl!("Start (s)")).desired_width(80.0).char_limit(16));
                    elems.push(("dubPack.from".into(), r.rect, d.from.clone()));
                    ui.label("–");
                    let r = ui.add(egui::TextEdit::singleline(&mut d.to).hint_text(tl!("End (s)")).desired_width(80.0).char_limit(16));
                    elems.push(("dubPack.to".into(), r.rect, d.to.clone()));
                    ui.weak(tl!("Empty: the whole sequence"));
                });
                ui.end_row();
                ui.label("");
                let r = ui.checkbox(&mut d.check, tl!("Hear every line back and read unclear lines again (slower)"));
                elems.push(("dubPack.check".into(), r.rect, tl!("Hear every line back and read unclear lines again (slower)").into()));
                ui.end_row();
            });
            let info = tl!("This takes a while: every line is translated, read and checked. The Progress panel shows how far it is; nothing is uploaded.");
            let r = ui.weak(info);
            elems.push(("dubPack.info".into(), r.rect, info.into()));
            if !d.error.is_empty() {
                ui.colored_label(app.tokens.danger, &d.error);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let c = ui.button(tl!("Cancel"));
                elems.push(("dubPack.cancel".into(), c.rect, tl!("Cancel").into()));
                if c.clicked() {
                    close = true;
                }
                let p = ui.button(tl!("Plan Only"));
                elems.push(("dubPack.plan".into(), p.rect, tl!("Plan Only").into()));
                if p.clicked() {
                    run = Some(true);
                }
                let o = ui.add(egui::Button::new(egui::RichText::new(tl!("Make Pack")).color(egui::Color32::WHITE)).fill(app.tokens.accent));
                elems.push(("dubPack.go".into(), o.rect, tl!("Make Pack").into()));
                if o.clicked() {
                    run = Some(false);
                }
            });
        });
    for (id, r, l) in elems {
        app.auto.add(&id, r, &l);
    }
    if crate::widgets::escape_closes(ctx) {
        close = true;
    }
    app.ui.dub_pack = Some(d);
    if let Some(plan) = run {
        act(app, if plan { "plan" } else { "go" });
    }
    if close {
        act(app, "cancel");
    }
    if browse {
        app.pick_ui(FileDialog::Folder { at: None }, |app, paths| {
            if let (Some(p), Some(d)) = (paths.into_iter().next(), app.ui.dub_pack.as_mut()) {
                d.out = p;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_draft_becomes_the_job_parameters() {
        let d = DubPackDraft { out: " /packs/demo ".into(), ..Default::default() };
        let p = params(&d, false).unwrap();
        assert_eq!(p["languages"].as_array().unwrap().len(), 26);
        assert_eq!((p["out"].as_str(), p["format"].as_str(), p["check"].as_str()), (Some("/packs/demo"), Some("m4a"), Some("strict")));
        assert!(p.get("voice").is_none() && p.get("from").is_none());
        let d = DubPackDraft {
            languages: vec!["hi".into(), "klingon".into()],
            voice: "clone:me".into(),
            format: "wav".into(),
            check: false,
            from: "5".into(),
            to: " 65.5 ".into(),
            ..Default::default()
        };
        assert!(params(&d, false).is_err(), "a folder is needed to make a pack");
        let p = params(&d, true).unwrap();
        assert_eq!((p["languages"].clone(), p["from"].as_f64(), p["to"].as_f64()), (json!(["hi"]), Some(5.0), Some(65.5)));
        assert!(p.get("voice").is_none(), "the plan reads no voice");
        let p = params(&DubPackDraft { out: "/x".into(), ..d.clone() }, false).unwrap();
        assert_eq!((p["voice"].as_str(), p["format"].as_str(), p["check"].as_str()), (Some("clone:me"), Some("wav"), Some("off")));
        assert!(params(&DubPackDraft { languages: vec![], ..Default::default() }, true).is_err());
        assert!(params(&DubPackDraft { from: "-3".into(), ..Default::default() }, true).is_err());
        assert!(params(&DubPackDraft { to: "NaN".into(), ..Default::default() }, true).is_err());
    }
}
