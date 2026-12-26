//! Which files an export writes, and which of them another export will write too (AV548).
//!
//! Two sequences of one name, queued without a path, used to get one output file, and the second
//! encode replaced the first. Every queue item now has files of its own:
//!
//! - A name FilmCraft makes up (from the sequence's name) moves on to `<name>_2`, `<name>_3`, …
//!   while an item of the queue, whatever its state, or an export still running writes it.
//! - A file the caller named is never moved: it is an error while a waiting or encoding item, or a
//!   running export, will write it. Once that export is done, naming the file again replaces it.
//!
//! The Default Output Folder is shared by every project, so a made-up name there also keeps off the
//! files already in it: another project's export may have that name. Beside its own project, an
//! export replaces the one made there before, as ever.
//!
//! Names are compared as the disk that merges the most would: upper and lower case and the two ways
//! to write an accented letter are one name (macOS, Windows), and the existing part of a folder is
//! followed through its links. An export's files are its output, its numbered stills, the sound
//! files of an MXF OP-Atom export and its caption sidecar.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use filmcraft_export::{ExportSettings, Format};
use filmcraft_project::{ItemId, Project};
use filmcraft_time::{FrameRate, TimeRange};

use crate::commands::bad;
use crate::export_tools::QueueStatus;
use crate::{Result, Services, Session};

/// Most items the export queue holds: far past any real one, so that a command's `sequences` ×
/// `ranges` can't ask for an unbounded list.
pub(crate) const MAX_QUEUE: usize = 10_000;

/// Most numbers tried for a free name (each export in the way takes one or a few).
const MAX_TRIES: usize = 1_000_000;

/// What an export writes besides the name: the same for every path it could go to.
#[derive(Clone)]
pub(crate) struct Writes {
    /// Numbered stills instead of one file: how many.
    stills: Option<u64>,
    /// MXF OP-Atom: sound files beside the picture.
    sound_files: usize,
    sidecar: Option<Sidecar>,
}

/// A caption sidecar, and all that decides what is in it: two equal ones are the same file twice.
#[derive(Clone)]
struct Sidecar {
    ext: String,
    project: Arc<Project>,
    sequence: ItemId,
    range: Option<TimeRange>,
    every_frame: bool,
    rate: Option<FrameRate>,
}

impl Sidecar {
    fn same_captions(&self, o: &Sidecar) -> bool {
        Arc::ptr_eq(&self.project, &o.project)
            && self.ext == o.ext
            && self.sequence == o.sequence
            && self.range == o.range
            && self.every_frame == o.every_frame
            && self.rate == o.rate
    }
}

impl Writes {
    pub(crate) fn new(project: &Arc<Project>, seq: ItemId, settings: &ExportSettings) -> Writes {
        let q = project.sequence(seq);
        let resolved = q.map(|q| settings.resolve(q.settings.width, q.settings.height, q.settings.frame_rate, q.settings.sample_rate));
        let stills = settings.is_image_sequence().then(|| {
            let range = filmcraft_export::export_range(project, seq, settings).ok();
            let seq_rate = q.map(|q| q.settings.frame_rate).unwrap_or_default();
            let (f0, f1) = resolved.as_ref().zip(range).map_or((0, 1), |(r, range)| filmcraft_export::frame_span(r.rate, seq_rate, range));
            u64::try_from(f1.saturating_sub(f0)).unwrap_or(1).max(1)
        });
        let sound_files =
            if settings.format == Format::MxfOpAtom && settings.has_audio() { resolved.as_ref().map_or(0, |r| r.channels.min(64) as usize) } else { 0 };
        let captioned = q.is_some_and(|q| !q.caption_tracks.is_empty());
        let sidecar = crate::export_tools::sidecar_extension(settings).filter(|_| captioned || settings.caption_sidecar_every_frame).map(|ext| Sidecar {
            ext,
            project: project.clone(),
            sequence: seq,
            range: settings.range,
            every_frame: settings.caption_sidecar_every_frame,
            rate: settings.frame_rate,
        });
        Writes { stills, sound_files, sidecar }
    }

