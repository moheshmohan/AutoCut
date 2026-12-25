//! Long exports over MCP (docs/agents.md § Long exports): `file.exportMedia` (and the other
//! [`LONG_COMMANDS`]: voice cloning, neural music, model downloads, Google Photos and YouTube
//! uploads, YouTube sign-ins, Instagram Reels and sign-ins, AutoCut showcase jobs, recipe runs,
//! waits for review comments and review packets' filmstrips; and those whose waited answer the
//! engine puts together, [`waited::takes`]) with `wait: true` runs as a background engine job; the
//! server reports its progress as MCP `notifications/progress` (when the request carried a
//! `progressToken`) and stops it on
//! `notifications/cancelled`, deleting an export's partial output (an upload's file is the
//! user's and is never touched). The session lock is only held for short polls, so other
//! requests are answered while the job runs.

use std::path::Path;
use std::time::{Duration, SystemTime};

use filmcraft_engine::waited::{self, Waiter};
use rmcp::RoleServer;
use rmcp::model::{CallToolResult, ContentBlock as Content, ProgressNotificationParam, ProgressToken};
use rmcp::service::{Peer, RequestContext};
use serde_json::{Value, json};

use crate::server::FilmcraftMcp;

/// Engine commands that block until their job is done when called with `wait: true`.
pub const LONG_COMMANDS: &[&str] = &[
    "file.exportMedia",
    "export.quick",
    "tts.cloneVoice",
    "tts.downloadVoices",
    "tts.downloadCloneModel",
    "music.generateNeural",
    "motion.render",
    "composition.import",
    "effectcraft.renderTemplate",
    "sequence.motionStrips",
    "music.downloadNeuralModel",
    "music.downloadSoundfont",
    "music.preview",
    "photos.upload",
    "youtube.upload",
    "youtube.connect",
    "youtube.captions",
    "youtube.localize",
    "instagram.publish",
    "instagram.connect",
    "publish.run",
    "publish.fixCopy",
    "autocut.analyze",
    "autocut.showcasePlan",
    "autocut.makeShowcase",
    "autocut.showcaseBuild",
    "autocut.shorts",
    "autocut.malayalamScript",
    "autocut.trailer",
    "autocut.roughCut",
    "autocut.quick",
    "autocut.direct",
    "media.understandSpeech",
    "sequence.autoReframe",
    "clip.autoReframe",
    "sequence.autoRedact",
    "clip.autoRedact",
    "redact.downloadModels",
    "recipe.run",
    "review.inbox",
    "review.packet",
    "dub.plan",
    "dub.make",
    "file.import",
];

/// Whether `id` writes the movie its answer's `path` names (a job stopped on the way leaves a part).
pub(crate) fn exports(id: &str) -> bool {
    matches!(id, "file.exportMedia" | "export.quick")
}

/// Long commands whose `wait` is part of what they do (`review.inbox` waits for a new comment):
/// their job is started with `job: true` and `wait` left as asked ([`job_params`]).
const WAITS_IN_A_JOB: &[&str] = &["review.inbox"];

/// The parts of a finished job's `jobs.list` entry a long call's answer carries besides
/// `result`: an export's offline media, an upload's new media item, what a showcase job made, the
/// clip a neural music job placed, what a YouTube job did (the channel connected, the video uploaded),
/// what an Instagram job did (the account connected, the Reel published), a fixed copy's file and checks,
/// what an Auto Reframe made (the new sequence, the clips followed), what an Auto Redact hid
/// (per clip, and why the rest was not), what a recipe ran, what speech understanding found, what a
/// scene index found, what a motion graphics render made (its checks, files, item and clip), the
/// motion filmstrips' sheets and findings, the review comments a wait returned, a dub pack's plan
/// or manifest.
pub const JOB_EXTRAS: &[&str] = &[
    "offlineMedia",
    "upload",
    "showcase",
    "music",
    "youtube",
    "instagram",
    "publish",
    "reframe",
    "redact",
    "recipe",
    "speech",
    "scenes",
    "motion",
    "motionStrips",
    "review",
    "dub",
];

