//! Reading back what FilmCraft uploaded to Google Photos.
//!
//! - `photos.uploaded {"album"}` lists the media items FilmCraft uploaded into one of the albums
//!   it made (a title or an id): `id`, `filename`, `mimeType`, `description`, `creationTime`,
//!   `width`, `height`, `videoStatus` (`PROCESSING` until Google has finished a video). Download
//!   links never appear: they are short-lived and carry the sign-in. A short network call
//!   answered directly, like `photos.albums`.
//! - `photos.fetch {"mediaItemIds", "out"?, "wait"?}` downloads those items into the folder
//!   `out` (a new folder under the data folder without it), each under its file name and never
//!   over an existing file, as a background job like `photos.upload` (`jobs.list`,
//!   `jobs.cancel`). With `wait: true` the answer (else the finished job) has `fetch`: `{folder, items: [{id, path,
//!   bytes, mimeType, contentType}], failed: [{id, error}]}`.
//!
//! Google lets an app read only the albums it made and the items it uploaded itself: never the
//! user's own photos, nor items the user adds by hand to a FilmCraft album. Both commands need
//! the album permissions (`filmcraft-cli photos auth --albums`); without them they are disabled
//! and say what to run.
//!
//! The engine only runs them: the calls live in `filmcraft-gphotos`, whose uploader (installed
//! as [`Session::photos`]) answers [`PhotosUploader::readback`].

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, bool_p};
use crate::photos::PhotosUploader;
use crate::{EngineError, Result, Session};

/// Google's limit on an album title, in characters.
pub const MAX_ALBUM_CHARS: usize = crate::photos::MAX_ALBUM_TITLE_CHARS;
/// The most ids one `photos.fetch` takes (what an album holds at most).
pub const MAX_FETCH_ITEMS: usize = crate::photos::MAX_ALBUM_ITEMS;
/// The longest media item id taken (Google's are well under it).
const MAX_ID_CHARS: usize = 512;
/// The longest `out` folder taken.
const MAX_PATH_CHARS: usize = 4096;

/// What the commands say when the host cannot read back uploads.
const NOT_HERE: &str = "reading back Google Photos uploads is not available in this app";

/// Reading back what FilmCraft uploaded, offered by the host's [`PhotosUploader::readback`].
pub trait PhotosReadback: Send + Sync {
    /// The items FilmCraft uploaded into the album it made with title (or id) `album`, as JSON
    /// (`{"album", "items", "complete", "skipped"}`, no download links). Blocking (a few short
    /// requests).
    fn uploaded(&self, album: &str) -> std::result::Result<Value, String>;
    /// Download the media items `media_item_ids` (FilmCraft's uploads) into the folder `out`
    /// (a new one under the data folder when `None`), blocking. Report items in
    /// `progress.done` / `progress.total` and a line in `progress.status`; stop with an error
    /// once `progress.cancel` is set. `Ok` is `{"folder", "items": [{id, path, bytes, mimeType,
    /// contentType}], "failed": [{id, error}]}`.
    fn fetch(&self, media_item_ids: &[String], out: Option<&str>, progress: &filmcraft_export::Progress) -> std::result::Result<Value, String>;
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "photos.uploaded",
            label: "List Google Photos Uploads",
            menu: &[],
            shortcut: None,
            params: r#"{"album":str}"#,
            enabled: can_read_back,
            run: uploaded,
            journal: false,
        },
        CommandSpec {
            id: "photos.fetch",
            label: "Download Google Photos Uploads",
            menu: &[],
            shortcut: None,
            params: r#"{"mediaItemIds":[str],"out":str?,"wait":bool=false}"#,
            enabled: can_read_back,
            run: fetch,
            journal: false,
        },
    ]
}

