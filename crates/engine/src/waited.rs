//! A command's `wait: true` answer, for a caller that waits for its job somewhere else.
//!
//! With `wait: true` a command runs its job on the thread that owns the session and answers when
//! it is done: in the app that thread draws the window, which stands still meanwhile. AutoCut's
//! jobs and the agents that drive the app start the command without waiting instead
//! ([`as_job`]) and look at `jobs.list` from their own thread. What a job made is in its own
//! place there, and the waited answer has it in another; a [`Waiter`] puts one into the other for
//! the commands [`takes`] names, so the caller gets what `wait: true` answers.

use serde_json::{Value, json};

/// A command, and what its job makes of its answer.
struct Shape {
    command: &'static str,
    /// Where the answer names the job.
    job: &'static str,
    made: Made,
}

/// Where what a job made is, and where the answer has it.
enum Made {
    /// The entry's `key`, at the pointer `at` of the answer (its last part may be new).
    Entry { key: &'static str, at: &'static str },
    /// An outline job: its outlines are counted, its entry is the answer's `status`.
    Outlines,
    /// A download: the parts of the entry's `insta360`, once its recordings are imported.
    Download,
}

const fn made_in(command: &'static str, key: &'static str, at: &'static str) -> Shape {
    Shape { command, job: "/job", made: Made::Entry { key, at } }
}

const SHAPES: &[Shape] = &[
    made_in("clip.stabilize360", "vr360", "/result"),
    made_in("clip.follow360", "vr360", "/result"),
    Shape { command: "clip.hyperlapse360", job: "/stabilize/job", made: Made::Entry { key: "vr360", at: "/stabilize/result" } },
    made_in("media.upscale", "upscale", "/outcome"),
    made_in("media.interpolate", "interpolate", "/outcome"),
    made_in("track.create", "track", "/track"),
    made_in("track.refine", "track", "/track"),
    made_in("track.label", "track", "/track"),
    made_in("track.blurObject", "track", "/track"),
    made_in("track.spotlight", "track", "/track"),
    Shape { command: "clip.cutOut", job: "/job", made: Made::Outlines },
    Shape { command: "insta360.download", job: "/job", made: Made::Download },
];

fn shape(command: &str) -> Option<&'static Shape> {
    SHAPES.iter().find(|s| s.command == command)
}

/// Whether a [`Waiter`] knows `command`'s waited answer.
pub fn takes(command: &str) -> bool {
    shape(command).is_some()
}

/// The parameters that start `command`'s job without waiting for it, to do all that `wait: true`
/// does (a download then imports what it fetched).
pub fn as_job(command: &str, params: &mut Value) {
    let Some(p) = params.as_object_mut() else { return };
    p.insert("wait".into(), json!(false));
    if shape(command).is_some_and(|s| matches!(s.made, Made::Download)) && p.get("import").is_none_or(Value::is_null) {
        p.insert("import".into(), json!(true));
    }
}

/// Polls a finished job may take to say what it made: `jobs.list` applies finished jobs first and
/// reads them after, so one that ends in between has nothing to show until the next poll.
const LATE: u32 = 100;

/// Waits for the job a command started: shown its `jobs.list` entries until it has the answer.
pub struct Waiter {
    shape: &'static Shape,
    answer: Value,
    job: u64,
    late: u32,
    last: Value,
}

impl Waiter {
    /// For `command`, which answered `start`. `Err` gives the answer back: it started no job
    /// (there was nothing to wait for), or [`takes`] doesn't name it.
    pub fn new(command: &str, start: Value) -> Result<Self, Value> {
        let Some(shape) = shape(command) else { return Err(start) };
        match start.pointer(shape.job).and_then(Value::as_u64) {
            Some(job) => Ok(Self { shape, answer: start, job, late: 0, last: Value::Null }),
            None => Err(start),
        }
    }

    pub fn job(&self) -> u64 {
        self.job
    }

    /// The command's answer (or why it failed) when `entry`, the job's in `jobs.list`, says it is
    /// done; `None` while it isn't.
    pub fn see(&mut self, entry: &Value) -> Option<Result<Value, String>> {
        if entry["finished"].as_bool() != Some(true) {
            return None;
        }
        let shape = self.shape;
        let failed = |e: &str| Some(Err(format!("{}: {e}", shape.command)));
        if let Some(e) = entry["result"]["error"].as_str() {
            return failed(e);
        }
        let mut out = self.answer.clone();
        match shape.made {
            Made::Entry { key, at } => {
                let Some(made) = entry.get(key) else { return self.not_yet(&Value::Null) };
                if let Some(e) = made["error"].as_str() {
                    return failed(e);
                }
                let (parent, name) = at.rsplit_once('/').unwrap_or(("", at));
                if let Some(o) = out.pointer_mut(parent).and_then(Value::as_object_mut) {
                    o.insert(name.into(), made.clone());
                }
            }
            Made::Outlines => {
                out["outlines"] = entry["result"]["frames"].clone();
                out["status"] = entry.clone();
            }
            Made::Download => {
                let Some(made) = entry.get("insta360").filter(|m| m["importing"].is_null()) else {
                    return self.not_yet(&entry["insta360"]);
                };
                if let Some(e) = made["error"].as_str() {
                    return failed(e);
                }
                for k in ["downloads", "recordings"] {
                    if let Some(v) = made.get(k) {
                        out[k] = v.clone();
                    }
                }
            }
        }
        Some(Ok(out))
    }

    /// Finished, but what it made isn't there yet: wait on, unless `so_far` stopped changing.
    fn not_yet(&mut self, so_far: &Value) -> Option<Result<Value, String>> {
        self.late = if *so_far == self.last { self.late.saturating_add(1) } else { 0 };
        self.last = so_far.clone();
        (self.late > LATE).then(|| Err(format!("{}: the job finished without saying what it made", self.shape.command)))
    }
}

#[cfg(test)]
#[path = "waited_tests.rs"]
pub(crate) mod tests;