/// How often the job is polled (and at most how often progress is reported).
const POLL: Duration = Duration::from_millis(100);

/// Whether a process that ends after command `id` has to wait for the job it starts (the CLI's
/// headless mode: a job left running there dies with the process, and what it made is lost): every
/// command that declares a `wait`, except those whose waiting is the work itself
/// ([`WAITS_IN_A_JOB`]), which wait only when asked.
pub fn waits_for_its_job(id: &str) -> bool {
    !WAITS_IN_A_JOB.contains(&id) && filmcraft_engine::find_command(id).is_some_and(|c| c.params.contains("\"wait\""))
}

/// The job a long command's answer `start` names: its own `job`, or the one an import's ingest
/// started (`ingest.job.job`), and whether it is the latter. The import is done by then, so a
/// failure of its ingest belongs in the answer's `errors` ([`add_error`]) and is not the command's.
pub fn started_job(start: &Value) -> Option<(u64, bool)> {
    let own = start.get("job").and_then(Value::as_u64).map(|j| (j, false));
    own.or_else(|| start.pointer("/ingest/job/job").and_then(Value::as_u64).map(|j| (j, true)))
}

/// Add `e` to the `errors` of the answer `v`.
pub fn add_error(v: &mut Value, e: &str) {
    let Some(o) = v.as_object_mut() else { return };
    if let Some(list) = o.entry("errors").or_insert_with(|| json!([])).as_array_mut() {
        list.push(json!(e));
    }
}

/// Whether `command_run {id, params}` is a long call this module runs.
pub fn is_long(id: &str, params: &Value) -> bool {
    (LONG_COMMANDS.contains(&id) || waited::takes(id)) && waited::asks_to_wait(id, params)
}

/// The parameters a long call's job is started with: `wait: false` (the job runs in the
/// background and its answer is read from `jobs.list`), or for a command whose waiting is the
/// work itself ([`WAITS_IN_A_JOB`]) `job: true` with `wait` kept.
pub fn job_params(id: &str, params: &mut Value) {
    if !WAITS_IN_A_JOB.contains(&id) {
        waited::as_job(id, params);
    } else if let Some(p) = params.as_object_mut() {
        p.insert("job".into(), json!(true));
    }
}

/// Sends `notifications/progress` for one request; progress only ever increases.
struct Reporter {
    peer: Peer<RoleServer>,
    token: Option<ProgressToken>,
    last: f64,
}

impl Reporter {
    async fn report(&mut self, done: f64, total: f64, message: &str) {
        let Some(token) = self.token.clone() else { return };
        if total <= 0.0 || done <= self.last {
            return;
        }
        self.last = done;
        let mut p = ProgressNotificationParam::new(token, done).with_total(total);
        if !message.is_empty() {
            p = p.with_message(message);
        }
        let _ = self.peer.notify_progress(p).await;
    }
}

