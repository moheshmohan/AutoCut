//! A media file's sound processed straight to another file (`path` to `out`) as a job of its own:
//! `audio.keepSpeakers` / `audio.removeSpeakers` and `audio.enhanceFile`, which answer when the
//! file is written unless they are given `wait: false`. The job's `jobs.list` entry then has the
//! same answer ([`crate::waited`] puts it where a caller that waits looks for it).

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

use crate::{Job, Result, Session};

/// The most finished jobs whose answers are kept.
const MAX_OUTCOMES: usize = 32;
/// Why a job that was stopped has no answer.
pub(crate) const STOPPED: &str = "stopped: nothing was written";

type Answer = Arc<Mutex<Option<std::result::Result<Value, String>>>>;

/// A command's jobs on files, and what the finished ones answered.
#[derive(Default)]
pub struct FileJobs {
    running: Vec<(u64, Answer)>,
    outcomes: BTreeMap<u64, Value>,
}

impl FileJobs {
    pub(crate) fn push(&mut self, job: (u64, Answer)) {
        self.running.push(job);
    }

    /// Take the answers of the jobs that ended. Called each UI frame and by `jobs.list`.
    pub(crate) fn poll(&mut self, jobs: &[Job]) {
        let Self { running, outcomes } = self;
        running.retain(|(id, answer)| {
            // (looked at first: a job that is over has said by then what it will)
            let over = jobs.iter().find(|j| j.id == *id).is_none_or(|j| j.progress.finished.load(Ordering::Acquire));
            let said = answer.lock().unwrap_or_else(PoisonError::into_inner).take();
            let outcome = match said {
                // the whole answer (`crate::waited`)
                Some(Ok(v)) => json!({"answer": v}),
                Some(Err(e)) => json!({"error": e}),
                None if over => json!({"error": STOPPED}),
                None => return true,
            };
            outcomes.insert(*id, outcome);
            false
        });
        while outcomes.len() > MAX_OUTCOMES {
            outcomes.pop_first();
        }
    }

    /// What the finished `job` answered (`answer`), or why it didn't (`error`).
    pub(crate) fn outcome(&self, job: u64) -> Option<Value> {
        self.outcomes.get(&job).cloned()
    }
}

/// Run `work` on the media file `path` in the background, as the job "`label` (file)". `work` is
/// given what to tell each step to (how far of `steps` it is, and what is done to the file); told
/// `false` there it stops and writes nothing. The job goes into its command's [`FileJobs`].
pub(crate) fn start(
    s: &mut Session,
    label: &str,
    path: &str,
    steps: u64,
    thread: &str,
    work: impl FnOnce(&mut dyn FnMut(u64, &str) -> bool) -> std::result::Result<Value, String> + Send + 'static,
) -> Result<(u64, Answer)> {
    let name = std::path::Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
    let job = crate::narration::new_job(s, format!("{label} ({name})"));
    job.progress.total.store(steps, Ordering::Relaxed);
    let out = Answer::default();
    let (prog, res, answer) = (job.progress.clone(), job.result.clone(), out.clone());
    let id = crate::narration::spawn(s, job, false, thread, move || {
        let t0 = web_time::Instant::now();
        let r = work(&mut |step, what| {
            prog.done.store(step.min(steps), Ordering::Relaxed);
            *prog.status.lock().unwrap_or_else(PoisonError::into_inner) = format!("{what} {name}");
            !prog.cancel.load(Ordering::Relaxed)
        });
        if r.is_ok() {
            prog.done.store(steps, Ordering::Relaxed);
        }
        let status = r.as_ref().map(|_| format!("{name} done")).map_err(Clone::clone);
        // (before the job reads as finished)
        *answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(r);
        crate::narration::finish(&prog, &res, status, t0);
    })?;
    Ok((id, out))
}
