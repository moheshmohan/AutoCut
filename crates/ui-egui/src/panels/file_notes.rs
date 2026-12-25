//! What reading or writing a file changed, listed until Close: a caption or timeline import that
//! skipped or changed part of the file, and a caption file whose format could not hold every
//! caption as it is (characters it has no code for, text cut to the rows it shows). Without it the
//! warnings of `captions.import`, `file.import`, `captions.export` and `file.exportMedia`
//! (`captionWarnings`) reach only agents. Attach Proxies… for several clips lists here the clips it
//! left alone and the files it did not use.
//!
//! Automation ids: `fileNotes.list`, `fileNotes.close`.

use crate::FilmcraftApp;
use crate::widgets::CenteredDialog as _;
use serde_json::Value;

/// The open dialog.
#[derive(Clone, Debug)]
pub(crate) struct Notes {
    title: String,
    intro: String,
    lines: Vec<String>,
}

fn strings(v: &Value) -> impl Iterator<Item = String> + '_ {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string)
}

fn file_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned())
}

/// Show what importing `paths` skipped or changed: the `warnings` of the reply, or of each of its
/// `documents`. Nothing opens when there are none.
pub(crate) fn imported(app: &mut FilmcraftApp, paths: &[String], reply: &Value) {
    let mut lines: Vec<String> = strings(&reply["warnings"]).collect();
    for d in reply["documents"].as_array().into_iter().flatten() {
        lines.extend(strings(&d["warnings"]));
    }
    if lines.is_empty() {
        return;
    }
    let mut name = paths.iter().take(3).map(|p| file_name(p)).collect::<Vec<_>>().join(", ");
    if paths.len() > 3 {
        name.push('…');
    }
    app.file_notes =
        Some(Notes { title: tl!("Part of the file was not imported as it is").into(), intro: tlf!("{name} was imported with these changes:", name), lines });
}

/// Show what the caption file at `path` could not hold, from an export's `warnings`.
pub(crate) fn captions_written(app: &mut FilmcraftApp, path: &str, warnings: &Value) {
    let lines: Vec<String> = strings(warnings).collect();
    if lines.is_empty() {
        return;
    }
    let name = file_name(path);
    app.file_notes =
        Some(Notes { title: tl!("Not every caption fits this format").into(), intro: tlf!("{name} was exported with these changes:", name), lines });
}

/// Say to how many of `total` clips `media.attachProxies` gave a proxy, and list the clips its
/// reply `skipped` and the files left `unused`.
pub(crate) fn proxies_attached(app: &mut FilmcraftApp, total: usize, reply: &Value) {
    let count = reply["attached"].as_array().map_or(0, Vec::len);
    let intro = tlf!("Attached proxies to {count} of {total} clips", count, total);
    app.ui.status.clone_from(&intro);
    let skipped = reply["skipped"].as_array().into_iter().flatten().map(|s| {
        let (source, reason) = (s["source"].as_str().unwrap_or_default(), s["reason"].as_str().unwrap_or_default());
        format!("{}: {reason}", file_name(source))
    });
    let unused = strings(&reply["unused"]).map(|path| tlf!("Not used: {name}", name = file_name(&path)));
    let lines: Vec<String> = skipped.chain(unused).collect();
    if !lines.is_empty() {
        app.file_notes = Some(Notes { title: tl!("Not every proxy was attached").into(), intro, lines });
    }
}

pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(notes) = app.file_notes.take() else { return };
    let mut close = false;
    let mut elems: Vec<(&str, egui::Rect, String)> = Vec::new();
    egui::Window::new(notes.title.as_str()).id(egui::Id::new("File Notes")).collapsible(false).resizable(false).centered(ctx).show(ctx, |ui| {
        ui.set_width(460.0);
        ui.label(notes.intro.as_str());
        ui.add_space(6.0);
        let list = egui::ScrollArea::vertical().id_salt("file-notes").max_height(260.0).auto_shrink([false, true]).show(ui, |ui| {
            for line in &notes.lines {
                ui.add(egui::Label::new(line.as_str()).wrap());
            }
        });
        elems.push(("fileNotes.list", list.inner_rect, notes.lines.join("\n")));
        ui.add_space(8.0);
        let b = ui.button(tl!("Close"));
        elems.push(("fileNotes.close", b.rect, "Close".into()));
        close = b.clicked();
    });
    for (id, r, label) in elems {
        app.auto.add(id, r, &label);
    }
    if !close && !crate::widgets::escape_closes(ctx) {
        app.file_notes = Some(notes);
    }
}