    /// The files written when the output is `path`.
    pub(crate) fn at(&self, path: &str) -> Outputs {
        let mut files = Vec::new();
        let mut stills = None;
        match self.stills {
            Some(count) => {
                // the name as the exporter splits it (`filmcraft_export::image_sequence_path`)
                let last = PathBuf::from(filmcraft_export::image_sequence_path(path, count.saturating_sub(1), count));
                let digits = count.saturating_sub(1).max(1).to_string().len().max(3);
                let ext = last.extension().map(|e| fold(&e.to_string_lossy())).unwrap_or_default();
                let key = file_key(&last.with_extension("").to_string_lossy());
                let stem = key.get(..key.len().saturating_sub(digits)).unwrap_or(&key).to_string();
                stills = Some(Stills { stem, ext, count, digits });
            }
            None => files.push(file_key(path)),
        }
        if self.sound_files > 0 {
            files.extend(filmcraft_export::opatom_audio_paths(path, self.sound_files).iter().map(|p| file_key(p)));
        }
        let sidecar = self.sidecar.as_ref().map(|s| (file_key(&crate::export_tools::sidecar_path(path, &s.ext)), s.clone()));
        Outputs { path: path.to_string(), files, stills, sidecar }
    }
}

/// The files of one export, as names to compare ([`file_key`]).
#[derive(Clone)]
pub(crate) struct Outputs {
    path: String,
    files: Vec<String>,
    stills: Option<Stills>,
    sidecar: Option<(String, Sidecar)>,
}

/// `<stem>000.<ext>` … : `count` stills numbered with `digits` digits.
#[derive(Clone)]
struct Stills {
    stem: String,
    ext: String,
    count: u64,
    digits: usize,
}

impl Stills {
    fn collide(&self, o: &Stills) -> bool {
        if self.ext != o.ext {
            return false;
        }
        // one name: the same files, or two runs of numbers mixed in one listing
        if self.stem == o.stem {
            return true;
        }
        let (short, long) = if self.stem.len() < o.stem.len() { (self, o) } else { (o, self) };
        // `Shot 1` + `0000` and `Shot 10` + `000`: the longer name's last digits read as the first
        // digits of the shorter one's numbers
        let Some(tail) = long.stem.strip_prefix(&short.stem) else { return false };
        if tail.len().checked_add(long.digits) != Some(short.digits) || !tail.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let first = format!("{tail}{}", "0".repeat(long.digits)).parse::<u64>();
        first.is_ok_and(|n| n < short.count)
    }
}

impl Outputs {
    /// Whether an export to `o` would write one of these files.
    fn collide(&self, o: &Outputs) -> bool {
        let sidecars = match (&self.sidecar, &o.sidecar) {
            (Some((a, x)), Some((b, y))) => a == b && !x.same_captions(y),
            _ => false,
        };
        let has = |out: &Outputs, sidecar: &Option<(String, Sidecar)>| sidecar.as_ref().is_some_and(|(k, _)| out.files.contains(k));
        sidecars
            || self.files.iter().any(|f| o.files.contains(f))
            || has(self, &o.sidecar)
            || has(o, &self.sidecar)
            || matches!((&self.stills, &o.stills), (Some(a), Some(b)) if a.collide(b))
    }
}

/// One spelling for the names a case-insensitive disk that also merges composed and decomposed
/// letters (macOS) keeps as one file.
fn fold(s: &str) -> String {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(&s.to_lowercase()).into_owned()
}

/// `path` as a name to compare: absolute, its existing part followed through links (`/tmp` is
/// `/private/tmp` on a Mac) and folded. A folder's own case counts on Linux.
fn file_key(path: &str) -> String {
    let path = crate::output_safety::normalized(path);
    let real = path.ancestors().find_map(|a| {
        let real = std::fs::canonicalize(a).ok()?;
        Some(match path.strip_prefix(a) {
            Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
            _ => real,
        })
    });
    let path = real.unwrap_or(path);
    if cfg!(any(target_os = "macos", windows)) {
        return fold(&path.to_string_lossy());
    }
    let name = path.file_name().map(|n| fold(&n.to_string_lossy())).unwrap_or_default();
    path.with_file_name(name).to_string_lossy().into_owned()
}

/// `dir` as the folder of a [`file_key`] has it (a folder's own case counts on Linux).
fn folder_key(dir: &Path) -> PathBuf {
    let mut key = PathBuf::from(file_key(&dir.join("x").to_string_lossy()));
    key.pop();
    key
}

/// An export whose files others must keep off.
struct Taken {
    /// How to name it in an error: "is already the output of …", "is still being written by …".
    by: String,
    /// It waits or runs, so it will write its files (else it is a finished, failed or cancelled
    /// queue item, whose file only a name FilmCraft makes up keeps off).
    pending: bool,
    outputs: Outputs,
}

/// The files the queue's items and the running exports write, for giving new exports theirs.
pub(crate) struct Names {
    taken: Vec<Taken>,
    /// Output path → the last number tried after its name, so that many exports of one name don't
    /// each start again from `_2`.
    tried: HashMap<String, usize>,
    /// The folder whose files are kept, as a name to compare, and how to ask for a file in it: the
    /// Default Output Folder ([`crate::export_tools::configured_export_dir`]), or a bin's
    /// ([`Names::in_folder`]).
    shared: Option<(PathBuf, Arc<dyn Services>)>,
}

