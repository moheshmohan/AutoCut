//! The agent UI contract (`docs/agent-ui-contract.md`): every `ui.*` method, `ui.set` key,
//! `ui.inspect` field and automation id that something outside ui-egui relies on (the MCP `ui_*`
//! tools and the bridge, the CLI, recipes, runbooks and docs, other crates' tests), checked
//! against the real app, headless. The list is the doc's table, read at run time, so the doc and
//! the test can't drift apart: after a UI swap, this test is what proves parity.
//!
//! Each state of the doc's States table gets a fresh app; its steps run in order, then every
//! entry in that state is checked: a method answers `ok`, a `ui.set` key is accepted (and reads
//! back where the entry says), an inspect field is present, an automation id is registered.
//! Entries marked `live:` need a live app (a presented frame, a GPU, a device) and are skipped with
//! their reason. All failures are reported together.
//!
//! `AGENT_CONTRACT_STATE=<state>` checks one state only, and `AGENT_CONTRACT_DUMP=<prefix>` prints
//! the ids registered under a prefix in each state checked (both for editing the doc).

use std::collections::BTreeMap;
use std::sync::mpsc::Sender;

use filmcraft_engine::Session;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Map, Value, json};

use crate::support::{AppHarness, Drive, builder, demo_session, launch};

/// Times an id is looked for, two frames and [`ID_WAIT`] apart, before it counts as missing:
/// about 3 s, for what is computed off the UI thread while the other test modules load the machine.
const ID_PATIENCE: usize = 100;
const ID_WAIT: std::time::Duration = std::time::Duration::from_millis(30);

/// The contract, relative to this crate.
const DOC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/agent-ui-contract.md");

struct Driver {
    harness: AppHarness,
    tx: Sender<ControlRequest>,
}

impl Drive for Driver {
    fn harness(&mut self) -> &mut AppHarness {
        &mut self.harness
    }