impl FilmcraftMcp {
    /// Run `id` (a [`LONG_COMMANDS`] entry, `wait: true`) as a job, reporting progress and
    /// honouring cancellation.
    pub(crate) async fn run_long(&self, id: &str, mut params: Value, context: &RequestContext<RoleServer>) -> CallToolResult {
        let started = SystemTime::now();
        job_params(id, &mut params);
        let start = match self.run(id, params).await {
            Ok(v) => v,
            Err(e) => return CallToolResult::error(vec![Content::text(e.to_string())]),
        };
        let mut waiter = None;
        let start = match Waiter::new(id, start) {
            Ok(w) => {
                let job = w.job();
                waiter = Some(w);
                json!({"job": job})
            }
            // nothing to do (a made copy taken off again)
            Err(start) if waited::takes(id) => return CallToolResult::success(vec![Content::text(serde_json::to_string_pretty(&start).unwrap_or_default())]),
            Err(start) => start,
        };
        let Some((job, ingest)) = started_job(&start) else {
            // nothing left to do (a model already installed, a preview already rendered, an import
            // with nothing to ingest)
            if start.get("job").is_some_and(Value::is_null) || id == "file.import" {
                return CallToolResult::success(vec![Content::text(serde_json::to_string_pretty(&start).unwrap_or_default())]);
            }
            return CallToolResult::error(vec![Content::text(format!("{id} started no job: {start}"))]);
        };
        let path = start.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
        let mut rep = Reporter { peer: context.peer.clone(), token: context.meta.get_progress_token(), last: 0.0 };
        loop {
            let state = self.job_state(job).await;
            let finished = state.as_ref().is_none_or(|j| j["finished"].as_bool() == Some(true));
            if let Some(j) = &state {
                let (done, total) = (j["done"].as_f64().unwrap_or(0.0), j["total"].as_f64().unwrap_or(0.0));
                rep.report(done, total, j["status"].as_str().unwrap_or_default()).await;
            }
            // the engine knows what this one answers, and when its job is all done
            if let Some(w) = &mut waiter {
                match state.as_ref().map_or_else(|| Some(Err(format!("{id}: job {job} is gone"))), |j| w.see(j)) {
                    Some(Ok(v)) => return CallToolResult::success(vec![Content::text(serde_json::to_string_pretty(&v).unwrap_or_default())]),
                    Some(Err(e)) => return CallToolResult::error(vec![Content::text(e)]),
                    None => {}
                }
            } else if finished {
                let extras: Vec<(&str, Value)> = JOB_EXTRAS.iter().filter_map(|k| Some((*k, state.as_ref()?.get(*k)?.clone()))).collect();
                // (a motion render whose import failed after its checks passed says so in `motion`)
                let motion_error = state.as_ref().and_then(|j| j.get("motion")?.get("error")?.as_str().map(str::to_string));
                let result = state.map(|j| j["result"].clone()).unwrap_or(Value::Null);
                let failed = result.get("error").and_then(Value::as_str).or(motion_error.as_deref());
                if let Some(e) = failed.filter(|_| ingest) {
                    let mut out = start;
                    add_error(&mut out, &format!("ingest: {e}"));
                    return CallToolResult::success(vec![Content::text(serde_json::to_string_pretty(&out).unwrap_or_default())]);
                }
                if let Some(e) = failed {
                    let what = if exports(id) { "export".to_string() } else { format!("`{id}`") };
                    return CallToolResult::error(vec![Content::text(format!("{what} failed: {e}"))]);
                }
                let mut out = start;
                if let Some(o) = out.as_object_mut() {
                    o.insert("result".into(), result);
                    for (k, v) in extras {
                        o.insert(k.into(), v);
                    }
                }
                return CallToolResult::success(vec![Content::text(serde_json::to_string_pretty(&out).unwrap_or_default())]);
            }
            tokio::select! {
                _ = context.ct.cancelled() => break,
                _ = tokio::time::sleep(POLL) => {}
            }
        }
        // Cancelled: stop the job at its next batch / chunk and wait for the worker. Only an
        // export's partial file is deleted: the `path` of an upload is the user's own file.
        let _ = self.run("jobs.cancel", json!({"job": job})).await;
        for _ in 0..600 {
            if self.job_state(job).await.is_none_or(|j| j["finished"].as_bool() == Some(true)) {
                break;
            }
            tokio::time::sleep(POLL).await;
        }
        if exports(id) {
            remove_partial(&path, started);
        }
        CallToolResult::error(vec![Content::text("cancelled")])
    }

    /// The job's `jobs.list` entry.
    async fn job_state(&self, job: u64) -> Option<Value> {
        let jobs = self.run("jobs.list", json!({})).await.ok()?;
        jobs.as_array()?.iter().find(|j| j["id"].as_u64() == Some(job)).cloned()
    }
}

