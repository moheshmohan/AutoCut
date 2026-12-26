//! What becomes of a project's unsaved changes when New, a project from a template, Demo Project,
//! Open, Revert, a recovery or an import with `replace` puts another project in its place (upstream
//! #3621, #5449).
//!
//! The interface asks Save / Don't Save / Cancel first; an agent's command is never asked. So the
//! unsaved project is written to its auto-save versions before it goes, and the answer names that
//! file (`snapshot`). When a copy should be possible but cannot be written, the command refuses
//! ([`EngineError::UnsavedChanges`]) unless `force: true` says the changes may go. A session with no
//! place for a copy (a project never saved, and no auto-save running: the command line tool, a
//! script) goes on as it always did, and the answer says what was lost (`discardedChanges`).

use crate::{EngineError, Result, Session};
use serde_json::{Value, json};
use std::path::PathBuf;

/// How many folders with snapshots a session remembers.
const MAX_DIRS: usize = 16;

/// What became of the unsaved changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unsaved {
    /// There were none.
    None,
    /// They are in this auto-save version.
    Kept(String),
    /// There was nowhere to keep them; the project's name.
    Discarded(String),
}

impl Unsaved {
    /// Say it in a command's `answer`.
    pub(crate) fn note(self, answer: &mut Value) {
        let (key, value) = match self {
            Self::None => return,
            Self::Kept(path) => ("snapshot", path),
            Self::Discarded(name) => ("discardedChanges", name),
        };
        if let Some(answer) = answer.as_object_mut() {
            answer.insert(key.into(), json!(value));
        }
    }
}

/// Call right before the session's project is replaced. `discard` (the command's `force`): the
/// caller says the changes may go. A copy is still taken then when it can be.
pub(crate) fn keep_unsaved(s: &mut Session, discard: bool) -> Result<Unsaved> {
    if !s.is_dirty() {
        return Ok(Unsaved::None);
    }
    match snapshot(s) {
        Ok(Some(path)) => Ok(Unsaved::Kept(path)),
        Ok(None) => Ok(Unsaved::Discarded(s.project.name.clone())),
        Err(e) if discard => {
            log::warn!("replacing a project with unsaved changes, without a copy: {e}");
            Ok(Unsaved::Discarded(s.project.name.clone()))
        }
        Err(e) => Err(EngineError::UnsavedChanges(e)),
    }
}

/// Write the project to its auto-save versions now. `None`: there is no place for one.
fn snapshot(s: &mut Session) -> std::result::Result<Option<String>, String> {
    // The browser has no auto-save folder, and a project without a file or a data folder has none
    // but the working directory.
    if cfg!(target_arch = "wasm32") || (s.path.is_none() && s.persistence.is_none()) {
        return Ok(None);
    }
    // what the auto-save worker has under way finishes first, so that its rotation does not run
    // after this version is written
    if let Some(per) = &s.persistence {
        per.flush();
    }
    let dir = crate::commands::auto_save_dir(s);
    let name = crate::commands::auto_save_name(s);
    let now = crate::autosave::unix_now();
    let offset = s.persistence.as_ref().map_or(0, |p| (p.local_offset)(now));
    // stored paths are relative to the file holding them, as in the worker's own versions (#3067)
    let dst = dir.join(filmcraft_format::autosave::auto_save_name(&name, now, offset));
    let bytes = filmcraft_format::encode(&crate::doc_path::project_for_document(&s.project, dst.to_str(), |p| s.media.follow(p)), false);
    filmcraft_format::check_project_size(bytes.len()).map_err(|e| format!("a copy of the unsaved changes could not be written: {e}"))?;
    let max = usize::try_from(s.prefs.auto_save.max_versions).unwrap_or(usize::MAX).max(1);
    // With a short version limit the worker's rotation can still remove a version just written:
    // look, and write it again a few times before giving up.
    for _ in 0..4 {
        // (never over a version there: a name in use gets the next number)
        let path = filmcraft_format::autosave::write_auto_save(&dir, &name, now, offset, &bytes, max)
            .map_err(|e| format!("a copy of the unsaved changes could not be written to {}: {e}", dir.display()))?;
        if path.exists() {
            remember(s, dir);
            return Ok(Some(path.to_string_lossy().into_owned()));
        }
    }
    Err(format!("a copy of the unsaved changes kept being removed from {}", dir.display()))
}

/// `file.listAutoSaves` may list the replaced project's versions from `dir`. A folder used again
/// is the newest one again, so the limit drops the folders left longest.
fn remember(s: &mut Session, dir: PathBuf) {
    s.snapshot_dirs.retain(|d| *d != dir);
    s.snapshot_dirs.push(dir);
    let extra = s.snapshot_dirs.len().saturating_sub(MAX_DIRS);
    s.snapshot_dirs.drain(..extra);
}

/// Where `file.listAutoSaves` looks: `dir` when it is an auto-save folder (the open project's own,
/// or one a snapshot went to), the open project's own without one.
pub(crate) fn list_dir(s: &Session, dir: Option<&str>) -> Option<PathBuf> {
    let own = crate::commands::auto_save_dir(s);
    match dir.map(PathBuf::from) {
        None => Some(own),
        Some(d) => (d == own || s.snapshot_dirs.contains(&d)).then_some(d),
    }
}
