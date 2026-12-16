//! The body of Edit ▸ Paste Attributes… and Remove Attributes… (upstream FilmCraft #6165, rebuilt
//! for AutoCut's dialogs in `clip_dialogs`): the attributes in categories (Video, Audio, Effects,
//! Clip), each with a check box over all of its attributes, Motion and Opacity also over their
//! single parameters. Only what the copied clip (Paste) or the selected clips (Remove) have is
//! offered. Paste also shows From and To, Keyframes (Maintain Timing, or Stretch to Fit as
//! before) and "Don't show until next copy", which keeps the choice: the next Paste Attributes
//! from the menu pastes it without asking, until a clip is copied or cut again.
//!
//! The dialog's `params` hold one tick per offered attribute — `motion.position`, `motion.scale`,
//! `motion.rotation`, `motion.anchor`, `motion.antiFlicker`, `opacity.opacity`, `opacity.blend`,
//! `opacity.masks`, `timeRemapping`, `volume`, `channelVolume`, `panner`, `effect.<id>`, `label`
//! (Paste), `markers` — and for Paste `keyframes` (`maintain` | `stretch`) and `skipUntilCopy`.
//! An agent may also set (with `ui.set` `clipDialog` or `ui.dialog.set`) a category
//! `category.<video|audio|effects|clip>`, a group `motion` or `opacity`, `effects` (true, false or
//! a list of effect ids) or `scaleTimes`, as the old dialog took them: each sets the ticks it
//! stands for. OK sends the command's own parameters ([`finish`]): a fixed effect whole when all
//! of its ticks are on, else the parameters ticked, so masks the copied clip does not have are
//! left alone.
//!
//! Automation ids (`<p>` = `pasteAttributes` or `removeAttributes`): `<p>.<tick>` for each tick
//! above, `<p>.category.<name>`, `<p>.motion`, `<p>.opacity`, `<p>.keyframes.<maintain|stretch>`,
//! `<p>.skipUntilCopy`, `<p>.from`, `<p>.to`.

use egui::RichText;
use filmcraft_engine::{EditorState, Session};
use filmcraft_project::{TrackItem, TrackKind};
use serde_json::{Map, Value, json};

use crate::FilmcraftApp;

pub(super) const PASTE: &str = "edit.pasteAttributes";
pub(super) const REMOVE: &str = "edit.removeAttributes";

/// The tick that keeps the choice for the next pastes.
const SKIP: &str = "skipUntilCopy";
/// Before the id of an effect the clip has, in its tick's key.
const EFFECT: &str = "effect.";
/// Before the name of a category, in its check box's key.
const CATEGORY: &str = "category.";
/// The tick of Opacity's masks, offered only when the clips have some.
const MASKS: &str = "opacity.masks";

/// Motion's ticks, with the parameters the command takes for each.
const MOTION: [(&str, &[&str]); 5] = [
    ("motion.position", &["position"]),
    ("motion.scale", &["scale", "scale_width", "uniform_scale"]),
    ("motion.rotation", &["rotation"]),
    ("motion.anchor", &["anchor"]),
    ("motion.antiFlicker", &["anti_flicker"]),
];
/// Opacity's ticks, with the parameters the command takes for each.
const OPACITY: [(&str, &[&str]); 3] = [("opacity.opacity", &["opacity"]), ("opacity.blend", &["blend"]), (MASKS, &["masks"])];
/// The ticks the command takes under their own name.
const PLAIN: [&str; 6] = ["timeRemapping", "volume", "channelVolume", "panner", "label", "markers"];