    fn sender(&self) -> &Sender<ControlRequest> {
        &self.tx
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Method,
    Set,
    Inspect,
    Id,
}

#[derive(Clone, Debug, PartialEq)]
enum Check {
    /// Nothing to send (an inspect field, an id).
    None,
    /// A method's params, or a `ui.set` key's value with where `ui.inspect` reads it back: JSON
    /// once its placeholders are filled.
    Json(String, Option<Readback>),
    /// Needs a live app: the reason.
    Live(String),
}

/// Where a `ui.set` value reads back in `ui.inspect`, and the value expected there when it is not
/// the one set (an enum's own spelling, say).
#[derive(Clone, Debug, PartialEq)]
struct Readback {
    path: String,
    expected: Option<String>,
}

#[derive(Clone, Debug)]
struct Entry {
    line: usize,
    kind: Kind,
    name: String,
    check: Check,
    state: String,
    relied_on: String,
}

/// One step towards a state: a control method and its params, or a held pointer (`press`,
/// `move`: `{id}` or `{x, y}`).
#[derive(Clone, Debug)]
struct Step {
    method: String,
    /// JSON once its placeholders are filled.
    params: String,
}

/// Every placeholder as `0`: enough to check that a step or check is JSON.
const DUMMY: [(&str, &str); 11] = [
    ("$audioClip", "0"),
    ("$audioItem", "0"),
    ("$caption", "0"),
    ("$clip2", "0"),
    ("$clip", "0"),
    ("$itemBin", "0"),
    ("$item", "0"),
    ("$lastItem", "0"),
    ("$seq", "0"),
    ("$tmp", "0"),
    ("$topClip", "0"),
];

/// `text` as JSON, its placeholders filled with `values`.
fn json_with(text: &str, values: &[(&str, String)]) -> Result<Value, String> {
    let text = fill(text, values);
    serde_json::from_str(&text).map_err(|e| format!("`{text}`: {e}"))
}

/// Whether `text` is JSON once its placeholders are filled.
fn checked_json(text: &str) -> Result<String, String> {
    let dummy: Vec<(&str, String)> = DUMMY.iter().map(|(k, v)| (*k, v.to_string())).collect();
    json_with(text, &dummy).map(|_| text.to_string())
}

/// How a state starts, and its steps.
#[derive(Clone, Debug)]
struct State {
    demo: bool,
    steps: Vec<Step>,
}

/// The text of each `` `code` `` span in `cell`.
fn spans(cell: &str) -> Vec<String> {
    cell.split('`').skip(1).step_by(2).map(str::to_string).collect()
}

/// The rows of the table under heading `heading`: (line number, cells).
fn table(doc: &str, heading: &str) -> Result<Vec<(usize, Vec<String>)>, String> {
    let mut lines = doc.lines().enumerate().skip_while(|(_, l)| l.trim() != heading);
    if lines.next().is_none() {
        return Err(format!("no `{heading}` section"));
    }
    let mut rows = Vec::new();
    let mut header = true;
    for (i, l) in lines {
        let l = l.trim();
        if l.starts_with("## ") {
            break;
        }
        if !l.starts_with('|') {
            continue;
        }
        if header {
            header = false;
            continue;
        }
        if l.starts_with("|---") || l.starts_with("| ---") {
            continue;
        }
        let cells: Vec<String> = l.trim_matches('|').split('|').map(|c| c.trim().to_string()).collect();
        rows.push((i + 1, cells));
    }
    Ok(rows)
}

/// A step written `method {json}` or `method`.
fn step(text: &str) -> Result<Step, String> {
    let (method, params) = text.split_once(' ').unwrap_or((text, ""));
    let params = if params.trim().is_empty() { "{}".to_string() } else { checked_json(params).map_err(|e| format!("step `{text}`: {e}"))? };
    Ok(Step { method: method.to_string(), params })
}

/// The doc's states and entries.
fn parse(doc: &str) -> Result<(BTreeMap<String, State>, Vec<Entry>), String> {
    let mut states = BTreeMap::new();
    for (line, cells) in table(doc, "## States")? {
        let [name, steps] = cells.as_slice() else { return Err(format!("line {line}: a state row has 2 cells")) };
        let mut spans = spans(steps).into_iter();
        let demo = match spans.next().as_deref() {
            Some("demo") => true,
            Some("empty") => false,
            other => return Err(format!("line {line}: a state starts with `demo` or `empty`, not {other:?}")),
        };
        let steps = spans.map(|s| step(&s)).collect::<Result<Vec<_>, _>>().map_err(|e| format!("line {line}: {e}"))?;
        let name = spans_or_text(name);
        if states.insert(name.clone(), State { demo, steps }).is_some() {
            return Err(format!("line {line}: state `{name}` twice"));
        }
    }
    let mut entries = Vec::new();
    for (line, cells) in table(doc, "## Contract")? {
        let [kind, name, check, state, relied_on] = cells.as_slice() else {
            return Err(format!("line {line}: a contract row has 5 cells, not {}", cells.len()));
        };
        let kind = match kind.as_str() {
            "method" => Kind::Method,
            "set" => Kind::Set,
            "inspect" => Kind::Inspect,
            "id" => Kind::Id,
            k => return Err(format!("line {line}: unknown kind `{k}`")),
        };
        let name = spans_or_text(name);
        let check = if let Some(reason) = check.strip_prefix("live:") {
            Check::Live(reason.trim().to_string())
        } else {
            let parts = spans(check);
            let json = |v: &str| checked_json(v).map_err(|e| format!("line {line}: check {e}"));
            match parts.as_slice() {
                [] => Check::None,
                [v] => Check::Json(json(v)?, None),
                [v, path] => Check::Json(json(v)?, Some(Readback { path: path.clone(), expected: None })),
                [v, path, expected] => Check::Json(json(v)?, Some(Readback { path: path.clone(), expected: Some(json(expected)?) })),
                _ => return Err(format!("line {line}: a check is `json`, `json` → `path` (= `json`), or live: reason")),
            }
        };
        match (kind, &check) {
            (Kind::Method | Kind::Set, Check::None) => return Err(format!("line {line}: a {kind:?} entry needs a check")),
            (Kind::Inspect | Kind::Id, Check::Json(..)) => return Err(format!("line {line}: a {kind:?} entry takes no check")),
            _ => {}
        }
        let state = spans_or_text(state);
        if !states.contains_key(&state) {
            return Err(format!("line {line}: no state `{state}`"));
        }
        if relied_on.is_empty() {
            return Err(format!("line {line}: say where `{name}` is relied on"));
        }
        entries.push(Entry { line, kind, name, check, state, relied_on: relied_on.clone() });
    }
    Ok((states, entries))
}

/// A cell's one code span, else its text.
fn spans_or_text(cell: &str) -> String {
    spans(cell).into_iter().next().unwrap_or_else(|| cell.to_string())
}

fn read_doc() -> String {
    std::fs::read_to_string(DOC).unwrap_or_else(|e| panic!("{DOC}: {e}"))
}

/// The values of the placeholders in names and steps, read from the app now: `$clip` and `$clip2`
/// (the first and second clips on V1), `$topClip` (the first clip on the highest video track that
/// has one), `$audioClip` (the first on A1), `$item` (the project item of `$clip`), `$lastItem`
/// (the newest project item), `$caption` (the first caption of the first caption track), `$seq`,
/// and `$tmp` (a folder of this process's own under the system's temporary folder).
fn placeholders(d: &mut Driver) -> Vec<(&'static str, String)> {
    let app = d.app();
    let tmp = std::env::temp_dir().join(format!("fc-agent-contract-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let mut out = vec![("$tmp", tmp.to_string_lossy().replace('\\', "/"))];
    if let Some(seq) = app.session.state.active_sequence {
        out.push(("$seq", seq.0.to_string()));
    }
    if let Some(item) = app.session.project.items.values().map(|i| i.id.0).max() {
        out.push(("$lastItem", item.to_string()));
    }
    if let Some(seq) = app.session.active_sequence() {
        let v1 = seq.video_tracks.first().map(|t| t.items.as_slice()).unwrap_or_default();
        if let Some(c) = v1.first() {
            out.push(("$clip", c.id.0.to_string()));
            out.push(("$item", c.item.0.to_string()));
            if let Some(bin) = bin_of(&app.session.project.root, c.item) {
                out.push(("$itemBin", bin.to_string()));
            }
        }
        if let Some(c) = v1.get(1) {
            out.push(("$clip2", c.id.0.to_string()));
        }
        if let Some(c) = seq.video_tracks.iter().rev().find_map(|t| t.items.first()) {
            out.push(("$topClip", c.id.0.to_string()));
        }
        if let Some(c) = seq.audio_tracks.first().and_then(|t| t.items.first()) {
            out.push(("$audioClip", c.id.0.to_string()));
            out.push(("$audioItem", c.item.0.to_string()));
        }
        if let Some(c) = seq.caption_tracks.first().and_then(|t| t.captions.first()) {
            out.push(("$caption", c.id.0.to_string()));
        }
    }
    // longest first, so no name is replaced inside a longer one
    out.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
    out
}

/// The id of the bin under `bin` (itself included) that holds `item`.
fn bin_of(bin: &filmcraft_engine::project::Bin, item: filmcraft_engine::project::ItemId) -> Option<u64> {
    use filmcraft_engine::project::BinEntry;
    if bin.children.iter().any(|e| matches!(e, BinEntry::Item(i) if *i == item)) {
        return Some(bin.id.0);
    }
    bin.children.iter().find_map(|e| match e {
        BinEntry::Bin(b) => bin_of(b, item),
        BinEntry::Item(_) => None,
    })
}

fn fill(text: &str, values: &[(&str, String)]) -> String {
    values.iter().fold(text.to_string(), |t, (k, v)| t.replace(k, v))
}

/// `{"a": {"b": value}}` for `a.b`.
fn nested(path: &str, value: Value) -> Value {
    path.rsplit('.').fold(value, |inner, key| {
        let mut m = Map::new();
        m.insert(key.to_string(), inner);
        Value::Object(m)
    })
}

/// The value at dotted `path` (array indices as numbers), if present.
fn at<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(v, |v, key| match v {
        Value::Object(m) => m.get(key),
        Value::Array(a) => key.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => None,
    })
}

/// Equal JSON, numbers by value (`40` is `40.0`).
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same(x, y)),
        (Value::Object(x), Value::Object(y)) => x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w))),
        _ => a == b,
    }
}