impl Names {
    /// `skip`: a queue item to leave out (the one being retried).
    pub(crate) fn new(s: &mut Session, skip: Option<u64>) -> Names {
        let running: Vec<u64> = s.jobs.iter().filter(|j| j.result.lock().unwrap_or_else(|e| e.into_inner()).is_none()).map(|j| j.id).collect();
        s.export_writes.retain(|(job, _)| running.contains(job));
        let mut taken: Vec<Taken> = s
            .export_queue
            .items
            .iter()
            .filter(|i| Some(i.id) != skip)
            .map(|i| Taken {
                by: format!("already the output of queued export {} (`{}`, {})", i.id, i.sequence_name, i.settings.path),
                pending: matches!(i.status, QueueStatus::Ready | QueueStatus::Encoding),
                outputs: Writes::new(&i.project, i.sequence, &i.settings).at(&i.settings.path),
            })
            .collect();
        let jobs = s.export_writes.iter();
        taken.extend(jobs.map(|(job, w)| Taken {
            by: format!("still being written by the export in job {job} ({})", w.path),
            pending: true,
            outputs: w.clone(),
        }));
        let shared = crate::export_tools::configured_export_dir(s).map(|d| (folder_key(&d), s.services.clone()));
        Names { taken, tried: HashMap::new(), shared }
    }

    /// As [`Names::new`], for exports that all go to `dir`, keeping off the files already there: a
    /// bin's exports are named after its clips, and the folder may hold those very clips.
    pub(crate) fn in_folder(s: &mut Session, dir: &Path) -> Names {
        let shared = Some((folder_key(dir), s.services.clone()));
        Names { shared, ..Names::new(s, None) }
    }

    /// Give an export the file its caller named: an error while another export will write it, or
    /// one of the files that go with it.
    pub(crate) fn named(&mut self, writes: &Writes, path: &str, cmd: &str) -> Result<()> {
        let outputs = writes.at(path);
        if let Some(t) = self.taken.iter().find(|t| t.pending && t.outputs.collide(&outputs)) {
            return Err(bad(cmd, format!("{path} is {}; choose another path, or cancel or remove that export first", t.by)));
        }
        self.take(outputs);
        Ok(())
    }

    /// Give an export the first free one of `path` with the number `from` (1: `path` itself, else
    /// `<name>_<number>`), and the numbers after it. `listed`: keep off finished queue items' files
    /// too.
    pub(crate) fn numbered(&mut self, writes: &Writes, path: &str, from: usize, listed: bool, cmd: &str) -> Result<String> {
        let first = self.tried.get(path).map_or(from, |n| n.saturating_add(1).max(from));
        for n in first..first.saturating_add(MAX_TRIES) {
            let outputs = writes.at(&with_number(path, n));
            if !self.taken.iter().any(|t| (listed || t.pending) && t.outputs.collide(&outputs)) && !(listed && self.on_shared_disk(&outputs)) {
                self.tried.insert(path.to_string(), n);
                let given = outputs.path.clone();
                self.take(outputs);
                return Ok(given);
            }
        }
        Err(bad(cmd, format!("no free file name like {path}; choose another path")))
    }

    /// Whether the export would be written over a file that is already in the folder whose files
    /// are kept.
    fn on_shared_disk(&self, o: &Outputs) -> bool {
        let Some((dir, services)) = &self.shared else { return false };
        if Path::new(&file_key(&o.path)).parent() != Some(dir) {
            return false;
        }
        // (the first numbered still stands for all of them)
        let first = o.stills.as_ref().map_or_else(|| o.path.clone(), |s| filmcraft_export::image_sequence_path(&o.path, 0, s.count));
        let sidecar = o.sidecar.as_ref().map(|(_, s)| crate::export_tools::sidecar_path(&o.path, &s.ext));
        services.file_size(&first).is_ok() || sidecar.is_some_and(|p| services.file_size(&p).is_ok())
    }

    fn take(&mut self, outputs: Outputs) {
        self.taken.push(Taken { by: format!("already an output of this call ({})", outputs.path), pending: true, outputs });
    }
}

/// `out.mp4` with the number 2 is `out_2.mp4`; with 1 (or 0) it stays as it is.
fn with_number(path: &str, n: usize) -> String {
    match path.rsplit_once('.') {
        _ if n < 2 => path.to_string(),
        Some((name, ext)) => format!("{name}_{n}.{ext}"),
        None => format!("{path}_{n}"),
    }
}
