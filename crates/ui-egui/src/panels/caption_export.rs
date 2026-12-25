//! File ▸ Export ▸ Captions… and the Text panel's Export captions… button: the caption export
//! settings dialog (#3365). The File Format menu lists every format `captions.export` writes; OK
//! asks for the file name with only that format's filter and extension (the host's save panel) and
//! runs `captions.export` with it. A name typed with another caption format's extension is written
//! in that format, since that is the file the save dialog asked about; any other name gets the chosen
//! format's extension ([`destination`]). If a file with that new name already exists, nothing is
//! written: the save dialog only asked about replacing the name as typed (with WebVTT chosen, typing
//! `keep` when `keep.vtt` exists leaves `keep.vtt` alone). The format written last
//! (`caption_export_format` in the UI state) is offered the next time. A sequence with more than one
//! caption track also gets a Caption Track menu (the track given by the command's `track`, else the
//! first), so the file is the track chosen and not always the top one (#4060). With a `path` the
//! command runs directly (agents).
//!
//! With MCC chosen, A Packet on Every Frame (`everyFrame`, for SDI and frame-wrapped MXF) writes a
//! packet on every frame to the sequence's end, not only on the frames with captions.
//!
//! Automation ids: `captionExport.format`, `captionExport.format.option.<ext>` (`srt`, `vtt`, `scc`,
//! `mcc`, `stl`, `ttml`, `dfxp`), `captionExport.everyFrame` (shown for MCC), `captionExport.track`,
//! `captionExport.track.option.<n>` (the track's 1-based position, as in `C<n>`), `captionExport.ok`,
//! `captionExport.cancel`.

use crate::widgets::CenteredDialog as _;
use filmcraft_captions::Format;
use serde_json::{Map, Value, json};

use crate::FilmcraftApp;
use crate::native_dialogs::FileDialog;

#[derive(Clone, Debug)]
pub(crate) struct Draft {
    format: Format,
    /// The command's other parameters (`track`, `dropFrame` …), passed on unchanged.
    params: Map<String, Value>,
}

/// Open the dialog with `captions.export`'s parameters (no `path`). A `format` among them is
/// selected; otherwise the format chosen last, or SRT.
pub fn open(app: &mut FilmcraftApp, params: &Value) -> Result<Value, String> {
    let given = params.get("format").and_then(Value::as_str).and_then(Format::from_name);
    let format = given.or_else(|| app.ui.caption_export_format.as_deref().and_then(Format::from_name)).unwrap_or(Format::Srt);
    let params = params.as_object().cloned().unwrap_or_default();
    app.caption_export = Some(Draft { format, params });
    Ok(json!({"dialog": "captionExport"}))
}

pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(mut d) = app.caption_export.take() else { return };
    let mut close = false;
    let mut apply = false;
    let mut elems: Vec<(String, egui::Rect, String)> = Vec::new();
    let shown = tl!("Caption Export Settings");
    egui::Window::new(shown).id(egui::Id::new("Caption Export Settings")).collapsible(false).resizable(false).centered(ctx).show(ctx, |ui| {
        ui.set_min_width(340.0);
        egui::Grid::new("caption-export-grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label(tl!("File Format"));
            let r = egui::ComboBox::from_id_salt("caption-export-format").selected_text(d.format.name()).width(240.0).show_ui(ui, |ui| {
                for f in Format::ALL {
                    let o = ui.selectable_value(&mut d.format, f, f.name());
                    elems.push((format!("captionExport.format.option.{}", f.extension()), o.rect, f.name().into()));
                }
            });
            elems.push(("captionExport.format".into(), r.response.rect, d.format.name().into()));
            ui.end_row();
            // MCC for SDI and frame-wrapped MXF: a packet on every frame, not only on the frames
            // with captions (`captions.export everyFrame`, upstream FilmCraft d7e1c1605)
            if d.format == Format::Mcc {
                let label = tl!("A Packet on Every Frame");
                let mut on = d.params.get("everyFrame").and_then(Value::as_bool).unwrap_or(false);
                ui.label("");
                let r = ui
                    .checkbox(&mut on, label)
                    .on_hover_text(tl!("For SDI and frame-wrapped MXF: a packet on every frame of a 29.97 fps sequence, not only on the frames with captions"));
                elems.push(("captionExport.everyFrame".into(), r.rect, label.into()));
                if r.changed() {
                    d.params.insert("everyFrame".into(), json!(on));
                }
                ui.end_row();
            }
            let tracks: Vec<(u64, String)> =
                app.session.active_sequence().map_or_else(Vec::new, |q| q.caption_tracks.iter().map(|t| (t.id.0, t.name.clone())).collect());
            if tracks.len() > 1 {
                let params = Value::Object(d.params.clone());
                let requested = filmcraft_engine::captions::track_param(&app.session, &params);
                let chosen = requested.map_or(0, |id| tracks.iter().position(|t| t.0 == id.0).unwrap_or(0));
                // a track that does not exist (`C9`, a deleted id) shows the first one, so OK exports that one
                if requested.is_none() {
                    d.params.insert("track".into(), json!(tracks[0].0));
                }
                let label = |i: usize| format!("C{} · {}", i + 1, tracks[i].1);
                let mut pick = chosen;
                ui.label(tl!("Caption Track"));
                let r = egui::ComboBox::from_id_salt("caption-export-track").selected_text(label(chosen)).width(240.0).show_ui(ui, |ui| {
                    for i in 0..tracks.len() {
                        let o = ui.selectable_value(&mut pick, i, label(i));
                        elems.push((format!("captionExport.track.option.{}", i + 1), o.rect, label(i)));
                    }
                });
                elems.push(("captionExport.track".into(), r.response.rect, label(pick)));
                if pick != chosen {
                    d.params.insert("track".into(), json!(tracks[pick].0));
                }
                ui.end_row();
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let c = ui.button(tl!("Cancel"));
            elems.push(("captionExport.cancel".into(), c.rect, "Cancel".into()));
            if c.clicked() {
                close = true;
            }
            let o = ui.add(egui::Button::new(egui::RichText::new(tl!("OK")).color(egui::Color32::WHITE)).fill(app.tokens.accent));
            elems.push(("captionExport.ok".into(), o.rect, "OK".into()));
            if o.clicked() {
                apply = true;
            }
        });
    });
    for (id, r, l) in elems {
        app.auto.add(&id, r, &l);
    }
    if crate::widgets::escape_closes(ctx) {
        close = true;
    }
    if apply {
        close = true;
        let ext = d.format.extension();
        app.ui.caption_export_format = Some(ext.to_string());
        let name = app.session.state.active_sequence.and_then(|s| app.session.project.item(s)).map(|i| i.name.clone()).unwrap_or_default();
        let stem = if name.trim().is_empty() { "Captions".to_string() } else { name.replace([' ', '/', '\\', ':'], "_") };
        let dialog = FileDialog::save_as(d.format.name(), &[ext], &format!("{stem}.{ext}"));
        if dialog.available(&app.hooks) {
            let chosen = d.format;
            let mut p = d.params.clone();
            let _ = app.pick(dialog, move |app, paths| {
                let Some(answered) = paths.into_iter().next() else { return Ok(Value::Null) };
                let (path, format) = destination(&answered, chosen);
                // the save dialog asked before replacing what was typed, not the name with the
                // extension added: `keep` typed when `keep.vtt` exists must not overwrite keep.vtt
                if path != answered {
                    match app.session.services.file_size(&path) {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Ok(_) => {
                            let name = std::path::Path::new(&path).file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
                            app.ui.status = tlf!("{name} already exists, so nothing was exported. To replace it, choose it in the save dialog.", name);
                            return Ok(Value::Null);
                        }
                        Err(e) => {
                            app.ui.status = format!("Cannot check export destination: {e}");
                            return Ok(Value::Null);
                        }
                    }
                }
                app.ui.caption_export_format = Some(format.extension().to_string());
                if format != Format::Mcc {
                    // asked for MCC, and the typed name chose another format
                    p.remove("everyFrame");
                }
                p.insert("format".into(), json!(format.extension()));
                p.insert("path".into(), json!(path));
                match app.session.execute("captions.export", Value::Object(p)) {
                    Ok(v) => {
                        let path = v["path"].as_str().unwrap_or_default();
                        crate::panels::file_notes::captions_written(app, path, &v["warnings"]);
                        app.ui.status = if format == chosen {
                            tlf!("Exported {path}", path)
                        } else {
                            tlf!("Exported {path} as {format}, from its file extension", path, format = format.name())
                        };
                    }
                    Err(e) => app.ui.status = e.to_string(),
                }
                Ok(Value::Null)
            });
        } else {
            app.ui.status = "no save dialog available: run the command with a `path`".into();
        }
    }
    app.caption_export = if close { None } else { Some(d) };
}

/// Where to write, and in which format, from the save dialog's answer and the chosen format. The
/// GTK file chooser behind the Linux portal returns a name exactly as typed, having asked before
/// replacing that name only, and Windows can keep an extension the user typed, so:
/// - a caption format's extension, in any case (`subs.srt`, `SUBS.VTT`), is the user's choice: that
///   file, in that format;
/// - any other name gets the chosen format's extension: `subs` and `subs.` give `subs.vtt`, and
///   `subs.final` gives `subs.final.vtt`.
fn destination(path: &str, chosen: Format) -> (String, Format) {
    let typed = std::path::Path::new(path).extension().and_then(|e| e.to_str());
    match typed.and_then(|e| Format::ALL.into_iter().find(|f| f.extension().eq_ignore_ascii_case(e))) {
        Some(format) => (path.to_string(), format),
        None => (format!("{}.{}", path.trim_end_matches('.'), chosen.extension()), chosen),
    }
}

#[cfg(test)]
mod tests {
    use super::destination;
    use filmcraft_captions::Format;

    #[test]
    fn a_saved_name_gives_the_file_and_its_format() {
        for (typed, saved, format) in [
            ("subs", "subs.vtt", Format::WebVtt),
            ("subs.", "subs.vtt", Format::WebVtt),
            ("subs.vtt", "subs.vtt", Format::WebVtt),
            ("SUBS.VTT", "SUBS.VTT", Format::WebVtt),
            ("subs.srt", "subs.srt", Format::Srt),
            ("Subs.SCC", "Subs.SCC", Format::Scc),
            ("subs.final", "subs.final.vtt", Format::WebVtt),
            ("/home/a.b/subs", "/home/a.b/subs.vtt", Format::WebVtt),
            ("/home/a.b/Main Edit.ttml", "/home/a.b/Main Edit.ttml", Format::Ttml),
        ] {
            assert_eq!(destination(typed, Format::WebVtt), (saved.to_string(), format), "{typed}");
        }
    }
}