impl Driver {
    fn start(state: &State) -> Self {
        let session = if state.demo { demo_session() } else { Session::default() };
        let (harness, tx) = launch(session, builder());
        let mut d = Driver { harness, tx };
        d.frames(4);
        d
    }

    /// The point `{id}` or `{x, y}` names, now.
    fn point(&mut self, p: &Value) -> Option<egui::Pos2> {
        if let Some(id) = p["id"].as_str() {
            let e = self.app().auto.find(id)?;
            return Some(egui::pos2(e.rect[0] + e.rect[2] * 0.5, e.rect[1] + e.rect[3] * 0.5));
        }
        Some(egui::pos2(p["x"].as_f64()? as f32, p["y"].as_f64()? as f32))
    }

    fn run(&mut self, s: &Step) -> Result<(), String> {
        let values = placeholders(self);
        let params = json_with(&s.params, &values)?;
        match s.method.as_str() {
            // the window asked to close (Quit, Cmd+Q, its close button, the OS)
            "close" => {
                self.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
                self.frames(3);
                Ok(())
            }
            "press" | "move" => {
                let at = self.point(&params).ok_or_else(|| format!("{} {params}: no such point", s.method))?;
                let input = self.harness.input_mut();
                input.events.push(egui::Event::PointerMoved(at));
                if s.method == "press" {
                    input.events.push(egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Default::default(),
                    });
                }
                self.frames(3);
                Ok(())
            }
            m => {
                let r = self.call(m, params.clone());
                self.frames(3);
                if r["ok"] == true { Ok(()) } else { Err(format!("step {m} {params}: {r}")) }
            }
        }
    }

    /// Check one entry; `Err` says why it does not hold.
    fn check(&mut self, e: &Entry) -> Result<(), String> {
        let values = placeholders(self);
        let name = fill(&e.name, &values);
        match (&e.kind, &e.check) {
            (Kind::Method, Check::Json(params, _)) => {
                let r = self.call(&name, json_with(params, &values)?);
                self.frames(2);
                if r["ok"] == true { Ok(()) } else { Err(format!("answered {r}")) }
            }
            (Kind::Set, Check::Json(value, readback)) => {
                let value = json_with(value, &values)?;
                let r = self.call("ui.set", nested(&name, value.clone()));
                if r["ok"] != true {
                    return Err(format!("ui.set answered {r}"));
                }
                self.frames(2);
                let Some(Readback { path, expected }) = readback else { return Ok(()) };
                let want = match expected {
                    Some(e) => json_with(e, &values)?,
                    None => value,
                };
                let inspect = self.ok("ui.inspect", json!({}));
                match at(&inspect, path) {
                    Some(v) if same(&want, v) => Ok(()),
                    Some(v) => Err(format!("reads back {v} at {path}, not {want}")),
                    None => Err(format!("nothing at {path} in ui.inspect")),
                }
            }
            (Kind::Inspect, _) => {
                let inspect = self.ok("ui.inspect", json!({}));
                at(&inspect, &name).map(|_| ()).ok_or_else(|| format!("no `{name}` in ui.inspect"))
            }
            (Kind::Id, _) => {
                // some appear a few frames late (a scope computed off the UI thread, a texture)
                for _ in 0..ID_PATIENCE {
                    if self.has(&name) {
                        return Ok(());
                    }
                    std::thread::sleep(ID_WAIT);
                    self.frames(2);
                }
                // what is there instead, to fix the doc or find the regression
                let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s).to_string();
                let near: Vec<String> = self.ids(&stem).into_iter().take(12).collect();
                Err(format!("not registered (under `{stem}`: {near:?})"))
            }
            _ => Ok(()),
        }
    }
}

