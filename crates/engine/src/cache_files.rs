//! Which files in the media cache folder are FilmCraft's, and removing them.
//!
//! Settings ▸ Media Cache ▸ Delete… and the automatic deletion policy remove cache files. Anything
//! else in the folder is the user's (a project saved beside an unsaved project's previews, a file
//! put there by hand) and is neither counted nor deleted. A cache file is known by its folder and
//! its name, so **a new kind of cache file has to be added to [`list`]** to be cleaned. Ported from
//! upstream FilmCraft #7065, with the caches only AutoCut has.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A cache file: its path, bytes and last change.
pub(crate) type CacheFile = (PathBuf, u64, SystemTime);

/// The cache files in the media cache `dir`.
pub(crate) fn list(dir: &Path) -> Vec<CacheFile> {
    // a project can be saved under any name, a cache file's included
    let no_project = |path: &Path| crate::project_import::may_hold_project(path).is_ok_and(|project| !project);
    let mut out = Vec::new();
    let mut add = |folder: &Path, ours: &dyn Fn(&str, &Path) -> bool| {
        for (path, name, md) in entries(folder) {
            if md.is_file() && ours(&name, &path) {
                out.push((path, md.len(), md.modified().unwrap_or(std::time::UNIX_EPOCH)));
            }
        }
    };
    // render previews of unsaved projects
    for (folder, name, _) in entries(&crate::settings::previews_root(dir)) {
        if name.starts_with("untitled-") {
            add(&folder, &|name: &str, path: &Path| crate::previews::is_preview_name(name) && no_project(path));
        }
    }
    // transcripts, which are JSON as projects are
    add(&crate::transcript_cache::dir(dir), &|name: &str, path: &Path| {
        crate::transcript_cache::is_entry_name(name) && (no_project(path) || crate::transcript_cache::holds_entry(path))
    });
    // checks of finished narration
    add(&dir.join(crate::narration::CHECKS_FOLDER), &|name: &str, _: &Path| crate::redact_cache::is_entry_name(name));
    // renders kept for the next revision: a folder per render, and what is beside them
    let renders = dir.join(crate::render_cache::FOLDER);
    add(&renders, &|name: &str, _: &Path| crate::render_cache::is_side_file(name));
    for (folder, name, _) in entries(&renders) {
        if crate::render_cache::is_entry_folder(&name) {
            add(&folder, &|name: &str, _: &Path| crate::render_cache::ENTRY_FILES.contains(&name));
        }
    }
    out
}

/// What is in `folder`: path, name and metadata, no link followed. Nothing when `folder` is itself
/// a link: what it leads to is not the cache's.
fn entries(folder: &Path) -> impl Iterator<Item = (PathBuf, String, std::fs::Metadata)> {
    let read = is_real_folder(folder).then(|| std::fs::read_dir(folder).ok()).flatten();
    read.into_iter().flatten().flatten().filter_map(|e| Some((e.path(), e.file_name().into_string().ok()?, e.metadata().ok()?)))
}

fn is_real_folder(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_dir())
}

/// Remove `files` of the cache `dir`, skipping anything inside `keep`; returns (files, bytes)
/// removed. Skipped too: a file whose folder became a link since it was listed.
pub(crate) fn remove(dir: &Path, files: &[CacheFile], keep: Option<&Path>) -> (usize, u64) {
    let in_place = |p: &Path| p.ancestors().skip(1).take_while(|a| *a != dir && a.starts_with(dir)).all(is_real_folder);
    let mut n = (0usize, 0u64);
    for (p, len, _) in files {
        if keep.is_some_and(|k| p.starts_with(k)) {
            continue;
        }
        if in_place(p) && std::fs::remove_file(p).is_ok() {
            n.0 += 1;
            n.1 = n.1.saturating_add(*len);
        }
    }
    n
}

/// Remove the empty folders of the cache `dir`, except the way to `keep`.
pub(crate) fn prune_empty_folders(dir: &Path, keep: Option<&Path>) {
    prune(dir, keep, 0);
}

fn prune(dir: &Path, keep: Option<&Path>, depth: usize) {
    /// Deeper than any cache folder lies.
    const DEEPEST: usize = 8;
    if depth > DEEPEST {
        return;
    }
    let Ok(read) = std::fs::read_dir(dir) else { return };
    for path in read.flatten().map(|e| e.path()) {
        if is_real_folder(&path) {
            prune(&path, keep, depth + 1);
            if keep.is_none_or(|k| !k.starts_with(&path)) {
                // (refused unless it is empty)
                let _ = std::fs::remove_dir(&path);
            }
        }
    }
}