fn motion() -> [(&'static str, &'static str); 5] {
    [
        ("motion.position", tl!("Position")),
        ("motion.scale", tl!("Scale")),
        ("motion.rotation", tl!("Rotation")),
        ("motion.anchor", tl!("Anchor Point")),
        ("motion.antiFlicker", tl!("Anti-flicker Filter")),
    ]
}
fn opacity() -> [(&'static str, &'static str); 3] {
    [("opacity.opacity", tl!("Opacity")), ("opacity.blend", tl!("Blend Mode")), (MASKS, tl!("Masks"))]
}
fn audio() -> [(&'static str, &'static str); 3] {
    [("volume", tl!("Volume")), ("channelVolume", tl!("Channel Volume")), ("panner", tl!("Panner"))]
}
fn clip() -> [(&'static str, &'static str); 2] {
    [("label", tl!("Label Color")), ("markers", tl!("Markers"))]
}

/// The keys of Video's ticks.
fn video_keys() -> Vec<&'static str> {
    MOTION.iter().chain(OPACITY.iter()).map(|(k, _)| *k).chain(["timeRemapping"]).collect()
}

/// The values the dialog of `command` opens with and what its body needs to know: the copied
/// clips' attributes (Paste) or the selected clips' (Remove). Only attributes those clips have are
/// offered.
pub(super) fn defaults(app: &FilmcraftApp, command: &str) -> (Value, Value) {
    let s = &app.session;
    let selected: Vec<(TrackKind, &TrackItem)> = match s.active_sequence() {
        Some(q) => {
            s.state.selection.iter().filter_map(|c| q.find_item(*c)).map(|(track, it)| (q.track(track).map(|t| t.kind).unwrap_or_default(), it)).collect()
        }
        None => Vec::new(),
    };
    let clips = if command == PASTE { pasted_from(&s.state) } else { selected.clone() };
    let mut fields = Map::new();
    // not the effects Essential Sound manages, which the commands leave alone
    let mut effects: Vec<(&str, &str)> = Vec::new();
    for (kind, it) in &clips {
        match kind {
            TrackKind::Video => {
                for key in video_keys() {
                    if key != MASKS || it.effect("opacity").is_some_and(|e| !e.masks.is_empty()) {
                        fields.insert(key.to_owned(), json!(true));
                    }
                }
            }
            TrackKind::Audio => {
                for (key, _) in audio() {
                    fields.insert(key.to_owned(), json!(true));
                }
            }
        }
        for def in it.effects.iter().filter(|e| filmcraft_engine::clip_ops::is_attribute_effect(e)).filter_map(|e| e.def()) {
            if !effects.iter().any(|(id, _)| *id == def.id) {
                effects.push((def.id, def.name));
                fields.insert(format!("{EFFECT}{}", def.id), json!(true));
            }
        }
        if !it.markers.is_empty() {
            fields.insert("markers".into(), json!(false));
        }
    }
    let mut info = json!({"effects": effects});
    if command == PASTE {
        fields.insert("label".into(), json!(false));
        // AutoCut's dialog stretched keyframes to the clip (Scale Attribute Times on): still so
        fields.insert("keyframes".into(), json!("stretch"));
        fields.insert(SKIP.into(), json!(false));
        info["copied"] = copied(s);
        info["from"] = json!(clips.first().map(|(_, it)| it.name.as_str()).unwrap_or_default());
        // a clip and its linked sound are one clip
        let mut named: Vec<&TrackItem> = Vec::new();
        for (_, it) in selected {
            if it.link.is_none() || !named.iter().any(|n| n.link == it.link) {
                named.push(it);
            }
        }
        info["to"] = match named[..] {
            [one] => json!(one.name),
            _ => json!(tlf!("{n} clips", n = named.len())),
        };
    }
    (Value::Object(fields), info)
}

/// Which copy is on the clipboard, to tell one made while the window is open. Each project counts
/// its own copies, so the project is part of it (upstream FilmCraft fc57ffdb1).
pub(super) fn copied(s: &Session) -> Value {
    json!([s.document_epoch(), s.state.clipboard_copies])
}

/// The copied clips the command pastes from: the first picture and the first sound.
fn pasted_from(state: &EditorState) -> Vec<(TrackKind, &TrackItem)> {
    [TrackKind::Video, TrackKind::Audio].into_iter().filter_map(|kind| state.clipboard.iter().find(|c| c.0 == kind).map(|c| (kind, &c.2))).collect()
}