/// The commands can run: the host's uploader reads back and has the album permissions.
pub fn can_read_back(s: &Session) -> std::result::Result<(), String> {
    let up = s.photos.as_ref().ok_or_else(|| NOT_HERE.to_string())?;
    if up.readback().is_none() {
        return Err(NOT_HERE.into());
    }
    up.albums_ready()
}

fn readback_of(s: &Session, cmd: &str) -> Result<Arc<dyn PhotosUploader>> {
    let up = s.photos.clone().ok_or_else(|| bad(cmd, NOT_HERE))?;
    if up.readback().is_none() {
        return Err(bad(cmd, NOT_HERE));
    }
    up.albums_ready().map_err(|e| bad(cmd, e))?;
    Ok(up)
}

/// `album`: required, trimmed, at most [`MAX_ALBUM_CHARS`].
fn album_param(cmd: &str, p: &Value) -> Result<String> {
    match p.get("album") {
        Some(Value::String(a)) if !a.trim().is_empty() => {
            let a = a.trim();
            let n = a.chars().count();
            if n > MAX_ALBUM_CHARS {
                return Err(bad(cmd, format!("`album` is {n} characters; a Google Photos album title takes at most {MAX_ALBUM_CHARS}")));
            }
            Ok(a.to_string())
        }
        Some(Value::String(_)) | None | Some(Value::Null) => {
            Err(bad(cmd, "need `album`: the title (or id) of an album FilmCraft made (`photos.albums` lists them)"))
        }
        Some(_) => Err(bad(cmd, "`album` must be a string")),
    }
}

/// `mediaItemIds`: 1 to [`MAX_FETCH_ITEMS`] ids, each letters, digits, `-` and `_` (an id goes
/// into a request path).
fn ids_param(cmd: &str, p: &Value) -> Result<Vec<String>> {
    match p.get("mediaItemIds") {
        Some(Value::Array(a)) if a.is_empty() => Err(bad(cmd, "`mediaItemIds` is empty: pass ids from `photos.uploaded` or `photos.upload`")),
        Some(Value::Array(a)) if a.len() > MAX_FETCH_ITEMS => Err(bad(cmd, format!("{} media item ids; at most {MAX_FETCH_ITEMS} at once", a.len()))),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| match v.as_str().map(str::trim) {
                Some(id) if !id.is_empty() && id.chars().count() <= MAX_ID_CHARS && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => {
                    Ok(id.to_string())
                }
                _ => Err(bad(cmd, "every `mediaItemIds` entry must be a Google Photos media item id (letters, digits, - and _)")),
            })
            .collect(),
        None | Some(Value::Null) => Err(bad(cmd, "need `mediaItemIds`: the media items to download (ids from `photos.uploaded`)")),
        Some(_) => Err(bad(cmd, "`mediaItemIds` must be a list of media item ids")),
    }
}

/// `out`: absent (a new folder under the data folder), or a folder path.
fn out_param(cmd: &str, p: &Value) -> Result<Option<String>> {
    match p.get("out") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(o)) => {
            let o = o.trim();
            if o.is_empty() {
                return Err(bad(cmd, "`out` is empty: name a folder, or leave `out` out for a new folder under the data folder"));
            }
            if o.chars().count() > MAX_PATH_CHARS || o.contains('\0') {
                return Err(bad(cmd, "`out` is not a usable folder path"));
            }
            Ok(Some(o.to_string()))
        }
        Some(_) => Err(bad(cmd, "`out` must be a folder path (a string)")),
    }
}

fn uploaded(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "photos.uploaded";
    let album = album_param(cmd, p)?;
    let up = readback_of(s, cmd)?;
    let reader = up.readback().ok_or_else(|| bad(cmd, NOT_HERE))?;
    reader.uploaded(&album).map_err(|e| EngineError::Other(format!("{cmd}: {e}")))
}

/// What a fetch job's host answered, kept for `wait: true` and `jobs.list`.
pub(crate) type FetchOutcome = Arc<Mutex<Option<Value>>>;

