//! Headless UI test of the Text panel's Transcript tab: the Transcribe button, the word view,
//! clicking words (In/Out from the selection) and extracting the selected text.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `transcript-*.png` there; without it no GPU is needed.

use std::sync::mpsc::{Sender, channel};

use egui_kittest::Harness;
use filmcraft_engine::Session;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

use crate::support::{AppHarness, Drive, builder, demo_session};

/// Reproducible redraw cost for a long sequence transcript, with and without many search hits.
/// Run alone with `--ignored --nocapture`; timings are observations, not CI thresholds.
#[test]
#[ignore = "manual transcript performance measurement"]
fn long_transcript_redraw_benchmark() {
    let mut d = Driver::demo();
    let item = d.harness.state().session.active_sequence().unwrap().audio_tracks[0].items[0].item;
    let words: Vec<Value> = (0..10_000)
        .map(|i| {
            json!({"text": "hello", "start": filmcraft_time::Tick::from_seconds_f64(i as f64 * 0.4).0,
            "end": filmcraft_time::Tick::from_seconds_f64(i as f64 * 0.4 + 0.3).0, "speaker": (i / 40) % 2})
        })
        .collect();
    d.ok(
        "engine.execute",
        json!({"command": "transcript.set", "params": {"item": item.0,
        "transcript": {"language": "en", "speakers": [{"name": "First"}, {"name": "Second"}], "words": words}}}),
    );
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.harness.state_mut().ui.text_tab = "Transcript".into();
    // Extend only the synthetic fixture clip so all 10,000 words are actually laid out.
    let session = &mut d.harness.state_mut().session;
    let id = session.state.active_sequence.unwrap();
    let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(id).unwrap();
    seq.audio_tracks[0].items.truncate(1);
    seq.audio_tracks[0].items[0].source_in = filmcraft_time::Tick::ZERO;
    seq.audio_tracks[0].items[0].duration = filmcraft_time::Tick::from_seconds_f64(4000.0);
    assert_eq!(filmcraft_engine::transcript::sequence_words(session).len(), 10_000);
    for query in ["", "hello"] {
        d.harness.state_mut().ui.transcript_search = query.into();
        d.frames(5);
        let mut times = Vec::new();
        for _ in 0..40 {
            let start = std::time::Instant::now();
            d.frames(1);
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        println!("transcript words=10000 query={query:?} p50_ms={:.3} p95_ms={:.3}", times[20], times[38]);
    }
}

struct Driver {
    harness: Harness<'static, FilmcraftApp>,
    tx: Sender<ControlRequest>,
    snapshots: Option<std::path::PathBuf>,
}

impl Drive for Driver {
    fn harness(&mut self) -> &mut AppHarness {
        &mut self.harness
    }

    fn sender(&self) -> &Sender<ControlRequest> {
        &self.tx
    }
}

impl Driver {
    fn demo() -> Self {
        let session = demo_session();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session).with_control(rx);
        let snapshots = std::env::var_os("FILMCRAFT_UI_SNAPSHOT_DIR").map(std::path::PathBuf::from);
        let mut b = builder();
        if snapshots.is_some() {
            b = b.wgpu();
        }
        let harness = b.build_eframe(move |_cc| app);
        let mut d = Driver { harness, tx, snapshots };
        d.frames(4);
        d
    }

    fn snapshot(&mut self, name: &str) {
        let Some(dir) = self.snapshots.clone() else { return };
        self.frames(2);
        match self.harness.render() {
            Ok(img) => {
                std::fs::create_dir_all(&dir).unwrap();
                img.save(dir.join(format!("transcript-{name}.png"))).unwrap();
            }
            Err(e) => eprintln!("snapshot {name} skipped: {e}"),
        }
    }
}

