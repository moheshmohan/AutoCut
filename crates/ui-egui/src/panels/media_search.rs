//! Text ▸ Search: spoken words in every transcribed source of the project, including sources no
//! sequence uses. A result opens its source in the Source monitor at the words
//! (`transcript.openSearchResult`); the document is not changed.
//!
//! The search runs on a snapshot of the project, never as one long read on the UI thread. On the
//! desktop it runs in a cancellable worker thread; the web build reads a bounded amount in each
//! frame ([`STEP_WORDS`]). A newer query or project drops an unfinished search, so only the latest
//! query's results are shown.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak, mpsc};

use egui::{Align2, Rect, Sense, vec2};
use filmcraft_engine::transcript_search::{self, QueryError, Report};
use filmcraft_project::{ItemId, Project};
use filmcraft_time::{FrameRate, TimeDisplay, format_time};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::theme::Tokens;

/// Results shown at most.
const LIMIT: usize = 100;
/// How long the query rests before it is searched, so typing does not start a search per key.
const DEBOUNCE_MS: u128 = 200;
/// Words read per frame when searching on the UI thread: about a millisecond of work. Very long
/// words cost more of it ([`transcript_search::Scan::step`]).
const STEP_WORDS: usize = 20_000;
/// The height of a result: the words found, then where they are.
const ROW_H: f32 = 42.0;

/// Why a search gave no report. Text is translated when shown: the worker thread has no
/// interface language.
#[derive(Debug)]
pub(crate) enum Failure {
    Query(QueryError),
    Panicked,
    Stopped,
    Spawn(String),
}

impl Failure {
    fn text(&self) -> String {
        match self {
            Failure::Query(QueryError::TooLong) => tlf!("Use a query of at most {count} bytes.", count = transcript_search::MAX_QUERY_BYTES),
            Failure::Query(QueryError::TooManyWords) => tlf!("Use at most {count} words.", count = transcript_search::MAX_QUERY_WORDS),
            Failure::Query(QueryError::BadLimit) | Failure::Panicked | Failure::Stopped => tl!("The search failed; the project is unchanged.").to_owned(),
            Failure::Spawn(error) => tlf!("The search could not start: {error}", error = error),
        }
    }
}

type Answer = std::result::Result<Report, Failure>;

struct Worker {
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<Answer>,
}

/// A search spread over frames on the UI thread, with the project snapshot it reads.
struct Stepped {
    project: Arc<Project>,
    scan: transcript_search::Scan,
}

pub(crate) struct Search {
    /// The frame rate of each result's source, for the answer it was read for.
    rates: Option<(Arc<Answer>, HashMap<ItemId, FrameRate>)>,
    project: Weak<Project>,
    query: String,
    changed: Option<web_time::Instant>,
    worker: Option<Worker>,
    stepped: Option<Stepped>,
    /// Search on the UI thread in steps of [`STEP_WORDS`] instead of a worker thread: the web build
    /// (no threads), and tests of its path.
    inline: bool,
    answer: Option<Arc<Answer>>,
}

