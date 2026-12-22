//! `ui.dialog.set|confirm|cancel`, upstream FilmCraft's dialog methods, over AutoCut's dialog drafts
//! (`docs/control-protocol.md`): Quick Short (`quickShort`), Dub Pack (`dubPack`), the Edit / Clip /
//! File dialogs and the unsaved-changes prompts (`panels::clip_dialogs`, `UiState::clip_dialog`) and
//! the menu dialogs (`panels::menu_dialogs`, `UiState::extras.dialog`). `ui.inspect` lists the open
//! ones under `dialogs`, in drawing order: the last is on top.
//!
//! A dialog is named by `dialog`: `"top"` (the default), its id from `dialogs` (the automation
//! prefix of a Clip or menu dialog, such as `makeSubclip` or `find`; `quickShort`; `dubPack`), its
//! kind (`clipDialog`, `menuDialog`) or its command (`clip.makeSubclip`). `ui.dialog.confirm` and
//! `ui.dialog.cancel` press the same buttons as a click, through each dialog's own `act`; the
//! `ui.set` keys (`quickShort`, `dubPack`, `clipDialog`, `menuDialog`) keep working.

use serde_json::{Map, Value, json};

use crate::FilmcraftApp;

/// Most fields one `ui.dialog.set` may set.
pub const MAX_FIELDS: usize = 256;
/// Longest field name or choice taken.
pub const MAX_NAME: usize = 256;

/// The dialogs these methods drive, in drawing order (`panels::dialogs::show`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Clip,
    Menu,
    QuickShort,
    DubPack,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Clip => "clipDialog",
            Kind::Menu => "menuDialog",
            Kind::QuickShort => "quickShort",
            Kind::DubPack => "dubPack",
        }
    }
}

/// One open dialog.
struct Open {
    kind: Kind,
    id: String,
    command: Option<String>,
}

/// The open dialogs, in drawing order (the last is on top).
fn open_dialogs(app: &FilmcraftApp) -> Vec<Open> {
    let mut open = Vec::new();
    for (kind, draft) in [(Kind::Clip, app.ui.clip_dialog.as_ref()), (Kind::Menu, app.ui.extras.dialog.as_ref())] {
        if let Some(d) = draft {
            let prefix = if kind == Kind::Clip { crate::panels::clip_dialogs::prefix(&d.command) } else { crate::panels::menu_dialogs::prefix(&d.command) };
            // a draft of a command with no dialog is closed by its panel on the next frame
            if let Some(prefix) = prefix {
                open.push(Open { kind, id: prefix.to_string(), command: Some(d.command.clone()) });
            }
        }
    }
    if app.ui.quick_short.is_some() {
        open.push(Open { kind: Kind::QuickShort, id: Kind::QuickShort.name().into(), command: None });
    }
    if app.ui.dub_pack.is_some() {
        open.push(Open { kind: Kind::DubPack, id: Kind::DubPack.name().into(), command: None });
    }
    open
}

/// The buttons `ui.dialog.confirm` presses (`choice`), the first being the default.
fn choices(kind: Kind, command: Option<&str>) -> &'static [&'static str] {
    match kind {
        Kind::QuickShort => &["go"],
        Kind::DubPack => &["go", "plan"],
        Kind::Clip => command.map_or(&["ok"], crate::panels::clip_dialogs::choices),
        Kind::Menu => &["ok"],
    }
}

/// A draft's fields as JSON, without its `error` (reported apart).
fn fields(app: &FilmcraftApp, kind: Kind) -> (Value, String) {
    let mut draft = match kind {
        Kind::QuickShort => serde_json::to_value(&app.ui.quick_short).unwrap_or_default(),
        Kind::DubPack => serde_json::to_value(&app.ui.dub_pack).unwrap_or_default(),
        Kind::Clip | Kind::Menu => {
            let d = if kind == Kind::Clip { app.ui.clip_dialog.as_ref() } else { app.ui.extras.dialog.as_ref() };
            return d.map_or((Value::Null, String::new()), |d| (d.params.clone(), d.error.clone()));
        }
    };
    let error = draft.as_object_mut().and_then(|o| o.remove("error")).and_then(|e| e.as_str().map(str::to_string)).unwrap_or_default();
    (draft, error)
}

/// `ui.inspect` → `dialogs`: the open dialogs these methods drive, `{id, kind, command?, fields,
/// error, choices}`, in drawing order (the last is on top).
pub fn list(app: &FilmcraftApp) -> Value {
    Value::Array(
        open_dialogs(app)
            .into_iter()
            .map(|o| {
                let (fields, error) = fields(app, o.kind);
                json!({"id": o.id, "kind": o.kind.name(), "command": o.command, "fields": fields, "error": error, "choices": choices(o.kind, o.command.as_deref())})
            })
            .collect(),
    )
}