#[test]
fn transcript_tab_selects_and_extracts_words() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    assert_eq!(d.ids("text.transcript.generate"), vec!["text.transcript.generate".to_string()], "empty state offers Transcribe");

    // bring a transcript for the first A1 clip's media (as an agent without a speech model would)
    let mut probe = Session::default();
    probe.execute("file.openDemoProject", json!({})).unwrap();
    let a = probe.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let tk = |s: f64| a.source_in.0 + (s * filmcraft_time::TICKS_PER_SECOND as f64) as i64;
    let words: Vec<Value> = ["Hello", "um", "there", "friend."]
        .iter()
        .enumerate()
        .map(|(i, w)| json!({"text": w, "start": tk(0.5 + i as f64 * 0.5), "end": tk(0.9 + i as f64 * 0.5), "speaker": 0}))
        .collect();
    d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": a.item.0, "transcript": {"language": "en", "words": words}}}));
    d.frames(3);
    let ids = d.ids("text.transcript.word.");
    assert_eq!(ids.len(), 4, "{ids:?}");
    d.snapshot("words");

    d.ok("ui.click", json!({"id": "text.transcript.word.1"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.transcript.extract"}));
    d.frames(3);
    let r = d.ok("engine.execute", json!({"command": "transcript.inspect", "params": {}}));
    let left: Vec<&str> = r["words"].as_array().unwrap().iter().filter_map(|w| w["text"].as_str()).collect();
    assert_eq!(left, ["Hello", "there", "friend."]);
    assert_eq!(d.ids("text.transcript.word.").len(), 3);
}

/// The toolbar's Remove Pauses does what the command does, and all five buttons stay in reach in a
/// narrow panel.
#[test]
fn transcript_toolbar_removes_pauses() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    let item = demo_session().active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let tk = |s: f64| item.source_in.0 + (s * filmcraft_time::TICKS_PER_SECOND as f64) as i64;
    let words = json!([
        {"text": "Hello", "start": tk(0.5), "end": tk(0.9)},
        {"text": "there.", "start": tk(3.0), "end": tk(3.4)}
    ]);
    d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": item.item.0, "transcript": {"language": "en", "words": words}}}));
    d.frames(3);
    let gap = |d: &mut Driver| {
        let r = d.ok("engine.execute", json!({"command": "transcript.inspect", "params": {}}));
        let w = r["words"].as_array().unwrap();
        w[1]["start"].as_f64().unwrap() - w[0]["end"].as_f64().unwrap()
    };
    let before = gap(&mut d);
    assert!(before > 2.0, "the fixture starts with a long gap: {before}");

    d.harness.set_size(egui::vec2(737.0, 980.0));
    d.frames(3);
    for id in ["extract", "lift", "removeFillers", "removePauses", "createCaptions"] {
        let id = format!("text.transcript.{id}");
        assert!(d.ids(&id).contains(&id), "{id} in a narrow panel");
    }
    d.ok("ui.click", json!({"id": "text.transcript.removePauses"}));
    d.frames(3);
    let after = gap(&mut d);
    assert!(after < before / 2.0, "the pause was removed: {before} -> {after}");
}

/// The demo project with Text ▸ Search shown, no sequence open and `words` as the transcript of the
/// first audio clip's source, which it returns.
fn search_tab(words: Vec<Value>) -> (Driver, filmcraft_project::ItemId) {
    let mut d = Driver::demo();
    let item = d.app().session.active_sequence().unwrap().audio_tracks[0].items[0].item;
    if !words.is_empty() {
        d.exec("transcript.set", json!({"item": item.0, "transcript": {"words": words}}));
    }
    // no sequence open: a source is found though no open sequence uses it
    d.app().session.state.active_sequence = None;
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Search"}));
    d.frames(3);
    (d, item)
}

/// Draw frames until `done` (the search waits for typing to rest, then runs on a thread).
fn until(d: &mut Driver, what: &str, done: impl Fn(&mut Driver) -> bool) {
    for _ in 0..500 {
        d.frames(1);
        if done(d) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("still waiting for {what}");
}

/// The text of the search's status line.
fn search_status(d: &mut Driver) -> String {
    let v = d.ok("ui.elements", json!({"prefix": "text.search.status.0"}));
    v[0]["label"].as_str().unwrap_or_default().to_string()
}

#[test]
fn search_finds_words_in_unused_sources_and_opens_them_without_an_edit() {
    let s = filmcraft_time::TICKS_PER_SECOND;
    let (mut d, item) = search_tab(vec![
        json!({"text": "Hello,", "start": s, "end": s + s / 2}),
        json!({"text": "world!", "start": s + s / 2, "end": 2 * s}),
        json!({"text": "hello", "start": 3 * s, "end": 4 * s}),
    ]);
    d.ok("ui.click", json!({"id": "text.search.query"}));
    d.ok("ui.type", json!({"text": "hello world"}));
    until(&mut d, "the query's result", |d| d.ids("text.search.result.").len() == 1);
    assert!(search_status(&mut d).starts_with("1 result ·"), "{}", search_status(&mut d));
    d.snapshot("project-search");
    let project = d.app().session.project.clone();
    d.ok("ui.click", json!({"id": "text.search.result.0"}));
    d.frames(2);
    assert_eq!(d.app().session.state.source_item, Some(item));
    let rate = filmcraft_engine::clip_ops::source_view(&d.app().session, item).unwrap().rate;
    assert_eq!(d.app().session.state.source_playhead, rate.snap(filmcraft_time::Tick(s)));
    assert!(std::sync::Arc::ptr_eq(&project, &d.app().session.project), "opening a result leaves the project as it was");
}

#[test]
fn search_limits_are_told_in_the_panels_words_and_a_long_query_fits_the_byte_limit() {
    let (mut d, _) = search_tab(Vec::new());
    // 600 characters of two bytes each
    d.ok("ui.set", json!({"projectTranscriptQuery": "é".repeat(600)}));
    until(&mut d, "the long query's result", |d| search_status(d).contains("results ·"));
    assert!(d.app().ui.project_transcript_query.len() <= filmcraft_engine::transcript_search::MAX_QUERY_BYTES);
    d.ok("ui.set", json!({"projectTranscriptQuery": vec!["word"; 33].join(" ")}));
    until(&mut d, "the refusal", |d| search_status(d).contains("Use at most 32 words"));
}