/// Turn what an agent set as a whole (a category, Motion, Opacity, `effects`, `scaleTimes`) into
/// the ticks it stands for. Only offered ticks change; the setting keys are taken away.
pub(super) fn normalize(params: &mut Value) {
    let Some(m) = params.as_object_mut() else { return };
    let set = |m: &mut Map<String, Value>, keys: &[String], on: bool| {
        for k in keys {
            if m.contains_key(k) {
                m.insert(k.clone(), json!(on));
            }
        }
    };
    let effect_keys = |m: &Map<String, Value>| -> Vec<String> { m.keys().filter(|k| k.starts_with(EFFECT)).cloned().collect() };
    let owned = |keys: &[&str]| -> Vec<String> { keys.iter().map(|k| (*k).to_owned()).collect() };
    for (name, keys) in [
        ("video", owned(&video_keys())),
        ("audio", owned(&audio().map(|(k, _)| k))),
        ("clip", owned(&clip().map(|(k, _)| k))),
        ("effects", effect_keys(&*m)),
        ("motion", owned(&MOTION.map(|(k, _)| k))),
        ("opacity", owned(&OPACITY.map(|(k, _)| k))),
    ] {
        let key = if matches!(name, "motion" | "opacity") { name.to_owned() } else { format!("{CATEGORY}{name}") };
        if let Some(v) = m.remove(&key)
            && let Some(on) = v.as_bool()
        {
            set(m, &keys, on);
        }
    }
    // the old dialog's list of effects
    match m.remove("effects") {
        Some(Value::Bool(on)) => {
            let keys = effect_keys(&*m);
            set(m, &keys, on);
        }
        Some(Value::Array(ids)) => {
            for k in effect_keys(&*m) {
                let on = ids.iter().any(|id| id.as_str() == k.strip_prefix(EFFECT));
                m.insert(k, json!(on));
            }
        }
        _ => {}
    }
    if let Some(v) = m.remove("scaleTimes")
        && let Some(on) = v.as_bool()
    {
        m.insert("keyframes".into(), json!(if on { "stretch" } else { "maintain" }));
    }
}

/// Whether the dialog's values ask to keep the choice until the next copy.
pub(super) fn keeps_choice(params: &Value) -> bool {
    params[SKIP].as_bool() == Some(true)
}

/// The parameters of `command` for the dialog's values.
pub(super) fn finish(command: &str, params: &Value) -> Value {
    let mut fields = params.clone();
    normalize(&mut fields);
    let on = |key: &str| fields[key].as_bool().unwrap_or(false);
    // the whole effect when every part of it is ticked, else the parameters of the ticked parts
    let part = |parts: &[(&str, &[&str])]| {
        let ticked: Vec<&str> = parts.iter().filter(|(key, _)| on(key)).flat_map(|(_, params)| params.iter().copied()).collect();
        if parts.iter().all(|(key, _)| on(key)) { json!(true) } else { json!(ticked) }
    };
    let effects: Vec<&str> =
        fields.as_object().into_iter().flatten().filter(|(_, v)| **v == json!(true)).filter_map(|(key, _)| key.strip_prefix(EFFECT)).collect();
    let mut p = json!({"motion": part(&MOTION), "opacity": part(&OPACITY), "effects": effects});
    for key in PLAIN {
        if command == REMOVE && key == "label" {
            continue;
        }
        p[key] = json!(on(key));
    }
    if command == PASTE {
        p["scaleTimes"] = json!(fields["keyframes"] != "maintain");
    }
    p
}

type Elems = Vec<(String, egui::Rect, String)>;

/// One tick of `key` (when offered) with `label`.
fn tick(ui: &mut egui::Ui, elems: &mut Elems, pre: &str, p: &mut Map<String, Value>, key: &str, label: &str) {
    let Some(mut on) = p.get(key).map(|v| v.as_bool().unwrap_or(false)) else { return };
    let r = ui.checkbox(&mut on, label);
    elems.push((format!("{pre}.{key}"), r.rect, label.to_owned()));
    if r.changed() {
        p.insert(key.to_owned(), json!(on));
    }
}

