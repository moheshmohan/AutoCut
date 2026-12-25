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
    /// The answer is what the command said when it started the job, once that ended well.
    Plain,
    /// The entry's `key`, at the pointer `at` of the answer (its last part may be new). One with an
    /// `answer` is the whole answer (a file processed, not clips: `crate::file_job`).
    Entry { key: &'static str, at: &'static str },
    /// The fields of the entry's `key` are the answer's too.
    Fields(&'static str),
    /// When the entry has `key`: pointers into the entry, and where the answer has what is there.
    Parts { key: &'static str, parts: &'static [(&'static str, &'static str)] },
    /// An outline job: its outlines are counted, its entry is the answer's `status`.
    Outlines,
    /// A mask tracked: the entry is the answer's `status`, also when the track was lost on the
    /// way (what was followed until then is kept).
    Tracked,
}

const fn made_in(command: &'static str, key: &'static str, at: &'static str) -> Shape {
    Shape { command, job: "/job", made: Made::Entry { key, at } }
}

const fn made(command: &'static str, made: Made) -> Shape {
    Shape { command, job: "/job", made }
}

/// Recordings fetched or imported.
const RECORDINGS: Made = Made::Parts { key: "insta360", parts: &[("/insta360/downloads", "/downloads"), ("/insta360/recordings", "/recordings")] };
/// The job's own report.
const REPORT: Made = Made::Parts { key: "result", parts: &[("/result", "/result")] };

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
    made_in("clip.removeObject", "removeObject", "/outcome"),
    made_in("clip.cameraTrack", "reframe", "/reframe"),
    made("clip.sceneEditDetection", Made::Fields("sceneCuts")),
    made("clip.cutOut", Made::Outlines),
    made("clip.findSky", Made::Outlines),
    made("clip.objectMask", Made::Outlines),
    made("masks.track", Made::Tracked),
    made_in("audio.dereverb", "dereverb", "/outcome"),
    made_in("audio.keepSpeakers", "speakers", "/outcome"),
    made_in("audio.removeSpeakers", "speakers", "/outcome"),
    made_in("audio.enhanceFile", "voiceFile", "/outcome"),
    made_in("audio.separateVoices", "separate", "/outcome"),
    made_in("media.analyzeScenes", "scenes", "/scenes"),
    made_in("media.checkText", "scenes", "/scenes"),
    made("insta360.download", RECORDINGS),
    made("insta360.import", RECORDINGS),
    made("photos.fetch", Made::Parts { key: "fetch", parts: &[("/fetch", "/fetch"), ("/result", "/result")] }),
    // (`applied` is there once the places are stored, `null` when they weren't to be)
    made("photos.locations", Made::Parts { key: "applied", parts: &[("/locations", "/locations"), ("/applied", "/applied")] }),
    made_in("provenance.restore", "restore", "/restore"),
    made("template.install", Made::Parts { key: "result", parts: &[("/result/path", "/path")] }),
    made("script.shots", REPORT),
    made("generate.image", Made::Fields("generated")),
    made("generate.video", Made::Fields("generated")),
    made("generate.sound", Made::Fields("generated")),
    made("generate.fillGap", Made::Fields("generated")),
    made("generate.augment", Made::Fields("generated")),
    made("generate.extend", Made::Fields("generated")),
    made("generate.restyle", Made::Fields("generated")),
    made("generate.assets", Made::Fields("generated")),
    made("generate.render3d", Made::Fields("generated")),
    made("voice.audition", Made::Fields("voice")),
    made("voice.checkSeed", Made::Fields("voice")),
    made("voice.findReferences", Made::Fields("voice")),
    made("voice.findStyles", Made::Fields("voice")),
    made("voice.prosody", Made::Fields("voice")),
    made("voice.seed", Made::Fields("voice")),
    made("export.queue.add", Made::Fields("exportQueue")),
    made("export.queue.addBin", Made::Fields("exportQueue")),
    made("export.queue.retry", Made::Fields("exportQueue")),
    made("export.queue.start", Made::Fields("exportQueue")),
    made("tts.render", Made::Plain),
    made("file.projectManager", Made::Plain),
    made("media.createProxies", Made::Plain),
    made("sequence.renderAudio", Made::Plain),
    made("sequence.renderEffectsInToOut", Made::Plain),
    made("sequence.renderInToOut", Made::Plain),
    made("sequence.renderSelection", Made::Plain),
    made("audio.downloadSeparationModel", Made::Plain),
    made("audio.downloadVoiceModel", Made::Plain),
    made("cutout.downloadModel", Made::Plain),
    made("depth.downloadModel", Made::Plain),
    made("faces.downloadModel", Made::Plain),
    made("interpolate.downloadModel", Made::Plain),
    made("removal.downloadModel", Made::Plain),
    made("scenes.downloadModel", Made::Plain),
    made("upscale.downloadModel", Made::Plain),
];