/// Delete what an interrupted export wrote, and nothing else: the output file itself, the numbered
/// stills of an image sequence (`<stem><3+ digits>.<same extension>`, only when the output is a
/// PNG/TIFF/BMP/JPEG/Targa/DPX sequence) and the caption sidecar
/// (`<stem>.srt` / `<stem>.vtt`), each only if it was written since `since`. Other files that
/// merely share the name's stem (`<stem>.aep`, `<stem>2.psd`, `<stem>1.mp4` beside a movie, …) are
/// never touched, even when they were saved during the export.
pub fn remove_partial(path: &str, since: SystemTime) {
    let p = Path::new(path);
    let (Some(dir), Some(stem), Some(file)) = (p.parent(), p.file_stem().and_then(|s| s.to_str()), p.file_name().and_then(|s| s.to_str())) else {
        return;
    };
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or_default();
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    // file times are coarser than the clock
    let since = since.checked_sub(Duration::from_secs(1)).unwrap_or(since);
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if is_export_output(name, file, stem, ext) && e.metadata().is_ok_and(|m| m.is_file() && m.modified().is_ok_and(|t| t >= since)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Whether `name` is a file an export to `file` (`stem` + `.ext`) writes.
fn is_export_output(name: &str, file: &str, stem: &str, ext: &str) -> bool {
    if name == file {
        return true;
    }
    let Some(rest) = name.strip_prefix(stem) else { return false };
    if let Some(sidecar) = rest.strip_prefix('.') {
        return sidecar.eq_ignore_ascii_case("srt") || sidecar.eq_ignore_ascii_case("vtt");
    }
    // image sequence: the frame number (at least three digits, like `image_sequence_path`), then the
    // output's own extension; movies and audio are a single file, so numbered neighbours are not theirs
    if !is_sequence_extension(ext) {
        return false;
    }
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    digits >= 3 && rest.get(digits..).is_some_and(|r| r.strip_prefix('.').is_some_and(|x| x == ext))
}

/// Whether an export to a file with extension `ext` writes an image sequence (one still per frame).
fn is_sequence_extension(ext: &str) -> bool {
    use filmcraft_engine::export::Format;
    Format::from_name(ext).is_some_and(Format::is_image_sequence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_review_wait_runs_as_a_job_that_keeps_waiting() {
        assert!(is_long("review.inbox", &json!({"wait": true})) && !is_long("review.inbox", &json!({})));
        assert!(JOB_EXTRAS.contains(&"review"));
        let mut p = json!({"wait": true, "timeout": 30});
        job_params("review.inbox", &mut p);
        assert_eq!(p, json!({"wait": true, "timeout": 30, "job": true}));
        assert!(is_long("review.packet", &json!({"wait": true})));
        let mut p = json!({"wait": true, "path": "x.mp4"});
        job_params("file.exportMedia", &mut p);
        assert_eq!(p, json!({"wait": false, "path": "x.mp4"}));
    }

    /// Every command that takes a `wait` is one a short-lived process has to wait for: all the long
    /// ones, and the queue, proxies, previews and the rest that no list named. `review.inbox` is
    /// the one whose `wait` means "until there is a new comment".
    #[test]
    fn a_process_waits_for_every_command_with_a_job_of_its_own() {
        for id in LONG_COMMANDS.iter().filter(|id| **id != "review.inbox") {
            assert!(waits_for_its_job(id), "{id} is long, but declares no `wait`");
        }
        for id in ["export.queue.add", "file.projectManager", "media.createProxies", "sequence.renderInToOut", "clip.stabilize360", "masks.track"] {
            assert!(waits_for_its_job(id), "{id}");
        }
        for id in ["review.inbox", "jobs.list", "project.inspect", "no.such.command"] {
            assert!(!waits_for_its_job(id), "{id}");
        }
    }

    /// An agent waiting for a command never makes the app's window stand still: a new command with
    /// a `wait` belongs in the engine's `waited` table, or in [`LONG_COMMANDS`].
    #[test]
    fn no_command_an_agent_waits_for_holds_up_the_app() {
        // (waits for a cancelled export to stop: a moment)
        let brief = ["export.queue.cancel"];
        let mut seen = 0;
        for c in filmcraft_engine::command_specs().iter().filter(|c| c.params.contains("\"wait\"")) {
            assert!(is_long(c.id, &json!({"wait": true})) || brief.contains(&c.id), "{} would hold up the window", c.id);
            assert!(!(LONG_COMMANDS.contains(&c.id) && waited::takes(c.id)), "{} is in both lists", c.id);
            seen += 1;
        }
        assert!(seen > 90, "{seen}");
    }

    /// These work on a file until it is written unless told not to wait: no `wait` is needed for
    /// them to be long.
    #[test]
    fn processing_a_file_never_holds_up_the_app() {
        for id in ["audio.enhanceFile", "audio.keepSpeakers", "audio.removeSpeakers"] {
            let mut p = json!({"path": "a.wav", "out": "b.wav"});
            assert!(is_long(id, &p), "{id}");
            job_params(id, &mut p);
            assert_eq!(p, json!({"path": "a.wav", "out": "b.wav", "wait": false}));
            assert!(!is_long(id, &p), "{id}: a job already");
        }
    }

    #[test]
    fn an_imports_ingest_job_is_not_the_imports_own() {
        assert_eq!(started_job(&json!({"job": 4})), Some((4, false)));
        assert_eq!(started_job(&json!({"items": [2], "ingest": {"copied": [], "job": {"job": 7}}})), Some((7, true)));
        for none in [json!({"job": null}), json!({"items": [2]}), json!({"items": [2], "ingest": {"copied": [], "job": null}}), Value::Null] {
            assert_eq!(started_job(&none), None, "{none}");
        }
        let mut v = json!({"items": [2]});
        add_error(&mut v, "ingest: a");
        add_error(&mut v, "ingest: b");
        assert_eq!(v["errors"], json!(["ingest: a", "ingest: b"]));
    }

    #[test]
    fn only_the_exports_own_files_are_removed() {
        let dir = std::env::temp_dir().join(format!("fc-remove-partial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let started = SystemTime::now();
        let ours = ["trailer.png", "trailer000.png", "trailer123.png", "trailer.srt", "trailer.vtt"];
        // same stem, written during the export, but not the export's
        let theirs = ["trailer.aep", "trailer2.psd", "trailer.docx", "trailer000.jpg", "trailers.png", "trailer.png.bak", "other.png"];
        for f in ours.iter().chain(theirs.iter()) {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        remove_partial(&dir.join("trailer.png").to_string_lossy(), started);
        for f in ours {
            assert!(!dir.join(f).exists(), "{f} should be removed");
        }
        for f in theirs {
            assert!(dir.join(f).exists(), "{f} must not be removed");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn numbered_files_beside_a_movie_are_kept() {
        let dir = std::env::temp_dir().join(format!("fc-remove-partial-movie-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let started = SystemTime::now();
        // a movie export writes one file: `clip1.mp4` and `clip002.mp4` are other exports
        let ours = ["clip.mp4", "clip.srt"];
        let theirs = ["clip1.mp4", "clip002.mp4", "clip2.mov"];
        for f in ours.iter().chain(theirs.iter()) {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        remove_partial(&dir.join("clip.mp4").to_string_lossy(), started);
        for f in ours {
            assert!(!dir.join(f).exists(), "{f} should be removed");
        }
        for f in theirs {
            assert!(dir.join(f).exists(), "{f} must not be removed");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sequence_frames_have_at_least_three_digits() {
        let dir = std::env::temp_dir().join(format!("fc-remove-partial-digits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let started = SystemTime::now();
        // frames are numbered with at least three digits (`shot000.tiff`); `shot2.tiff` is not one
        let ours = ["shot.tiff", "shot000.tiff", "shot1234.tiff"];
        let theirs = ["shot2.tiff", "shot12.tiff"];
        for f in ours.iter().chain(theirs.iter()) {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        remove_partial(&dir.join("shot.tiff").to_string_lossy(), started);
        for f in ours {
            assert!(!dir.join(f).exists(), "{f} should be removed");
        }
        for f in theirs {
            assert!(dir.join(f).exists(), "{f} must not be removed");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_older_than_the_export_are_kept() {
        let dir = std::env::temp_dir().join(format!("fc-remove-partial-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("clip.mp4"), b"x").unwrap();
        remove_partial(&dir.join("clip.mp4").to_string_lossy(), SystemTime::now() + Duration::from_secs(60));
        assert!(dir.join("clip.mp4").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