impl Default for Search {
    fn default() -> Self {
        Search {
            rates: None,
            project: Weak::new(),
            query: String::new(),
            changed: None,
            worker: None,
            stepped: None,
            inline: cfg!(target_arch = "wasm32"),
            answer: None,
        }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        if let Some(w) = &self.worker {
            w.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Search {
    /// Follow `project` and `query`; true while an answer is still to come.
    fn update(&mut self, project: &Arc<Project>, query: &str) -> bool {
        let project_key = Arc::downgrade(project);
        if !self.project.ptr_eq(&project_key) || self.query != query {
            self.project = project_key;
            self.query = query.to_owned();
            self.changed = Some(web_time::Instant::now());
            self.answer = None;
            if let Some(w) = &self.worker {
                w.cancel.store(true, Ordering::Relaxed);
            }
            // only the latest query's result is shown: an unfinished scan is dropped
            self.stepped = None;
        }
        if self.stepped.as_mut().is_some_and(|s| s.scan.step(&s.project, STEP_WORDS))
            && let Some(done) = self.stepped.take()
        {
            self.answer = Some(Arc::new(Ok(done.scan.into_report())));
        }
        if let Some(w) = &self.worker {
            let answer = match w.rx.try_recv() {
                Ok(answer) => Some(answer),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(Failure::Stopped)),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(answer) = answer {
                if !w.cancel.load(Ordering::Relaxed) {
                    self.answer = Some(Arc::new(answer));
                }
                self.worker = None;
            }
        }
        if self.worker.is_none() && self.stepped.is_none() && self.changed.is_some_and(|at| at.elapsed().as_millis() >= DEBOUNCE_MS) {
            self.changed = None;
            if !self.query.trim().is_empty() {
                self.start(project);
            }
        }
        self.worker.is_some() || self.stepped.is_some() || self.changed.is_some()
    }

    fn start(&mut self, project: &Arc<Project>) {
        if self.inline {
            // the first step runs next frame: this one only checks the query
            match transcript_search::Scan::new(project, &self.query, LIMIT) {
                Ok(scan) => self.stepped = Some(Stepped { project: project.clone(), scan }),
                Err(error) => self.answer = Some(Arc::new(Err(Failure::Query(error)))),
            }
            return;
        }
        let project = project.clone();
        let query = self.query.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let token = cancel.clone();
        let (tx, rx) = mpsc::channel();
        let task = move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                transcript_search::search(&project, &query, LIMIT, || !token.load(Ordering::Relaxed)).map_err(Failure::Query)
            }))
            .unwrap_or(Err(Failure::Panicked));
            let _ = tx.send(result);
        };
        match std::thread::Builder::new().name("transcript-search".into()).spawn(task) {
            Ok(_) => self.worker = Some(Worker { cancel, rx }),
            Err(e) => self.answer = Some(Arc::new(Err(Failure::Spawn(e.to_string())))),
        }
    }

    /// A scan is waiting for its next step on the UI thread, so the next frame should come now.
    fn stepping(&self) -> bool {
        self.stepped.is_some()
    }
}

/// The frame rate of each result's source, read once per answer rather than for every row in every
/// frame.
fn rates_for(session: &filmcraft_engine::Session, answer: &Answer) -> HashMap<ItemId, FrameRate> {
    let mut rates = HashMap::new();
    if let Ok(report) = answer {
        for hit in &report.matches {
            rates.entry(hit.item).or_insert_with(|| filmcraft_engine::clip_ops::source_view(session, hit.item).map(|v| v.rate).unwrap_or_default());
        }
    }
    rates
}

/// Keep a query within the engine's byte limit, at a character boundary: a typed, pasted or
/// `ui.set` query is searched, not refused.
fn clamp_query(query: &mut String) {
    if query.len() > transcript_search::MAX_QUERY_BYTES {
        let mut end = transcript_search::MAX_QUERY_BYTES;
        while !query.is_char_boundary(end) {
            end -= 1;
        }
        query.truncate(end);
    }
}

/// What the lines under the field say: the result count and any notice, a refusal, or what the tab
/// does.
fn status(answer: Option<&Answer>, busy: bool) -> Vec<String> {
    match answer {
        None if busy => vec![tl!("Searching…").to_string()],
        None => vec![tl!("Find spoken words in any transcribed source, including unused clips.").to_string()],
        Some(Err(failure)) => vec![failure.text()],
        Some(Ok(report)) => {
            let (count, sources, missing) = (report.matches.len(), report.transcribed_sources, report.untranscribed_sources);
            let mut lines = vec![if count == 1 {
                tlf!("1 result · {sources} transcribed · {missing} not transcribed", sources = sources, missing = missing)
            } else {
                tlf!("{count} results · {sources} transcribed · {missing} not transcribed", count = count, sources = sources, missing = missing)
            }];
            if report.incomplete {
                lines.push(tl!("Search limit reached. Refine your query.").to_string());
            }
            if report.skipped_words > 0 {
                lines.push(tlf!("{count} words over 8 KB were not searched.", count = report.skipped_words));
            }
            if report.out_of_range_matches > 0 {
                lines.push(tlf!("{count} matches lie outside their source and are not listed.", count = report.out_of_range_matches));
            }
            lines
        }
    }
}

pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let area = Rect::from_min_max(rect.min + vec2(10.0, 2.0), rect.max - vec2(10.0, 4.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area).id_salt("text-search"));
    let ui = &mut child;
    clamp_query(&mut app.ui.project_transcript_query);
    let width = ui.available_width().clamp(48.0, 420.0);
    let field = crate::widgets::search_field(ui, &mut app.ui.project_transcript_query, tl!("Search all transcripts"), width, &t);
    app.auto.add_response("text.search.query", &field, "Search all transcripts");
    clamp_query(&mut app.ui.project_transcript_query);
    if app.media_search.update(&app.session.project, &app.ui.project_transcript_query) {
        if app.media_search.stepping() {
            ui.ctx().request_repaint();
        } else {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
        }
    }
    let answer = app.media_search.answer.clone();
    let busy = answer.is_none() && !app.ui.project_transcript_query.trim().is_empty();
    for (i, line) in status(answer.as_deref(), busy).into_iter().enumerate() {
        let r = ui.label(egui::RichText::new(&line).size(11.5).color(t.text_dim));
        app.auto.add(&format!("text.search.status.{i}"), r.rect, &line);
    }
    let Some(answer) = answer else { return };
    if !app.media_search.rates.as_ref().is_some_and(|(read, _)| Arc::ptr_eq(read, &answer)) {
        app.media_search.rates = Some((answer.clone(), rates_for(&app.session, &answer)));
    }
    let Ok(report) = answer.as_ref() else { return };
    let mut open: Option<Value> = None;
    let list = ui.available_rect_before_wrap();
    ui.painter().rect_filled(list, 3.0, t.app_bg);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list.shrink(4.0)).id_salt("text-search-list"));
    egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("text-search-scroll").show(&mut child, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        if report.matches.is_empty() {
            ui.label(egui::RichText::new(tl!("No matching words.")).size(12.0).color(t.text_dim));
        }
        for (index, hit) in report.matches.iter().enumerate() {
            let rate = app.media_search.rates.as_ref().and_then(|(_, rates)| rates.get(&hit.item)).copied().unwrap_or_default();
            let tc = |at| format_time(at, rate, false, TimeDisplay::Timecode, 48_000);
            let place = format!("{} – {}  ·  {}", tc(hit.start), tc(hit.end), hit.name);
            // a row takes the keyboard's focus: arrow keys read through the results, Enter opens one
            let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
            if resp.gained_focus() {
                ui.scroll_to_rect(row, None);
            }
            if ui.is_rect_visible(row) {
                if resp.hovered() || resp.has_focus() {
                    ui.painter().rect_filled(row, 3.0, if resp.has_focus() { t.row_selected } else { t.hover });
                }
                let p = ui.painter().with_clip_rect(row.intersect(ui.clip_rect()));
                p.text(row.min + vec2(8.0, 12.0), Align2::LEFT_CENTER, &hit.context, Tokens::ui(12.5), t.text);
                p.text(row.min + vec2(8.0, 29.0), Align2::LEFT_CENTER, &place, Tokens::ui(11.0), t.text_dim);
            }
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{} · {place}", hit.context)));
            app.auto.add_response(&format!("text.search.result.{index}"), &resp, &hit.context);
            if resp.clicked() {
                open = Some(json!({"item": hit.item.0, "from": hit.from, "to": hit.to}));
            }
            resp.on_hover_text(&hit.context);
        }
    });
    if let Some(params) = open {
        match app.session.execute("transcript.openSearchResult", params) {
            Ok(_) => app.show_panel(PanelKind::Source),
            Err(e) => app.ui.status = e.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_engine::Session;

    /// A search on the UI thread in steps, as the web build runs it: it finishes in frames, with no
    /// thread to wait for. The worker thread is driven by the UI tests (`media_search_ui`).
    fn stepped() -> Search {
        let mut search = Search::default();
        search.inline = true;
        search
    }

    /// Run `query` to its answer: past the debounce, then frame by frame.
    fn finish(search: &mut Search, project: &Arc<Project>, query: &str) {
        search.update(project, query);
        search.changed = Some(web_time::Instant::now() - std::time::Duration::from_millis(250));
        for _ in 0..1000 {
            if !search.update(project, query) {
                return;
            }
        }
        panic!("search did not finish");
    }

    #[test]
    fn cached_results_survive_playhead_and_refresh_after_undo_and_replacement() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let item = s.active_sequence().unwrap().audio_tracks[0].items[0].item;
        s.execute("transcript.set", json!({"item":item.0,"transcript":{"words":[{"text":"hello","start":0,"end":100}]}})).unwrap();
        let mut cache = stepped();
        finish(&mut cache, &s.project, "hello");
        let answer = cache.answer.clone().unwrap();
        assert_eq!(answer.as_ref().as_ref().unwrap().matches.len(), 1);
        s.set_playhead(filmcraft_time::Tick(123));
        assert!(!cache.update(&s.project, "hello"));
        assert!(Arc::ptr_eq(&answer, cache.answer.as_ref().unwrap()));
        s.execute("transcript.delete", json!({"items":[item.0]})).unwrap();
        finish(&mut cache, &s.project, "hello");
        assert!(cache.answer.as_ref().unwrap().as_ref().as_ref().unwrap().matches.is_empty());
        s.undo();
        finish(&mut cache, &s.project, "hello");
        assert_eq!(cache.answer.as_ref().unwrap().as_ref().as_ref().unwrap().matches.len(), 1);
        s.execute("file.openDemoProject", json!({"force": true})).unwrap();
        finish(&mut cache, &s.project, "hello");
        assert!(cache.answer.as_ref().unwrap().as_ref().as_ref().unwrap().matches.is_empty());
    }

    #[test]
    fn the_web_path_searches_in_steps_and_a_newer_query_replaces_an_unfinished_one() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let item = s.active_sequence().unwrap().audio_tracks[0].items[0].item;
        // a long ordinary transcript whose only "needle" is its last word
        let count = 3 * STEP_WORDS;
        let words: Vec<_> = (0..count)
            .map(|i| json!({"text": if i + 1 == count { "needle" } else { "filler" }, "start": i as i64 * 1000, "end": i as i64 * 1000 + 900}))
            .collect();
        s.execute("transcript.set", json!({"item":item.0,"transcript":{"words":words}})).unwrap();
        let mut search = stepped();
        search.update(&s.project, "needle");
        search.changed = Some(web_time::Instant::now() - std::time::Duration::from_millis(250));
        search.update(&s.project, "needle");
        for _ in 0..2 {
            assert!(search.update(&s.project, "needle"), "a long search is still running");
        }
        assert!(search.stepping() && search.answer.is_none(), "it is spread over frames, not read in one");
        // a second query interrupts it, and only that query's result is shown
        assert!(search.update(&s.project, "filler"));
        assert!(!search.stepping(), "the unfinished scan is dropped at once");
        finish(&mut search, &s.project, "filler");
        let report = search.answer.as_ref().unwrap().as_ref().as_ref().unwrap();
        assert!(!report.matches.is_empty());
        assert!(report.matches.iter().all(|hit| hit.text == "filler"), "no result of the interrupted query");
        // left alone, the long search finishes over several frames and finds the last word
        finish(&mut search, &s.project, "needle");
        let report = search.answer.as_ref().unwrap().as_ref().as_ref().unwrap();
        assert_eq!(report.matches.len(), 1);
        assert_eq!(report.scanned_words, count);
    }
}