/// The doc's tables parse: every row has its cells, every state exists, every check is JSON.
#[test]
fn the_contract_parses() {
    let (states, entries) = parse(&read_doc()).unwrap();
    assert!(!states.is_empty() && !entries.is_empty());
    for kind in [Kind::Method, Kind::Set, Kind::Inspect, Kind::Id] {
        assert!(entries.iter().any(|e| e.kind == kind), "no {kind:?} entries");
    }
    // every state is used
    for name in states.keys() {
        assert!(entries.iter().any(|e| &e.state == name), "state `{name}` has no entries");
    }
    // a contract lists each thing once per state
    let mut seen = std::collections::HashSet::new();
    for e in &entries {
        assert!(seen.insert((e.kind as u8, e.name.clone(), e.state.clone())), "line {}: `{}` twice in `{}`", e.line, e.name, e.state);
    }
}

/// Every control method the MCP server and the CLI send to the live app is in the contract.
#[test]
fn the_mcp_and_cli_methods_are_in_the_contract() {
    let (_, entries) = parse(&read_doc()).unwrap();
    let methods: Vec<&str> = entries.iter().filter(|e| e.kind == Kind::Method).map(|e| e.name.as_str()).collect();
    let server = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../automation/src/server.rs")).unwrap();
    let bridge = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../automation/src/bridge.rs")).unwrap();
    let mut used = Vec::new();
    for text in [&server, &bridge] {
        for pat in ["self.ui(\"", "b.call(\"", "self.call(\""] {
            for part in text.split(pat).skip(1) {
                if let Some(m) = part.split('"').next() {
                    used.push(m.to_string());
                }
            }
        }
    }
    used.sort();
    used.dedup();
    assert!(used.iter().any(|m| m == "ui.screenshot"), "{used:?}");
    for m in used {
        assert!(methods.contains(&m.as_str()), "the MCP server or bridge sends `{m}`, which the contract does not list");
    }
}