/// A short string parameter `key`, checked: `Ok(None)` when absent or null.
fn name_param<'a>(p: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.is_empty() && s.len() <= MAX_NAME => Ok(Some(s)),
        Some(_) => Err(format!("`{key}` must be a non-empty string of at most {MAX_NAME} bytes")),
    }
}

/// The dialog `p` names (`dialog`; `"top"` when absent).
fn resolve(app: &FilmcraftApp, p: &Value) -> Result<Open, String> {
    let want = name_param(p, "dialog").map_err(|e| format!("{e}: \"top\" or an id from ui.inspect → dialogs"))?.unwrap_or("top");
    let mut open = open_dialogs(app);
    let ids = || open_dialogs(app).iter().map(|o| o.id.clone()).collect::<Vec<_>>().join(", ");
    if open.is_empty() {
        return Err("no dialog is open (ui.inspect → dialogs; open one with ui.menu.invoke)".into());
    }
    if want == "top" {
        return open.pop().ok_or_else(|| "no dialog is open".to_string());
    }
    let found = open.into_iter().find(|o| o.id == want || o.kind.name() == want || o.command.as_deref() == Some(want));
    found.ok_or_else(|| format!("no open dialog `{want}` (open: {})", ids()))
}

/// The `(field, value)` pairs of a `ui.dialog.set`: `{field, value}`, or `fields` as a list of
/// `{field, value}` or an object.
fn field_values(p: &Value) -> Result<Vec<(String, Value)>, String> {
    let pair = |f: &Value| -> Result<(String, Value), String> {
        let field = name_param(f, "field")?.ok_or("need `field` (a string)")?;
        let value = f.get("value").ok_or_else(|| format!("need `value` for field `{field}`"))?;
        Ok((field.to_string(), value.clone()))
    };
    match p.get("fields") {
        None | Some(Value::Null) => Ok(vec![pair(p)?]),
        Some(Value::Array(list)) if list.len() <= MAX_FIELDS => list.iter().map(pair).collect(),
        Some(Value::Object(map)) if map.len() <= MAX_FIELDS => map
            .iter()
            .map(|(k, v)| {
                if k.is_empty() || k.len() > MAX_NAME {
                    Err(format!("a field name is empty or longer than {MAX_NAME} bytes"))
                } else {
                    Ok((k.clone(), v.clone()))
                }
            })
            .collect(),
        Some(Value::Array(_) | Value::Object(_)) => Err(format!("at most {MAX_FIELDS} fields at once")),
        Some(_) => Err("`fields` is a list of {field, value} or an object of field: value".into()),
    }
}

/// Set fields of dialog `o`, all or none.
fn set(app: &mut FilmcraftApp, o: &Open, pairs: Vec<(String, Value)>) -> Result<(), String> {
    match o.kind {
        Kind::QuickShort | Kind::DubPack => {
            // only the draft's own fields: an unknown one would otherwise be dropped silently
            let (current, _) = fields(app, o.kind);
            let known: Vec<&String> = current.as_object().map(|m| m.keys().collect()).unwrap_or_default();
            let mut patch = Map::new();
            for (field, value) in pairs {
                if !known.contains(&&field) {
                    let names: Vec<&str> = known.iter().map(|s| s.as_str()).collect();
                    return Err(format!("`{}` has no field `{field}` (fields: {})", o.id, names.join(", ")));
                }
                patch.insert(field, value);
            }
            let patch = Value::Object(patch);
            if o.kind == Kind::QuickShort { crate::panels::quick_short::patch(app, &patch) } else { crate::panels::dub_pack::patch(app, &patch) }
        }
        Kind::Clip | Kind::Menu => {
            let d = if o.kind == Kind::Clip { app.ui.clip_dialog.as_mut() } else { app.ui.extras.dialog.as_mut() };
            let Some(d) = d else { return Err(format!("`{}` is not open", o.id)) };
            // the parameters the command takes; a non-object (never made by the dialogs) is refused
            let Some(params) = d.params.as_object_mut() else { return Err(format!("`{}` has no fields to set", o.id)) };
            for (field, value) in pairs {
                params.insert(field, value);
            }
            Ok(())
        }
    }
}

/// Whether dialog `o` (the same kind and command) is still open.
fn still_open(app: &FilmcraftApp, o: &Open) -> bool {
    open_dialogs(app).iter().any(|n| n.kind == o.kind && n.command == o.command)
}