/// A check box over the offered `keys`: ticked when all are, empty when none, mixed between; a
/// click ticks them all, or unticks them all when all are ticked. None when none is offered.
fn group(ui: &mut egui::Ui, elems: &mut Elems, id: String, p: &mut Map<String, Value>, keys: &[String], label: &str, strong: bool) -> Option<()> {
    let offered: Vec<&String> = keys.iter().filter(|k| p.contains_key(k.as_str())).collect();
    if offered.is_empty() {
        return None;
    }
    let ticked = offered.iter().filter(|k| p.get(k.as_str()).and_then(Value::as_bool) == Some(true)).count();
    let mut all = ticked == offered.len();
    let text = if strong { RichText::new(label).strong() } else { RichText::new(label) };
    let r = ui.add(egui::Checkbox::new(&mut all, text).indeterminate(ticked > 0 && ticked < offered.len()));
    elems.push((id, r.rect, label.to_owned()));
    if r.changed() {
        for k in offered {
            p.insert(k.clone(), json!(all));
        }
    }
    Some(())
}

/// Draw the dialog's body into `ui`: `p` its values, `info` from [`defaults`].
pub(super) fn body(ui: &mut egui::Ui, elems: &mut Elems, pre: &str, command: &str, params: &mut Value, info: &Value) {
    normalize(params);
    let Some(p) = params.as_object_mut() else { return };
    if command == PASTE {
        for (key, label) in [("from", tl!("From:")), ("to", tl!("To:"))] {
            ui.horizontal(|ui| {
                ui.label(label);
                let r = ui.label(RichText::new(info[key].as_str().unwrap_or_default()).strong());
                elems.push((format!("{pre}.{key}"), r.rect, info[key].as_str().unwrap_or_default().to_owned()));
            });
        }
        ui.horizontal(|ui| {
            ui.label(tl!("Keyframes:"));
            for (key, label) in [("maintain", tl!("Maintain Timing")), ("stretch", tl!("Stretch to Fit"))] {
                let r = ui.radio(p.get("keyframes").and_then(Value::as_str) == Some(key), label);
                elems.push((format!("{pre}.keyframes.{key}"), r.rect, label.to_owned()));
                if r.clicked() {
                    p.insert("keyframes".into(), json!(key));
                }
            }
        });
    } else {
        ui.label(RichText::new(tl!("Ticked attributes are removed from the selected clips.")).weak());
    }
    let owned = |keys: &[&str]| -> Vec<String> { keys.iter().map(|k| (*k).to_owned()).collect() };
    // Video: Motion and Opacity with their parameters, then Time Remapping
    let video = owned(&video_keys());
    if video.iter().any(|k| p.contains_key(k.as_str())) {
        ui.separator();
        group(ui, elems, format!("{pre}.{CATEGORY}video"), p, &video, tl!("Video"), true);
        ui.indent("attributes-video", |ui| {
            for (name, label, parts) in [("motion", tl!("Motion"), &motion()[..]), ("opacity", tl!("Opacity"), &opacity()[..])] {
                let keys: Vec<String> = parts.iter().map(|(k, _)| (*k).to_owned()).collect();
                if group(ui, elems, format!("{pre}.{name}"), p, &keys, label, false).is_some() {
                    ui.indent(("attributes", name), |ui| {
                        let shown: Vec<(&str, &str)> = parts.iter().copied().filter(|(k, _)| p.contains_key(*k)).collect();
                        egui::Grid::new(("attributes-grid", pre, name)).num_columns(2).show(ui, |ui| {
                            for (i, (key, label)) in shown.into_iter().enumerate() {
                                tick(ui, elems, pre, p, key, label);
                                if i % 2 == 1 {
                                    ui.end_row();
                                }
                            }
                        });
                    });
                }
            }
            tick(ui, elems, pre, p, "timeRemapping", tl!("Time Remapping"));
        });
    }
    // Audio, the effects the clips have, and the clip's own label and markers
    let effects: Vec<(String, String)> = info["effects"]
        .as_array()
        .map(|x| x.iter().filter_map(|e| Some((format!("{EFFECT}{}", e[0].as_str()?), crate::i18n::t(e[1].as_str()?).to_owned()))).collect())
        .unwrap_or_default();
    let audio: Vec<(String, String)> = audio().iter().map(|(k, l)| ((*k).to_owned(), (*l).to_owned())).collect();
    let clip: Vec<(String, String)> = clip().iter().map(|(k, l)| ((*k).to_owned(), (*l).to_owned())).collect();
    for (name, title, attributes) in [("audio", tl!("Audio"), audio), ("effects", tl!("Effects"), effects), ("clip", tl!("Clip"), clip)] {
        let keys: Vec<String> = attributes.iter().map(|(k, _)| k.clone()).collect();
        if !keys.iter().any(|k| p.contains_key(k.as_str())) {
            continue;
        }
        ui.separator();
        group(ui, elems, format!("{pre}.{CATEGORY}{name}"), p, &keys, title, true);
        let shown: Vec<&(String, String)> = attributes.iter().filter(|(k, _)| p.contains_key(k.as_str())).collect();
        ui.indent(("attributes", name), |ui| {
            egui::Grid::new(("attributes-grid", pre, name)).num_columns(2).show(ui, |ui| {
                for (i, (key, label)) in shown.into_iter().enumerate() {
                    tick(ui, elems, pre, p, key, label);
                    if i % 2 == 1 {
                        ui.end_row();
                    }
                }
            });
        });
    }
    if command == PASTE {
        ui.separator();
        tick(ui, elems, pre, p, SKIP, tl!("Don't show until next copy"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What an agent sets as a whole becomes the ticks it stands for, and OK sends a fixed effect
    /// whole only when every part is ticked, else its parameters, so masks not offered (the copied
    /// clip has none) are left alone.
    #[test]
    fn categories_and_old_keys_set_the_ticks_and_finish_sends_the_parts() {
        let mut all = json!({});
        for key in video_keys().into_iter().filter(|k| *k != MASKS).chain(["volume", "effect.gaussian_blur", "label", "markers"]) {
            all[key] = json!(true);
        }
        all["keyframes"] = json!("stretch");
        let p = finish(PASTE, &all);
        assert_eq!(p["motion"], true, "{p}");
        assert_eq!(p["opacity"], json!(["opacity", "blend"]), "no masks offered: they are left alone");
        assert_eq!((p["effects"].clone(), p["scaleTimes"].clone(), p["label"].clone()), (json!(["gaussian_blur"]), json!(true), json!(true)));
        // a category, a group, the old `effects` list and `scaleTimes`
        let mut set = all.clone();
        set["category.video"] = json!(false);
        set["opacity"] = json!(true);
        set["effects"] = json!([]);
        set["scaleTimes"] = json!(false);
        normalize(&mut set);
        for key in ["category.video", "opacity", "effects", "scaleTimes"] {
            assert!(set.get(key).is_none(), "{key} is taken away: {set}");
        }
        assert_eq!(set.get(MASKS), None, "a group sets only what is offered");
        let p = finish(PASTE, &set);
        assert_eq!(p["motion"], json!([]), "{p}");
        assert_eq!(p["opacity"], json!(["opacity", "blend"]));
        assert_eq!(p["effects"], json!([]));
        assert_eq!(p["scaleTimes"], false);
        assert_eq!(p["timeRemapping"], false);
        // Remove takes no label
        assert!(finish(REMOVE, &all).get("label").is_none());
        // nonsense is not a panic
        for bad in [json!(null), json!([1, 2]), json!({"category.video": "yes", "effects": 7, "motion": {}})] {
            let _ = finish(PASTE, &bad);
        }
    }
}