/// Fetch jobs whose answer is kept.
const MAX_KEPT: usize = 32;

/// What `photos.fetch` job `job` downloaded (`fetch` in `jobs.list`), once it has.
pub(crate) fn outcome_json(s: &Session, job: u64) -> Option<Value> {
    s.photo_fetches.get(&job)?.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn fetch(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "photos.fetch";
    let ids = ids_param(cmd, p)?;
    let out = out_param(cmd, p)?;
    let up = readback_of(s, cmd)?;
    let wait = bool_p(p, "wait").unwrap_or(false);
    let job = crate::narration::new_job(s, format!("Downloading {} item(s) from Google Photos", ids.len()));
    job.progress.total.store(u64::try_from(ids.len()).unwrap_or(u64::MAX), Ordering::Relaxed);
    *job.progress.status.lock().unwrap_or_else(PoisonError::into_inner) = "Waiting to download".into();
    let (prog, res) = (job.progress.clone(), job.result.clone());
    let outcome = FetchOutcome::default();
    let kept = outcome.clone();
    s.photo_fetches.insert(job.id, outcome.clone());
    while s.photo_fetches.len() > MAX_KEPT {
        s.photo_fetches.pop_first();
    }
    let id = crate::narration::spawn(s, job, wait, "filmcraft-photos-fetch", move || {
        let t0 = web_time::Instant::now();
        let r = match up.readback() {
            Some(reader) => reader.fetch(&ids, out.as_deref(), &prog),
            None => Err(NOT_HERE.to_string()),
        };
        finish(&prog, &res, &kept, r, t0);
    })?;
    let mut answer = json!({"job": id});
    if wait && let Some(j) = s.jobs.iter().find(|j| j.id == id) {
        let v = j.to_json();
        if let Some(e) = v["result"]["error"].as_str() {
            return Err(EngineError::Other(format!("{cmd}: {e}")));
        }
        answer["result"] = v["result"].clone();
        answer["fetch"] = outcome.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or(Value::Null);
    }
    Ok(answer)
}

/// End a fetch job: what the host answered first, then the result that marks it finished (its
/// `path` the folder, its `bytes` everything downloaded).
fn finish(
    prog: &filmcraft_export::Progress,
    res: &crate::narration::JobResult,
    outcome: &Mutex<Option<Value>>,
    r: std::result::Result<Value, String>,
    t0: web_time::Instant,
) {
    let r = match r {
        Ok(v) => {
            let items = v["items"].as_array().map_or(&[][..], Vec::as_slice);
            let bytes = items.iter().fold(0u64, |n, i| n.saturating_add(i["bytes"].as_u64().unwrap_or(0)));
            let failed = v["failed"].as_array().map_or(0, Vec::len);
            let folder = v["folder"].as_str().unwrap_or_default().to_string();
            let status = match failed {
                0 => format!("Downloaded {} item(s) into {folder}", items.len()),
                f => format!("Downloaded {} item(s) into {folder}; {f} could not be downloaded", items.len()),
            };
            *outcome.lock().unwrap_or_else(PoisonError::into_inner) = Some(v);
            prog.done.store(prog.total.load(Ordering::Relaxed), Ordering::Relaxed);
            *prog.status.lock().unwrap_or_else(PoisonError::into_inner) = status;
            let seconds = t0.elapsed().as_secs_f64();
            Ok(filmcraft_export::Report { path: folder, frames: 0, seconds, bytes, render_fps: 0.0, ..Default::default() })
        }
        Err(e) => {
            *prog.status.lock().unwrap_or_else(PoisonError::into_inner) = e.clone();
            *prog.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(e.clone());
            Err(e)
        }
    };
    prog.finished.store(true, Ordering::Relaxed);
    *res.lock().unwrap_or_else(PoisonError::into_inner) = Some(r);
}

#[cfg(test)]
#[path = "photos_readback_tests.rs"]
mod tests;