/// Press `action` on dialog `o`.
fn press(app: &mut FilmcraftApp, ctx: &egui::Context, o: &Open, action: &str) {
    match o.kind {
        Kind::QuickShort => crate::panels::quick_short::act(app, action),
        Kind::DubPack => crate::panels::dub_pack::act(app, action),
        Kind::Clip => {
            if let Some(d) = app.ui.clip_dialog.clone() {
                crate::panels::clip_dialogs::act(app, ctx, d, action);
            }
        }
        Kind::Menu => {
            if let Some(d) = app.ui.extras.dialog.clone() {
                crate::panels::menu_dialogs::act(app, d, action);
            }
        }
    }
}

/// `ui.dialog.set|confirm|cancel`; `None` for another method.
pub fn handle(app: &mut FilmcraftApp, ctx: &egui::Context, method: &str, p: &Value) -> Option<Result<Value, String>> {
    let run = |app: &mut FilmcraftApp| -> Result<Value, String> {
        if !(p.is_object() || p.is_null()) {
            return Err(format!("{method} takes an object of parameters"));
        }
        let o = resolve(app, p)?;
        match method {
            "ui.dialog.set" => {
                let pairs = field_values(p)?;
                set(app, &o, pairs)?;
                let (fields, error) = fields(app, o.kind);
                Ok(json!({"dialog": o.id, "fields": fields, "error": error}))
            }
            "ui.dialog.confirm" => {
                let offered = choices(o.kind, o.command.as_deref());
                let choice = match name_param(p, "choice")? {
                    // no default there: overwriting is chosen, never assumed
                    None | Some("ok") if o.command.as_deref() == Some(crate::panels::clip_dialogs::SAVE_CONFLICT) => {
                        return Err(format!("`{}` needs a `choice`: {}", o.id, offered.join(", ")));
                    }
                    None => offered.first().copied().unwrap_or("ok"),
                    // OK is the default button of every dialog
                    Some("ok") => offered.first().copied().unwrap_or("ok"),
                    Some(c) => {
                        offered.iter().copied().find(|x| *x == c).ok_or_else(|| format!("`{}` has no choice `{c}` (choices: {})", o.id, offered.join(", ")))?
                    }
                };
                press(app, ctx, &o, choice);
                let open = still_open(app, &o);
                let error = if open { fields(app, o.kind).1 } else { String::new() };
                Ok(json!({"dialog": o.id, "choice": choice, "open": open, "error": error}))
            }
            _ => {
                press(app, ctx, &o, "cancel");
                Ok(json!({"dialog": o.id, "open": still_open(app, &o)}))
            }
        }
    };
    matches!(method, "ui.dialog.set" | "ui.dialog.confirm" | "ui.dialog.cancel").then(|| run(app))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> FilmcraftApp {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        FilmcraftApp::new(session)
    }

    fn call(app: &mut FilmcraftApp, method: &str, p: Value) -> Result<Value, String> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(app, &egui::Context::default(), method, &p)))
            .expect("hostile dialog parameters must not panic")
            .expect("a dialog method")
    }

    #[test]
    fn nothing_open_is_an_error_and_other_methods_are_not_taken() {
        let mut a = app();
        assert!(handle(&mut a, &egui::Context::default(), "ui.set", &json!({})).is_none());
        for m in ["ui.dialog.set", "ui.dialog.confirm", "ui.dialog.cancel"] {
            let e = call(&mut a, m, json!({"dialog": "top", "field": "topic", "value": "x"})).unwrap_err();
            assert!(e.contains("no dialog is open"), "{m}: {e}");
        }
        assert_eq!(list(&a), json!([]));
    }

    #[test]
    fn quick_short_fields_are_set_all_or_nothing_and_cancel_closes() {
        let mut a = app();
        crate::panels::quick_short::patch(&mut a, &json!({})).unwrap();
        let r = call(&mut a, "ui.dialog.set", json!({"dialog": "quickShort", "field": "topic", "value": "robots"})).unwrap();
        assert_eq!(r["fields"]["topic"], "robots");
        assert_eq!(a.ui.quick_short.as_ref().unwrap().topic, "robots");
        let r = call(&mut a, "ui.dialog.set", json!({"fields": [{"field": "seconds", "value": 45}, {"field": "platform", "value": "shorts"}]})).unwrap();
        assert_eq!((r["fields"]["seconds"].as_f64(), r["fields"]["platform"].as_str()), (Some(45.0), Some("shorts")));
        // an unknown field, a value of the wrong type: nothing changes
        for bad in [json!({"fields": {"seconds": 20, "nope": 1}}), json!({"fields": [{"field": "seconds", "value": 20}, {"field": "topic", "value": 5}]})] {
            assert!(call(&mut a, "ui.dialog.set", bad.clone()).is_err(), "{bad}");
            assert_eq!(a.ui.quick_short.as_ref().unwrap().seconds, 45.0, "{bad}");
        }
        let listed = list(&a);
        assert_eq!((listed[0]["id"].as_str(), listed[0]["choices"].clone()), (Some("quickShort"), json!(["go"])));
        assert!(call(&mut a, "ui.dialog.confirm", json!({"choice": "plan"})).unwrap_err().contains("no choice"));
        assert_eq!(call(&mut a, "ui.dialog.cancel", json!({})).unwrap(), json!({"dialog": "quickShort", "open": false}));
        assert!(a.ui.quick_short.is_none());
    }

    #[test]
    fn a_confirm_that_cannot_start_keeps_the_dialog_open_with_its_reason() {
        let mut a = app();
        crate::panels::dub_pack::patch(&mut a, &json!({"languages": []})).unwrap();
        let r = call(&mut a, "ui.dialog.confirm", json!({"dialog": "dubPack", "choice": "plan"})).unwrap();
        assert_eq!((r["open"].clone(), r["choice"].clone()), (json!(true), json!("plan")));
        assert!(!r["error"].as_str().unwrap().is_empty(), "{r}");
        crate::panels::quick_short::patch(&mut a, &json!({"source": "folder", "folder": ""})).unwrap();
        // the top dialog is the one drawn last: Dub Pack
        assert_eq!(list(&a).as_array().unwrap().last().unwrap()["id"], "dubPack");
        let r = call(&mut a, "ui.dialog.confirm", json!({"dialog": "quickShort"})).unwrap();
        assert_eq!((r["open"].clone(), r["choice"].clone()), (json!(true), json!("go")));
        assert!(!r["error"].as_str().unwrap().is_empty());
    }

    #[test]
    fn clip_dialogs_are_named_by_prefix_kind_or_command_and_ok_runs_the_command() {
        let mut a = app();
        let clip = a.session.active_sequence().unwrap().video_tracks[0].items[0].id;
        a.session.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        // the menu entry without parameters opens the dialog
        assert_eq!(crate::panels::clip_dialogs::route(&mut a, "clip.speedDuration", &json!({})).unwrap().unwrap(), json!({"dialog": "speedDuration"}));
        for name in ["speedDuration", "clipDialog", "clip.speedDuration", "top"] {
            let r = call(&mut a, "ui.dialog.set", json!({"dialog": name, "field": "speed", "value": 50.0})).unwrap();
            assert_eq!(r["fields"]["speed"], 50.0, "{name}");
        }
        assert!(call(&mut a, "ui.dialog.set", json!({"dialog": "find", "field": "x", "value": 1})).unwrap_err().contains("speedDuration"));
        let r = call(&mut a, "ui.dialog.confirm", json!({})).unwrap();
        assert_eq!((r["open"].clone(), r["choice"].clone()), (json!(false), json!("ok")), "{r}");
        assert!(a.ui.clip_dialog.is_none());
    }

    #[test]
    fn hostile_parameters_are_refused_without_a_panic() {
        let mut a = app();
        crate::panels::quick_short::patch(&mut a, &json!({})).unwrap();
        let long = "x".repeat(MAX_NAME + 1);
        let many: Vec<Value> = (0..=MAX_FIELDS).map(|i| json!({"field": "topic", "value": i.to_string()})).collect();
        for p in [
            json!([1, 2]),
            json!("top"),
            json!({"dialog": 5, "field": "topic", "value": "x"}),
            json!({"dialog": "", "field": "topic", "value": "x"}),
            json!({"dialog": long.clone(), "field": "topic", "value": "x"}),
            json!({"field": "topic"}),
            json!({"field": 3, "value": "x"}),
            json!({"field": long.clone(), "value": "x"}),
            json!({"fields": "topic"}),
            json!({"fields": [1]}),
            json!({"fields": many}),
            json!({"fields": {"": 1}}),
        ] {
            assert!(call(&mut a, "ui.dialog.set", p.clone()).is_err(), "{p}");
        }
        for p in [json!({"choice": 1}), json!({"choice": long}), json!({"choice": "delete"})] {
            assert!(call(&mut a, "ui.dialog.confirm", p.clone()).is_err(), "{p}");
        }
        assert!(a.ui.quick_short.is_some(), "nothing was pressed");
        // a Clip dialog whose parameters are not an object (never made by the dialogs)
        a.ui.quick_short = None;
        a.ui.clip_dialog = Some(crate::state::ClipDialogDraft { command: "clip.nest".into(), params: json!([1]), info: json!(7), error: String::new() });
        assert!(call(&mut a, "ui.dialog.set", json!({"field": "name", "value": "x"})).is_err());
    }
}