/// Every entry holds in its state.
#[test]
fn every_contract_entry_holds() {
    let (states, entries) = parse(&read_doc()).unwrap();
    let only = std::env::var("AGENT_CONTRACT_STATE").ok();
    let dump = std::env::var("AGENT_CONTRACT_DUMP").ok();
    let mut failures = Vec::new();
    let (mut checked, mut skipped) = (0usize, Vec::new());
    for (name, state) in &states {
        if only.as_ref().is_some_and(|o| o != name) {
            continue;
        }
        let mine: Vec<&Entry> = entries.iter().filter(|e| &e.state == name).collect();
        // a state whose entries all need a live app is not reached here either
        if mine.iter().all(|e| matches!(e.check, Check::Live(_))) {
            skipped.extend(mine.iter().filter_map(|e| match &e.check {
                Check::Live(reason) => Some(format!("{} ({reason})", e.name)),
                _ => None,
            }));
            continue;
        }
        // a step that panics (no answer in time) fails its state, not the whole run
        let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut d = Driver::start(state);
            match state.steps.iter().find_map(|s| d.run(s).err()) {
                Some(e) => Err(e),
                None => Ok(d),
            }
        }))
        .unwrap_or_else(|_| Err("a step panicked".into()));
        let mut d = match started {
            Ok(d) => d,
            Err(e) => {
                failures.push(format!("state `{name}`: {e} (its {} entries not checked)", mine.len()));
                continue;
            }
        };
        if let Some(prefix) = &dump {
            eprintln!("state `{name}` ids under `{prefix}`: {:?}", d.ids(prefix));
        }
        for e in mine {
            if let Check::Live(reason) = &e.check {
                skipped.push(format!("{} ({reason})", e.name));
                continue;
            }
            checked += 1;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| d.check(e))).unwrap_or_else(|_| Err("panicked".into()));
            if let Err(why) = r {
                failures.push(format!("line {}: {:?} `{}` in `{name}` (relied on by {}): {why}", e.line, e.kind, e.name, e.relied_on));
            }
        }
    }
    eprintln!("agent UI contract: {checked} checked, {} skipped as live-only:", skipped.len());
    for s in &skipped {
        eprintln!("  skipped {s}");
    }
    assert!(failures.is_empty(), "{} of {checked} entries do not hold:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn the_parser_reads_cells_steps_and_checks() {
    let doc = "## States\n\n| state | steps |\n|---|---|\n| `a` | `demo` `ui.panel.show {\"panel\": \"Effects\"}` `press {\"id\": \"x\"}` |\n\n\
               ## Contract\n\n| kind | name | check | state | relied on by |\n|---|---|---|---|---|\n\
               | id | `x.$clip` | | `a` | docs |\n| set | `generate.mode` | `\"image\"` → `ui.generate.mode` | `a` | docs |\n\
               | method | `ui.screenshot` | live: a frame | `a` | MCP |\n";
    let (states, entries) = parse(doc).unwrap();
    assert_eq!(states["a"].steps.len(), 2);
    assert!(states["a"].demo);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[1].check, Check::Json("\"image\"".into(), Some(Readback { path: "ui.generate.mode".into(), expected: None })));
    assert_eq!(
        json_with("{\"clips\": [$clip], \"path\": \"$tmp/a\"}", &[("$clip", "7".into()), ("$tmp", "/t".into())]).unwrap(),
        json!({"clips": [7], "path": "/t/a"})
    );
    assert!(checked_json("{\"clips\": [$clip]}").is_ok() && checked_json("{nope").is_err());
    assert_eq!(entries[2].check, Check::Live("a frame".into()));
    assert_eq!(nested("a.b", json!(1)), json!({"a": {"b": 1}}));
    assert_eq!(at(&json!({"a": [{"b": 2}]}), "a.0.b"), Some(&json!(2)));
    assert!(same(&json!({"x": 40}), &json!({"x": 40.0, "y": 1})));
    for bad in [
        "## States\n| s | t |\n|---|---|\n| `a` | `nope` |\n## Contract\n",
        "## States\n| s | t |\n|---|---|\n| `a` | `demo` |\n## Contract\n| k | n | c | s | r |\n|---|---|---|---|---|\n| id | `x` | | `b` | docs |\n",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
}