fn shape(command: &str) -> Option<&'static Shape> {
    SHAPES.iter().find(|s| s.command == command)
}

/// Whether a [`Waiter`] knows `command`'s waited answer.
pub fn takes(command: &str) -> bool {
    shape(command).is_some()
}

/// Whether `command` called with `params` answers only when its job is done: it is asked to, or
/// does unless told not to (an Insta360 import; a file's sound processed).
pub fn asks_to_wait(command: &str, params: &Value) -> bool {
    params.get("wait").and_then(Value::as_bool).unwrap_or_else(|| match command {
        "insta360.import" | "audio.enhanceFile" => true,
        "audio.keepSpeakers" | "audio.removeSpeakers" => params.get("path").is_some_and(Value::is_string),
        _ => false,
    })
}

/// The parameters that start `command`'s job without waiting for it, to do all that `wait: true`
/// does: a download then imports what it fetched, places read are stored, and the export queue
/// has a job of its own to follow.
pub fn as_job(command: &str, params: &mut Value) {
    let Some(p) = params.as_object_mut() else { return };
    p.insert("wait".into(), json!(false));
    let also = match command {
        "insta360.download" => "import",
        "photos.locations" => "apply",
        "export.queue.add" | "export.queue.addBin" | "export.queue.retry" | "export.queue.start" => "job",
        _ => return,
    };
    if p.get(also).is_none_or(Value::is_null) {
        p.insert(also.into(), json!(true));
    }
}

/// `v` at the pointer `at` of `out`, whose last part may be new.
fn put(out: &mut Value, at: &str, v: Value) {
    let (parent, name) = at.rsplit_once('/').unwrap_or(("", at));
    if let Some(o) = out.pointer_mut(parent).and_then(Value::as_object_mut) {
        o.insert(name.into(), v);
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
}

impl Waiter {
    /// For `command`, which answered `start`. `Err` gives the answer back: it started no job
    /// (there was nothing to wait for), or [`takes`] doesn't name it.
    pub fn new(command: &str, start: Value) -> Result<Self, Value> {
        let Some(shape) = shape(command) else { return Err(start) };
        match start.pointer(shape.job).and_then(Value::as_u64) {
            Some(job) => Ok(Self { shape, answer: start, job, late: 0 }),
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
        if let Some(e) = entry["result"]["error"].as_str()
            && !matches!(shape.made, Made::Tracked)
        {
            return failed(e);
        }
        let mut out = self.answer.clone();
        // (where to look for a job that isn't waited for)
        if let Some(o) = out.as_object_mut() {
            o.remove("poll");
        }
        let key = match shape.made {
            Made::Entry { key, .. } | Made::Fields(key) | Made::Parts { key, .. } => key,
            Made::Plain => return Some(Ok(out)),
            Made::Outlines | Made::Tracked => {
                if out.get("outlines").is_some() {
                    out["outlines"] = entry["result"]["frames"].clone();
                }
                out["status"] = entry.clone();
                return Some(Ok(out));
            }
        };
        let Some(made) = entry.get(key) else { return self.not_yet() };
        if let Some(e) = made["error"].as_str() {
            return failed(e);
        }
        match shape.made {
            Made::Entry { at, .. } => match (made["answer"].as_object(), out.as_object_mut()) {
                (Some(a), Some(o)) => o.extend(a.iter().map(|(k, v)| (k.clone(), v.clone()))),
                _ => put(&mut out, at, made.clone()),
            },
            Made::Fields(_) => {
                if let (Some(o), Some(m)) = (out.as_object_mut(), made.as_object()) {
                    o.extend(m.iter().map(|(k, v)| (k.clone(), v.clone())));
                }
            }
            Made::Parts { parts, .. } => {
                for (from, at) in parts {
                    if let Some(v) = entry.pointer(from).filter(|v| !v.is_null()) {
                        put(&mut out, at, v.clone());
                    }
                }
            }
            Made::Plain | Made::Outlines | Made::Tracked => {}
        }
        Some(Ok(out))
    }

    /// Finished, but what it made isn't there yet: wait on, for a while.
    fn not_yet(&mut self) -> Option<Result<Value, String>> {
        self.late = self.late.saturating_add(1);
        (self.late > LATE).then(|| Err(format!("{}: the job finished without saying what it made", self.shape.command)))
    }
}

#[cfg(test)]
#[path = "waited_tests.rs"]
pub(crate) mod tests;
