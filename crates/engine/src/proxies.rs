//! Proxies and ingest (Clip ▸ Proxy ▸ Create / Attach / Reconnect Full Resolution, Toggle Proxies,
//! Project Settings ▸ Ingest Settings).
//!
//! - **Create.** A background job transcodes each clip with our own encoders (ProRes 422 Proxy /
//!   LT or H.264 at ¼ or ½ size, audio included) and attaches the results when it finishes
//!   ([`poll`] applies finished jobs; the frontend calls it every frame through
//!   `Session::poll_persistence`).
//!   A clip none of whose pictures can be decoded gets no proxy and fails the job (after the
//!   others are made); one that misses some is kept, with a warning.
//! - **Attach.** A proxy must have the original's duration (one frame longer at most, up to
//!   [`PROXY_SHORT_FRAMES`] shorter: cameras end their own copies a frame or two early) and frame
//!   rate; its frame size and aspect may differ. `file.import` attaches an Insta360 recording's
//!   own `.lrv` by itself.
//! - **Toggle.** `media.toggleProxies` flips Preferences ▸ Media ▸ Enable proxies; the media pool
//!   then hands proxies to monitors and playback. Export always uses full resolution.
//! - **Ingest.** With ingest enabled, `file.import` copies (verified by fingerprint), transcodes
//!   and/or creates proxies.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use filmcraft_export::{ExportSettings, Format, Progress, Report};
use filmcraft_media::{MediaKind, SharedSource};
use filmcraft_project::{IngestAction, ItemId, ItemKind, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
use filmcraft_time::{Tick, TimeRange};
use serde::Serialize;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, bool_p, str_p, target_items_p, u64_p};
use crate::watched::Watched;
use crate::{EngineError, Result, Session};

/// A proxy / transcode preset.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    #[serde(skip)]
    pub format: Format,
    /// Frame size relative to the original.
    pub scale: f32,
    /// ProRes flavour (`proxy`, `lt`, `hq`) for ProRes presets.
    pub prores: &'static str,
    pub extension: &'static str,
    /// Offered for proxies (else only for transcodes).
    pub proxy: bool,
}

pub const PRESETS: &[Preset] = &[
    Preset {
        id: "prores_proxy_quarter",
        label: "ProRes 422 Proxy, ¼ size",
        format: Format::ProRes,
        scale: 0.25,
        prores: "proxy",
        extension: "mov",
        proxy: true,
    },
    Preset { id: "prores_proxy_half", label: "ProRes 422 Proxy, ½ size", format: Format::ProRes, scale: 0.5, prores: "proxy", extension: "mov", proxy: true },
    Preset { id: "prores_lt_half", label: "ProRes 422 LT, ½ size", format: Format::ProRes, scale: 0.5, prores: "lt", extension: "mov", proxy: true },
    Preset { id: "h264_quarter", label: "H.264, ¼ size", format: Format::H264, scale: 0.25, prores: "", extension: "mp4", proxy: true },
    Preset { id: "h264_half", label: "H.264, ½ size", format: Format::H264, scale: 0.5, prores: "", extension: "mp4", proxy: true },
    Preset { id: "prores_lt", label: "ProRes 422 LT (full size)", format: Format::ProRes, scale: 1.0, prores: "lt", extension: "mov", proxy: false },
    Preset { id: "prores_hq", label: "ProRes 422 HQ (full size)", format: Format::ProRes, scale: 1.0, prores: "hq", extension: "mov", proxy: false },
    Preset { id: "h264", label: "H.264 (full size)", format: Format::H264, scale: 1.0, prores: "", extension: "mp4", proxy: false },
];

pub const DEFAULT_PROXY_PRESET: &str = "prores_proxy_quarter";
pub const DEFAULT_TRANSCODE_PRESET: &str = "prores_lt";

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

/// What to do with a finished job's outputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnDone {
    /// Attach outputs as proxies.
    AttachProxies,
    /// Point the clips at the outputs (ingest transcode).
    ReplaceMedia,
    /// Nothing (the job's own result is the product, e.g. Project Manager).
    Nothing,
}

/// A media job whose outputs still have to be applied to the project.
pub struct PendingJob {
    pub job: u64,
    pub on_done: OnDone,
    /// (item, output path) for each finished output.
    pub outputs: Arc<Mutex<Vec<(ItemId, String)>>>,
    /// Length of the source each finished output was transcoded from (filled by the worker as it
    /// goes): a generated proxy is as long as that source, which a project's stored duration
    /// can overstate.
    pub source_durations: Arc<Mutex<Vec<(ItemId, Tick)>>>,
    /// What each item was when the job started: (item, path, stored duration). An output whose item
    /// has been relinked or refreshed since was made from a different file and is not applied.
    pub started_from: Vec<(ItemId, String, Tick)>,
    /// `Session::document_epoch` when the job started: item ids mean something else in another project.
    pub epoch: u64,
}

/// Transcode `range` (whole media when None) of one media clip to `out` with `preset`, blocking.
/// `progress.total` is the caller's; this adds one per frame to `progress.done`.
pub fn transcode(
    clip: &MediaClip,
    name: &str,
    src: SharedSource,
    range: Option<TimeRange>,
    out: &str,
    preset: &Preset,
    progress: &Progress,
) -> std::result::Result<Report, String> {
    transcode_with_file(clip, name, src, range, out, None, preset, progress)
}

fn transcode_with_file(
    clip: &MediaClip,
    name: &str,
    src: SharedSource,
    range: Option<TimeRange>,
    out: &str,
    output_file: Option<Arc<std::fs::File>>,
    preset: &Preset,
    progress: &Progress,
) -> std::result::Result<Report, String> {
    let rate = clip.frame_rate();
    // The transcode's clip is described by the opened file's info, as its pictures are: the stored
    // info may be of a file that another has replaced since (another size, pixel aspect or sound,
    // or none). It keeps the clip's interpretation (frame rate, pixel aspect) and its stored start
    // timecode. From here on `info` is the file's, so no setting below can read the stored one.
    let mut c = clip.clone();
    c.info = src.info().clone();
    c.info.start_timecode = clip.info.start_timecode;
    c.offline = false;
    c.proxy = None;
    let info = &c.info;
    let mut st = SequenceSettings::default();
    if let Some(v) = &info.video {
        st.width = v.width;
        st.height = v.height;
        // pixels in = pixels out: the sequence has the clip's pixel aspect, so nothing is stretched
        st.par = c.pixel_aspect();
    }
    st.frame_rate = rate;
    st.sample_rate = info.audio().map_or(48_000, |a| a.sample_rate.max(8000));
    let has_v = info.video.is_some();
    let has_a = info.has_audio();
    let (format, _) = output_format(info, preset);
    // (in f64: a file's frame size is whatever it says, and its area can pass u32)
    let area = info.video.as_ref().map_or(1920.0 * 1080.0, |v| f64::from(v.width) * f64::from(v.height));
    let bitrate_kbps = ((area * f64::from(preset.scale * preset.scale)) / 200.0).max(800.0) as u32;
    let mut p = Project::new("transcode");
    let item = p.add_item(name, filmcraft_project::Label::Iris, ItemKind::Media(c), None);
    let seq = p.new_sequence("transcode", st, usize::from(has_v), usize::from(has_a), None);
    // the opened source's length, not the project's stored one: a project can claim any duration
    let range = range.unwrap_or(TimeRange { start: Tick::ZERO, duration: src.info().duration });
    let mut placed = Vec::new();
    if has_v && let Some(ti) = p.make_track_item(item, TrackKind::Video, Tick::ZERO, range, rate) {
        placed.push((TrackKind::Video, ti));
    }
    if has_a && let Some(ti) = p.make_track_item(item, TrackKind::Audio, Tick::ZERO, range, rate) {
        placed.push((TrackKind::Audio, ti));
    }
    let q = p.sequence_mut(seq).ok_or("no sequence")?;
    for (k, ti) in placed {
        let t = if k == TrackKind::Video { &mut q.video_tracks[0] } else { &mut q.audio_tracks[0] };
        t.items.push(ti);
    }
    let settings = ExportSettings {
        format,
        path: out.to_string(),
        scale: preset.scale,
        include_audio: has_a,
        quality: 85,
        bitrate_kbps,
        part_of_batch: true,
        prores_profile: preset.prores.to_string(),
        output_file,
        ..Default::default()
    };
    let project = Arc::new(p);
    let provider = move |id: ItemId| (id == item).then(|| src.clone());
    filmcraft_export::export(&project, seq, &settings, &provider, progress).map_err(|e| e.to_string())
}

/// An output created exclusively while choosing its name. Unless kept after a successful
/// transcode, dropping it removes only that file (including on a cancelled or rejected job).
struct ReservedOutput {
    path: PathBuf,
    file: Option<Arc<std::fs::File>>,
    keep: bool,
}

impl ReservedOutput {
    fn path(&self) -> &Path {
        &self.path
    }

    fn file(&self) -> Option<Arc<std::fs::File>> {
        self.file.clone()
    }

    fn preserve(&mut self) {
        self.keep = true;
    }
}

impl Drop for ReservedOutput {
    fn drop(&mut self) {
        if !self.keep {
            // Only our own file goes: a replacement someone put at the path is theirs.
            let ours = self.file.as_deref().is_none_or(|f| filmcraft_export::path_is_file(&self.path.to_string_lossy(), f));
            // Release our handle before removal, which is required on Windows.
            self.file.take();
            if ours {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

/// Reserve a numbered output name without following a later replacement of its pathname.
fn reserve_unique_path(dir: &Path, stem: &str, suffix: &str, ext: &str, taken: &[String]) -> Result<ReservedOutput> {
    std::fs::create_dir_all(dir).map_err(|e| EngineError::Other(format!("{}: {e}", dir.display())))?;
    let mut n = 1;
    loop {
        let name = if n == 1 { format!("{stem}{suffix}.{ext}") } else { format!("{stem}{suffix} {n}.{ext}") };
        let path = dir.join(name);
        if taken.contains(&path.to_string_lossy().into_owned()) {
            n += 1;
            continue;
        }
        match std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path) {
            Ok(file) => {
                return Ok(ReservedOutput { path, file: Some(Arc::new(file)), keep: false });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(EngineError::Other(format!("{}: {e}", path.display()))),
        }
    }
}

/// Frames a transcode of `clip` will write (for progress totals).
pub fn frame_count(clip: &MediaClip, range: Option<TimeRange>) -> u64 {
    let rate = clip.frame_rate();
    let d = range.map_or(clip.info.duration, |r| r.duration);
    if clip.info.video.is_none() { 1 } else { rate.frame_at(d).max(1) as u64 }
}

/// `<dir>/<stem><suffix>.<ext>`, numbered when the name is taken.
pub fn unique_path(dir: &Path, stem: &str, suffix: &str, ext: &str, taken: &[String]) -> PathBuf {
    let mut n = 1;
    loop {
        let name = if n == 1 { format!("{stem}{suffix}.{ext}") } else { format!("{stem}{suffix} {n}.{ext}") };
        let p = dir.join(name);
        // a dangling symbolic link is taken too: writing through it would create the file where it points
        if std::fs::symlink_metadata(&p).is_err() && !taken.contains(&p.to_string_lossy().into_owned()) {
            return p;
        }
        n += 1;
    }
}

/// The file name without its extension, case folded, as proxy names are compared.
fn folded_stem(path: &str) -> Option<String> {
    Path::new(path).file_stem().map(|s| s.to_string_lossy().to_lowercase().chars().map(one_lowercase).collect())
}

/// The one lowercase form of `c`, a lowercase letter that may have two: `ς` at a word's end and `σ`
/// are both `Σ`. The dotless `ı` is a letter of its own, though its capital is `I`.
fn one_lowercase(c: char) -> char {
    let only = |mut letters: Vec<char>| if letters.len() == 1 { letters.pop() } else { None };
    if c == 'ı' {
        return c;
    }
    only(c.to_uppercase().collect()).and_then(|capital| only(capital.to_lowercase().collect())).unwrap_or(c)
}

/// The original's name a proxy named `<stem>_Proxy` or `<stem>_Proxy <n>` (as [`create`] names
/// them, numbered when taken) stands for, from its folded stem.
fn proxy_base(stem: &str) -> Option<&str> {
    let (base, suffix) = stem.rsplit_once("_proxy")?;
    (suffix.is_empty() || suffix.strip_prefix(' ').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))).then_some(base)
}

/// Pairs each of `originals` (item, original file path) with the one of `paths` named for it: a
/// file with the original's name, or `<name>_Proxy` or `<name>_Proxy <n>`, the names [`create`]
/// writes. Names compare without their extensions and ignore case (letters beyond ASCII too).
///
/// Every clip gets one file. A file can be named for two clips (`Scene_Proxy` is the clip
/// `Scene_Proxy`'s own name and a proxy name for `Scene`), so the clips with one file left take it
/// first, which settles the others. Refused when the counts differ, two originals share a name, a
/// clip is left without a file, or two files of one name (`Scene_Proxy.mov` and `.mp4`) fit the
/// same two clips.
pub fn match_by_name(originals: &[(ItemId, String)], paths: &[String]) -> std::result::Result<Vec<(ItemId, String)>, String> {
    let files = complete_matching(originals, paths)?;
    Ok(originals.iter().zip(files).map(|((item, _), f)| (*item, paths[f].clone())).collect())
}

fn complete_matching(originals: &[(ItemId, String)], paths: &[String]) -> std::result::Result<Vec<usize>, String> {
    if originals.len() != paths.len() {
        return Err(format!("select one proxy file for each clip: {} clips, {} files", originals.len(), paths.len()));
    }
    let names = originals
        .iter()
        .map(|(_, o)| folded_stem(o).ok_or_else(|| format!("{o} has no file name to match a proxy")))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut index = std::collections::HashMap::new();
    for (i, name) in names.iter().enumerate() {
        if index.insert(name.as_str(), i).is_some() {
            return Err(format!("two clips are named {name}; attach their proxies one at a time"));
        }
    }
    // The clips each file is named for: by the clip's own name, and as its proxy.
    let ends: Vec<Vec<usize>> = paths
        .iter()
        .map(|p| {
            let Some(stem) = folded_stem(p) else { return Vec::new() };
            let proxy = proxy_base(&stem).and_then(|b| index.get(b));
            index.get(stem.as_str()).into_iter().chain(proxy).copied().collect()
        })
        .collect();
    let mut candidates = vec![Vec::new(); names.len()];
    for (f, e) in ends.iter().enumerate() {
        for &o in e {
            candidates[o].push(f);
        }
    }
    let no_match = |o: usize| format!("no selected file matches {}; name a proxy like its clip, or with the _Proxy suffix", names[o]);
    let mut taken = vec![false; paths.len()];
    let mut chosen: Vec<Option<usize>> = vec![None; names.len()];
    // A clip with one file left takes it, which can leave another clip one file.
    let mut queue: Vec<usize> = (0..names.len()).rev().collect();
    while let Some(o) = queue.pop() {
        if chosen[o].is_some() {
            continue;
        }
        let mut free = candidates[o].iter().copied().filter(|&f| !taken[f]);
        match (free.next(), free.next()) {
            (None, _) => return Err(no_match(o)),
            (Some(f), None) => {
                chosen[o] = Some(f);
                taken[f] = true;
                queue.extend(ends[f].iter().copied().filter(|&other| chosen[other].is_none()));
            }
            _ => {}
        }
    }
    // Each clip left has two files left, and each file two clips. A name is a proxy name for only one other, so those
    // are pairs of clips with two files of one name: either clip could have either file.
    if let Some(o) = chosen.iter().position(Option::is_none) {
        return Err(format!("more than one selected file matches {}", names[o]));
    }
    chosen.into_iter().enumerate().map(|(o, f)| f.ok_or_else(|| no_match(o))).collect()
}

/// Keep complete pairings, including names like Scene and Scene_Proxy. For an incomplete
/// pick, never guess between clips. Prefer an unnumbered proxy to numbered copies.
fn partial_matching(originals: &[(ItemId, String)], paths: &[String]) -> Vec<std::result::Result<usize, &'static str>> {
    if let Ok(files) = complete_matching(originals, paths) {
        return files.into_iter().map(Ok).collect();
    }
    let mut index = std::collections::HashMap::new();
    let names: Vec<_> = originals.iter().map(|(_, path)| folded_stem(path)).collect();
    for (i, name) in names.iter().enumerate() {
        if let Some(name) = name {
            index.entry(name.as_str()).and_modify(|entry| *entry = None).or_insert(Some(i));
        }
    }
    let mut candidates = vec![Vec::new(); originals.len()];
    for (f, path) in paths.iter().enumerate() {
        let Some(stem) = folded_stem(path) else { continue };
        let own = index.get(stem.as_str());
        let proxy = proxy_base(&stem).and_then(|base| index.get(base));
        match (own, proxy) {
            (Some(Some(i)), None) => candidates[*i].push((f, false)),
            (None, Some(Some(i))) => candidates[*i].push((f, !stem.ends_with("_proxy"))),
            _ => {}
        }
    }
    names
        .iter()
        .zip(candidates)
        .map(|(name, files)| {
            let name = name.as_ref().ok_or("no file name")?;
            if index.get(name.as_str()) == Some(&None) {
                return Err("multiple clips share this name");
            }
            let mut preferred = files.iter().filter(|(_, numbered)| !numbered);
            match (preferred.next(), preferred.next()) {
                (Some((f, _)), None) => Ok(*f),
                (None, _) if files.len() == 1 => Ok(files[0].0),
                (None, _) => Err(if files.is_empty() { "no unique matching file" } else { "multiple numbered proxies" }),
                _ => Err("multiple matching files"),
            }
        })
        .collect()
}

fn attach_partial(s: &mut Session, originals: &[(ItemId, String)], paths: &[String]) -> Result<Value> {
    let mut pairs = Vec::new();
    let mut skipped = Vec::new();
    let mut used = vec![false; paths.len()];
    for ((item, source), candidate) in originals.iter().zip(partial_matching(originals, paths)) {
        match candidate {
            Ok(f) => {
                let path = &paths[f];
                if let Err(error) = check_proxy(s, *item, path) {
                    skipped.push(json!({"item":item.0, "source":source, "path":path, "reason":error.to_string()}));
                } else {
                    used[f] = true;
                    pairs.push((*item, path.clone()));
                }
            }
            Err(reason) => skipped.push(json!({"item":item.0, "source":source, "reason":reason})),
        }
    }
    // Each accepted pair has already passed check_proxy. Commit once without probing again.
    let mut result = if pairs.is_empty() { json!({"attached":[]}) } else { attach(s, &pairs, true)? };
    result["skipped"] = Value::Array(skipped);
    result["unused"] = json!(paths.iter().zip(used).filter_map(|(path, used)| (!used).then_some(path)).collect::<Vec<_>>());
    Ok(result)
}

fn media_path(p: &Project, item: ItemId) -> Option<(MediaClip, String, String)> {
    let it = p.item(item)?;
    let m = it.as_media()?;
    match &m.media {
        MediaRef::File { path } => Some((m.clone(), path.clone(), it.name.clone())),
        MediaRef::Generator(_) => None,
    }
}

fn items_param(s: &Session, p: &Value) -> Vec<ItemId> {
    match p.get("items").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(Value::as_u64).map(ItemId).collect(),
        None => u64_p(p, "item").map(|i| vec![ItemId(i)]).unwrap_or_else(|| s.state.project_selection.clone()),
    }
}

/// What a transcode of a file described by `info` writes under `preset`, and the extension its
/// file takes: the preset's format with video, else WAV. One rule for both, so a file is named for
/// what it holds.
pub(crate) fn output_format(info: &filmcraft_media::MediaInfo, preset: &Preset) -> (Format, &'static str) {
    if info.video.is_some() { (preset.format, preset.extension) } else { (Format::Wav, "wav") }
}

/// Whether the file `item` opens has no video, whatever the project stores of it: a project can
/// describe a file otherwise than it now is (a file replaced while the project was closed). False
/// when it can't be opened, which the job then reports.
fn opens_without_video(s: &Session, item: ItemId) -> bool {
    s.media.full_res_source(&s.project, item, &*s.services).is_some_and(|src| src.info().video.is_none())
}

/// Why an item gets no proxy or transcode when the file it opens has no video.
fn no_video_in_file(name: &str) -> String {
    format!("{name}: its file has no video")
}

/// Start a background transcode job over `work` (item, output path, preset). Returns the job id.
/// Every output is reserved under the preset's extension, a video file's, so a source without
/// video gets none: its reason goes in the job's warnings, and the job goes on to the others. It
/// goes on after one whose pictures can't be decoded too (no copy of it is kept), and fails then.
fn start_job(s: &mut Session, label: String, work: Vec<(ItemId, ReservedOutput, &'static Preset)>, on_done: OnDone, wait: bool) -> Result<u64> {
    let mut tasks = Vec::new();
    let mut total = 0;
    let mut started_from = Vec::new();
    for (item, output, pr) in work {
        let (clip, path, name) = media_path(&s.project, item).ok_or_else(|| bad("media.createProxies", format!("item {} is not file media", item.0)))?;
        let src = s.media.full_res_source(&s.project, item, &*s.services).ok_or_else(|| EngineError::Other(format!("{name}: no source")))?;
        if s.media.offline_status(item).is_some() {
            return Err(EngineError::Other(format!("{name} is offline; link it first")));
        }
        let source_duration = src.info().duration;
        total += frame_count(&clip, Some(TimeRange { start: Tick::ZERO, duration: source_duration }));
        started_from.push((item, path, clip.info.duration));
        tasks.push((item, clip, name, src, output, pr));
    }
    let id = s.next_job_id();
    let job = crate::Job { id, label, progress: Default::default(), result: Default::default() };
    job.progress.total.store(total, std::sync::atomic::Ordering::Relaxed);
    let outputs: Arc<Mutex<Vec<(ItemId, String)>>> = Arc::default();
    let source_durations: Arc<Mutex<Vec<(ItemId, Tick)>>> = Arc::default();
    let (prog, res, outs, durs) = (job.progress.clone(), job.result.clone(), outputs.clone(), source_durations.clone());
    let unreadable = s.media.offline_statuses();
    let run = move || {
        let t0 = web_time::Instant::now();
        let mut bytes = 0;
        let mut warnings = Vec::new();
        let mut blank = Vec::new();
        let mut err = None;
        let n = tasks.len();
        for (k, (item, clip, name, src, mut output, pr)) in tasks.into_iter().enumerate() {
            if prog.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                err = Some("cancelled".to_string());
                break;
            }
            *prog.status.lock().unwrap_or_else(|e| e.into_inner()) = format!("{name} ({} of {n})", k + 1);
            let out = output.path().to_string_lossy().into_owned();
            // a source without video gets no output, though its item was taken: the output
            // dropped here takes its reserved file with it
            if src.info().video.is_none() {
                warnings.push(no_video_in_file(&name));
                continue;
            }
            // the length of the file actually transcoded
            let source_duration = src.info().duration;
            let seen: Arc<Mutex<crate::watched::Seen>> = Arc::default();
            let src = Watched::new(src, seen.clone());
            let made = transcode_with_file(&clip, &name, src, None, &out, output.file(), pr, &prog);
            match made {
                Ok(r) => {
                    // (a copy without a picture is dropped here, and its file with it; so is one of
                    // the slate that stands for pictures there is no decoder for)
                    let slate = unreadable(item).map(|st| format!("{name}: its pictures can't be decoded ({}), so no copy was made", st.error));
                    let missing = || {
                        let seen = seen.lock().unwrap_or_else(|e| e.into_inner());
                        seen.missing(&name, "copy").map_err(|e| format!("{e}, so no copy was made"))
                    };
                    match slate.map_or_else(missing, Err) {
                        Ok(some) => warnings.extend(some),
                        Err(why) => {
                            blank.push(why);
                            continue;
                        }
                    }
                    bytes += r.bytes;
                    warnings.extend(r.warnings);
                    output.preserve();
                    durs.lock().unwrap_or_else(|e| e.into_inner()).push((item, source_duration));
                    outs.lock().unwrap_or_else(|e| e.into_inner()).push((item, out));
                }
                Err(e) => {
                    err = Some(format!("{name}: {e}"));
                    break;
                }
            }
        }
        let secs = t0.elapsed().as_secs_f64();
        let frames = prog.done.load(std::sync::atomic::Ordering::Relaxed);
        let r = match err.or_else(|| (!blank.is_empty()).then(|| blank.join("; "))) {
            Some(e) => {
                *prog.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
                Err(e)
            }
            None => {
                Ok(Report { path: String::new(), frames, seconds: secs, bytes, render_fps: frames as f64 / secs.max(1e-6), warnings, ..Default::default() })
            }
        };
        *prog.status.lock().unwrap_or_else(|e| e.into_inner()) = match &r {
            Ok(_) => format!("Done in {secs:.1}s"),
            Err(e) => e.clone(),
        };
        // the result first: a finished job whose result is not there yet reads as one that worked
        *res.lock().unwrap_or_else(|x| x.into_inner()) = Some(r);
        prog.finished.store(true, std::sync::atomic::Ordering::Release);
    };
    // on the background pool (ADR 0002), not beside the monitors on rayon's global pool
    let run = move || filmcraft_export::on_own_threads(0, run);
    let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), run);
    s.jobs.push(job);
    s.media_jobs.push(PendingJob { job: id, on_done, outputs, source_durations, started_from, epoch: s.document_epoch });
    if wait || cfg!(target_arch = "wasm32") {
        run();
        poll(s);
    } else {
        crate::export_tools::spawn_job(s, id, "filmcraft-proxies", run)?;
    }
    Ok(id)
}

/// Apply the outputs of finished media jobs (attach proxies, switch to transcodes).
pub fn poll(s: &mut Session) {
    use std::sync::atomic::Ordering;
    let finished: Vec<usize> = s
        .media_jobs
        .iter()
        .enumerate()
        .filter(|(_, pj)| s.jobs.iter().find(|j| j.id == pj.job).is_none_or(|j| j.progress.finished.load(Ordering::Relaxed)))
        .map(|(i, _)| i)
        .collect();
    for i in finished.into_iter().rev() {
        let pj = s.media_jobs.remove(i);
        let outs = std::mem::take(&mut *pj.outputs.lock().unwrap_or_else(|e| e.into_inner()));
        let source_durations = std::mem::take(&mut *pj.source_durations.lock().unwrap_or_else(|e| e.into_inner()));
        if pj.epoch != s.document_epoch {
            // the project was replaced under the job: its ids may now name unrelated items
            if !outs.is_empty() {
                s.error_toast("job", "the project was replaced; the media copies were not applied");
            }
            continue;
        }
        let (outs, changed): (Vec<_>, Vec<_>) = outs.into_iter().partition(|(item, _)| unchanged_since_start(&s.project, *item, &pj.started_from));
        for (item, _) in &changed {
            let name = s.project.item(*item).map_or_else(|| format!("item {}", item.0), |i| i.name.clone());
            s.error_toast("job", format!("{name} changed while its copy was made; the copy was not applied"));
        }
        if outs.is_empty() {
            continue;
        }
        let r = match pj.on_done {
            OnDone::AttachProxies => attach_checked(s, &outs, false, &source_durations).map(|_| ()),
            OnDone::ReplaceMedia => replace_media(s, &outs),
            OnDone::Nothing => Ok(()),
        };
        if let Err(e) = r {
            s.error_toast("job", e.to_string());
        }
    }
}

/// Whether `item` is still the file (path and stored length) it was when the job started.
pub(crate) fn unchanged_since_start(p: &Project, item: ItemId, started: &[(ItemId, String, Tick)]) -> bool {
    let Some((_, path, dur)) = started.iter().find(|(i, ..)| *i == item) else { return true };
    media_path(p, item).is_some_and(|(clip, now, _)| now == *path && clip.info.duration == *dur)
}

/// How many frames shorter than its original a proxy may be (an Insta360 `.lrv` ends up to two
/// frames before its recording).
pub const PROXY_SHORT_FRAMES: i64 = 3;

/// Check a proxy file against its clip: duration within one frame (or up to
/// [`PROXY_SHORT_FRAMES`] shorter), same frame rate.
pub(crate) fn check_proxy(s: &Session, item: ItemId, path: &str) -> Result<()> {
    check_proxy_against(s, item, path, None)
}

/// [`check_proxy`]; `source_duration` is the length a generated proxy has (the opened source's),
/// when known; otherwise the clip's stored duration.
fn check_proxy_against(s: &Session, item: ItemId, path: &str, source_duration: Option<Tick>) -> Result<()> {
    let (clip, _, name) = media_path(&s.project, item).ok_or_else(|| bad("media.attachProxies", format!("item {} is not file media", item.0)))?;
    let src = s.media.open_file(path, &*s.services).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let pi = src.info();
    let fd = clip.info.frame_rate().frame_duration();
    let expected = source_duration.unwrap_or(clip.info.duration);
    let over = pi.duration.0.saturating_sub(expected.0);
    if over > fd.0 || over < -fd.0.saturating_mul(PROXY_SHORT_FRAMES) {
        return Err(EngineError::Other(format!(
            "{}: the proxy is {:.3}s long but {name} is {:.3}s",
            Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            pi.duration.seconds(),
            expected.seconds()
        )));
    }
    if let (Some(a), Some(b)) = (&pi.video, &clip.info.video)
        && a.frame_rate != b.frame_rate
    {
        return Err(EngineError::Other(format!("the proxy runs at {} fps but {name} at {} fps", a.frame_rate.label(), b.frame_rate.label())));
    }
    if pi.video.is_none() && clip.info.video.is_some() {
        return Err(EngineError::Other("the proxy has no video".into()));
    }
    Ok(())
}

/// Attach proxies (checked unless `force`). One undo step.
pub fn attach(s: &mut Session, pairs: &[(ItemId, String)], force: bool) -> Result<Value> {
    attach_checked(s, pairs, force, &[])
}

/// [`attach`] with the source lengths of generated proxies, which the check uses in place of the stored duration.
fn attach_checked(s: &mut Session, pairs: &[(ItemId, String)], force: bool, source_durations: &[(ItemId, Tick)]) -> Result<Value> {
    if !force {
        for (i, p) in pairs {
            check_proxy_against(s, *i, p, source_durations.iter().find(|(d, _)| d == i).map(|&(_, t)| t))?;
        }
    }
    let pairs = pairs.to_vec();
    s.edit("Attach Proxies", |proj, _| {
        for (i, p) in &pairs {
            if let Some(m) = proj.item_mut(*i).and_then(|it| it.as_media_mut()) {
                m.proxy = Some(MediaRef::File { path: p.clone() });
            }
        }
        Ok(())
    })?;
    Ok(json!({"attached": pairs.iter().map(|(i, p)| json!({"item": i.0, "path": p})).collect::<Vec<_>>()}))
}

fn replace_media(s: &mut Session, outs: &[(ItemId, String)]) -> Result<()> {
    for (i, p) in outs {
        let q = json!({"item": i.0, "path": p, "force": true, "relinkOthers": false});
        crate::relink::relink(s, &q)?;
    }
    Ok(())
}

/// Where proxies of `media` go: the chosen folder, else `<media dir>/Proxies`.
pub fn proxy_dir(media: &str, dest: Option<&str>) -> PathBuf {
    match dest {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => Path::new(media).parent().unwrap_or(Path::new(".")).join("Proxies"),
    }
}

/// `media.createProxies {items?, preset?, destination?, wait?}`.
pub fn create(s: &mut Session, p: &Value) -> Result<Value> {
    let pr = preset(str_p(p, "preset").unwrap_or(DEFAULT_PROXY_PRESET)).ok_or_else(|| bad("media.createProxies", "unknown preset (see media.proxyPresets)"))?;
    let items = items_param(s, p);
    // default: Project Settings ▸ Scratch Disks ▸ Captured and Generated, else next to the media
    let dest = str_p(p, "destination").map(str::to_string).or_else(|| {
        crate::project_tools::trusted_scratch(s.project.settings.scratch.captured.as_deref(), s.path.as_deref(), &s.prefs.auto_save.scratch_folders)
            .map(|d| d.join("Proxies").to_string_lossy().into_owned())
    });
    let mut work = Vec::new();
    let mut taken = Vec::new();
    let mut skipped = Vec::new();
    for i in items {
        let Some((clip, path, name)) = media_path(&s.project, i) else {
            skipped.push(json!({"item": i.0, "reason": "not file media"}));
            continue;
        };
        if !matches!(clip.info.kind, MediaKind::Movie) || clip.info.video.is_none() {
            skipped.push(json!({"item": i.0, "reason": format!("{name} has no video to proxy")}));
            continue;
        }
        let path = match s.media.follow(&path) {
            Ok(file) => file,
            Err(why) => {
                skipped.push(json!({"item": i.0, "reason": format!("{path} is not opened: {why}")}));
                continue;
            }
        };
        // a proxy is made of the file the item opens, which can have no video though the project
        // stores some
        if opens_without_video(s, i) {
            skipped.push(json!({"item": i.0, "reason": no_video_in_file(&name)}));
            continue;
        }
        let stem = Path::new(&path).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or(name);
        let output = reserve_unique_path(&proxy_dir(&path, dest.as_deref()), &stem, "_Proxy", pr.extension, &taken)?;
        let out = output.path().to_string_lossy().into_owned();
        taken.push(out.clone());
        work.push((i, output, pr));
    }
    if work.is_empty() {
        return Err(EngineError::Other(format!("nothing to proxy: {}", skipped.iter().filter_map(|v| v["reason"].as_str()).collect::<Vec<_>>().join("; "))));
    }
    let outputs: Vec<Value> = work.iter().map(|(i, o, _)| json!({"item": i.0, "path": o.path()})).collect();
    let n = work.len();
    let label = format!("Create Proxies ({n} clip{})", if n == 1 { "" } else { "s" });
    let attach = bool_p(p, "attach").unwrap_or(true);
    let job = start_job(s, label, work, if attach { OnDone::AttachProxies } else { OnDone::Nothing }, bool_p(p, "wait").unwrap_or(false))?;
    Ok(json!({"job": job, "preset": pr.id, "outputs": outputs, "skipped": skipped}))
}

/// Copy to a new file, numbering collisions without replacing another take. Open the input
/// first and create the output exclusively, so a failed read or a competing copy cannot replace
/// an existing destination. Relink only after the copy's identity has been checked.
fn copy_for_ingest(s: &mut Session, item: ItemId, path: &str, dir: &Path) -> Result<String> {
    let source = Path::new(path);
    let name = source.file_name().ok_or_else(|| bad("ingest", "source has no file name"))?;
    let mut input = std::fs::File::open(source).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    std::fs::create_dir_all(dir).map_err(|e| EngineError::Other(format!("{}: {e}", dir.display())))?;
    let mut number = 1u64;
    let (out, output) = loop {
        let mut next = if number == 1 { name.to_os_string() } else { source.file_stem().unwrap_or(name).to_os_string() };
        if number != 1 {
            next.push(format!(" {number}"));
            if let Some(extension) = source.extension() {
                next.push(".");
                next.push(extension);
            }
        }
        let out = dir.join(next);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&out) {
            Ok(output) => break (out, output),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                number = number.checked_add(1).ok_or_else(|| bad("ingest", "no unused destination name"))?;
            }
            Err(e) => return Err(EngineError::Other(format!("{}: {e}", out.display()))),
        }
    };
    // The copy is moved into this block so it is closed before its identity is read (`drop` of a
    // File does nothing on wasm32, where clippy flags it).
    let copied = {
        let mut output = output;
        std::io::copy(&mut input, &mut output).and_then(|_| output.set_permissions(input.metadata()?.permissions()))
    };
    let out_s = out.to_string_lossy().into_owned();
    let linked = copied.map_err(|e| EngineError::Other(format!("copying {path}: {e}"))).and_then(|_| {
        let a = crate::relink::identity_of(&*s.services, path).map_err(|e| EngineError::Other(e.to_string()))?;
        let b = crate::relink::identity_of(&*s.services, &out_s).map_err(|e| EngineError::Other(e.to_string()))?;
        if a != b {
            return Err(EngineError::Other(format!("the copy of {} doesn't match the original", name.to_string_lossy())));
        }
        // The generated suffix may change the name; every other relink check still applies.
        crate::relink::relink(s, &json!({"item": item.0, "path": out_s, "relinkOthers": false, "match": {"fileName": false}}))?;
        Ok(())
    });
    if let Err(error) = linked {
        // Only this operation's exclusively created file can be removed on failure.
        if let Err(cleanup) = std::fs::remove_file(&out) {
            return Err(EngineError::Other(format!("{error}; removing incomplete copy {}: {cleanup}", out.display())));
        }
        return Err(error);
    }
    Ok(out_s)
}

/// Ingest freshly imported items per the project's ingest settings. Transcodes and proxies are
/// made by a job; `wait` makes them before this returns, and brings a failed one back as `error`
/// (the items are imported, and what the job had finished is used, whatever became of the rest).
pub fn ingest(s: &mut Session, items: &[ItemId], wait: bool) -> Result<Value> {
    let ing = s.project.settings.ingest.clone();
    if !ing.enabled || items.is_empty() {
        return Ok(Value::Null);
    }
    // Ingest settings travel in a project file. A destination only becomes active after this
    // machine has chosen it, or when it is safely inside the project folder.
    let destination = ing
        .destination
        .as_deref()
        .filter(|d| !d.is_empty())
        .and_then(|d| crate::project_tools::trusted_scratch(Some(d), s.path.as_deref(), &s.prefs.auto_save.scratch_folders));
    if ing.destination.as_deref().is_some_and(|d| !d.is_empty()) && destination.is_none() {
        s.toast("Ingest: ignoring an untrusted project destination; choose it locally in Ingest Settings to enable copying.");
        return Ok(json!({"skipped": "untrusted ingest destination"}));
    }
    let mut copied = Vec::new();
    let copy = matches!(ing.action, IngestAction::Copy | IngestAction::CopyAndCreateProxies);
    if copy {
        for &i in items {
            let Some((_, path, _)) = media_path(&s.project, i) else { continue };
            let dir = match &destination {
                Some(d) => d.clone(),
                _ => Path::new(&path).parent().unwrap_or(Path::new(".")).join("Ingested Media"),
            };
            if Path::new(&path).file_name().is_some_and(|name| Path::new(&path) == dir.join(name)) {
                continue;
            }
            let out_s = copy_for_ingest(s, i, &path, &dir)?;
            copied.push(json!({"item": i.0, "path": out_s}));
        }
    }
    let mut job = Value::Null;
    match ing.action {
        IngestAction::CreateProxies | IngestAction::CopyAndCreateProxies => {
            let p = json!({"items": items.iter().map(|i| i.0).collect::<Vec<_>>(), "preset": if ing.preset.is_empty() { DEFAULT_PROXY_PRESET } else { ing.preset.as_str() }, "destination": destination.as_ref().map(|d| d.to_string_lossy().into_owned()), "wait": wait});
            if items.iter().any(|i| s.project.item(*i).and_then(|x| x.as_media()).is_some_and(|m| m.info.video.is_some() && m.info.kind == MediaKind::Movie)) {
                job = create(s, &p)?;
            }
        }
        IngestAction::Transcode => {
            let pr =
                preset(if ing.preset.is_empty() { DEFAULT_TRANSCODE_PRESET } else { ing.preset.as_str() }).ok_or_else(|| bad("ingest", "unknown preset"))?;
            let mut work = Vec::new();
            let mut taken = Vec::new();
            for &i in items {
                let Some((clip, path, name)) = media_path(&s.project, i) else { continue };
                // a transcode is made of the file the item opens, and written as a movie
                if clip.info.video.is_none() || opens_without_video(s, i) {
                    continue;
                }
                let dir = match &destination {
                    Some(d) => d.clone(),
                    _ => Path::new(&path).parent().unwrap_or(Path::new(".")).join("Ingested Media"),
                };
                let stem = Path::new(&path).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or(name);
                let output = reserve_unique_path(&dir, &stem, "", pr.extension, &taken)?;
                let out = output.path().to_string_lossy().into_owned();
                taken.push(out.clone());
                work.push((i, output, pr));
            }
            if !work.is_empty() {
                let id = start_job(s, format!("Ingest: transcode {} clip(s)", work.len()), work, OnDone::ReplaceMedia, wait)?;
                job = json!({"job": id});
            }
        }
        IngestAction::Copy => {}
    }
    let mut out = json!({"copied": copied, "job": job});
    if wait && let Some(e) = job["job"].as_u64().and_then(|id| failure(s, id)) {
        out["error"] = json!(e);
    }
    Ok(out)
}

/// `media.createProxies`: waited for, a job that failed is the command failing (the proxies it had
/// made are attached all the same).
fn create_proxies(s: &mut Session, p: &Value) -> Result<Value> {
    let out = create(s, p)?;
    if bool_p(p, "wait") == Some(true)
        && let Some(e) = out["job"].as_u64().and_then(|id| failure(s, id))
    {
        return Err(EngineError::Other(e));
    }
    Ok(out)
}

/// Why job `id` failed, once it has.
pub(crate) fn failure(s: &Session, id: u64) -> Option<String> {
    let j = s.jobs.iter().find(|j| j.id == id)?;
    j.result.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.as_ref().err().cloned()
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "media.createProxies",
            label: "Create Proxies…",
            menu: &["Clip", "Proxy"],
            shortcut: None,
            params: r#"{"items":[id]?,"preset":"prores_proxy_quarter|prores_proxy_half|prores_lt_half|h264_quarter|h264_half","destination":str?,"attach":bool=true,"wait":bool=false}"#,
            enabled: has_file_media,
            run: create_proxies,
            journal: true,
        },
        CommandSpec {
            id: "media.attachProxies",
            label: "Attach Proxies…",
            menu: &["Clip", "Proxy"],
            shortcut: None,
            params: r#"{"item":id,"path":str}|{"items":[id],"paths":[str],"byName":bool=false,"partial":bool=false},"force":bool=false"#,
            enabled: has_file_media,
            run: |s, p| {
                let partial = bool_p(p, "partial").unwrap_or(false);
                let by_name = bool_p(p, "byName").unwrap_or(false);
                let force = bool_p(p, "force").unwrap_or(false);
                if partial && (!by_name || force || p.get("items").is_none()) {
                    return Err(bad("media.attachProxies", "partial requires a byName batch without force"));
                }
                let (items, paths) = if p.get("items").is_some() || p.get("paths").is_some() {
                    let items = p.get("items").and_then(Value::as_array).ok_or_else(|| bad("media.attachProxies", "`items` must be an array"))?;
                    let paths = p.get("paths").and_then(Value::as_array).ok_or_else(|| bad("media.attachProxies", "`paths` must be an array"))?;
                    if items.is_empty() || paths.is_empty() || (!partial && items.len() != paths.len()) {
                        return Err(bad("media.attachProxies", "select clips and proxy files in equal numbers unless using partial matching"));
                    }
                    let items = items
                        .iter()
                        .map(|item| item.as_u64().map(ItemId).ok_or_else(|| bad("media.attachProxies", "each item must be an id")))
                        .collect::<Result<Vec<_>>>()?;
                    let paths = paths
                        .iter()
                        .map(|path| {
                            path.as_str()
                                .filter(|p| !p.is_empty())
                                .map(str::to_owned)
                                .ok_or_else(|| bad("media.attachProxies", "each path must be a non-empty string"))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    (items, paths)
                } else {
                    let item = u64_p(p, "item").map(ItemId).ok_or_else(|| bad("media.attachProxies", "need `item`"))?;
                    let path = str_p(p, "path").filter(|path| !path.is_empty()).ok_or_else(|| bad("media.attachProxies", "need non-empty `path`"))?;
                    (vec![item], vec![path.to_string()])
                };
                let pairs = if by_name {
                    let originals = items
                        .into_iter()
                        .map(|item| {
                            media_path(&s.project, item)
                                .map(|(_, path, _)| (item, path))
                                .ok_or_else(|| bad("media.attachProxies", format!("item {} is not file media", item.0)))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    if partial {
                        return attach_partial(s, &originals, &paths);
                    }
                    match_by_name(&originals, &paths).map_err(|e| bad("media.attachProxies", e))?
                } else {
                    items.into_iter().zip(paths).collect()
                };
                attach(s, &pairs, force)
            },
            journal: true,
        },
        CommandSpec {
            id: "media.detachProxies",
            label: "Detach Proxies",
            menu: &["Clip", "Proxy"],
            shortcut: None,
            params: r#"{"items":[id]?}"#,
            enabled: has_file_media,
            run: |s, p| {
                // a target that is given but can't be read is refused: it never detaches the
                // proxies of the Project panel's selection
                let items = target_items_p(p, "media.detachProxies")?.unwrap_or_else(|| s.state.project_selection.clone());
                let n = s.edit("Detach Proxies", |proj, _| {
                    let mut n = 0;
                    for i in &items {
                        if let Some(m) = proj.item_mut(*i).and_then(|it| it.as_media_mut())
                            && m.proxy.take().is_some()
                        {
                            n += 1;
                        }
                    }
                    Ok(n)
                })?;
                Ok(json!({"detached": n}))
            },
            journal: true,
        },
        CommandSpec {
            id: "media.reconnectFullRes",
            label: "Reconnect Full Resolution Media…",
            menu: &["Clip", "Proxy"],
            shortcut: None,
            params: r#"{"item":id,"path":str}"#,
            enabled: has_file_media,
            run: |s, p| {
                let item = u64_p(p, "item").map(ItemId).ok_or_else(|| bad("media.reconnectFullRes", "need `item`"))?;
                if s.project.item(item).and_then(|i| i.as_media()).is_none_or(|m| m.proxy.is_none()) {
                    return Err(EngineError::Other("the clip has no proxy attached".into()));
                }
                let mut q = p.clone();
                q["match"] = json!({"fileName": false, "extension": false});
                q["relinkOthers"] = json!(false);
                crate::relink::relink(s, &q)
            },
            journal: true,
        },
        CommandSpec {
            id: "media.toggleProxies",
            label: "Toggle Proxies",
            menu: &["View"],
            shortcut: None,
            params: r#"{"enabled":bool?}"#,
            enabled: always,
            run: |s, p| {
                let on = bool_p(p, "enabled").unwrap_or(!s.prefs.media.enable_proxies);
                let mut next = s.prefs.clone();
                next.media.enable_proxies = on;
                s.set_prefs(next).map_err(|e| EngineError::Other(format!("saving preferences: {e}")))?;
                let attached = s.project.items.values().filter(|i| i.as_media().is_some_and(|m| m.proxy.is_some())).count();
                Ok(json!({"enabled": on, "clipsWithProxies": attached}))
            },
            journal: false,
        },
        CommandSpec {
            id: "media.proxyPresets",
            label: "Proxy Presets",
            menu: &[],
            shortcut: None,
            params: "{}",
            enabled: always,
            run: |_, _| Ok(serde_json::to_value(PRESETS).unwrap_or_default()),
            journal: false,
        },
        CommandSpec {
            id: "project.ingestSettings",
            label: "Ingest Settings…",
            menu: &[],
            shortcut: None,
            params: r#"{"enabled":bool?,"action":"copy|transcode|createProxies|copyAndCreateProxies"?,"destination":str?,"preset":str?}"#,
            enabled: always,
            run: |s, p| {
                let mut ing = s.project.settings.ingest.clone();
                if let Some(b) = bool_p(p, "enabled") {
                    ing.enabled = b;
                }
                if let Some(a) = p.get("action") {
                    ing.action = serde_json::from_value(a.clone()).map_err(|e| bad("project.ingestSettings", e.to_string()))?;
                }
                if let Some(d) = p.get("destination") {
                    ing.destination = d.as_str().filter(|d| !d.is_empty()).map(str::to_string);
                    if let Some(d) = ing.destination.as_ref() {
                        crate::project_tools::remember_scratch_folders(s, std::slice::from_ref(d));
                    }
                }
                if let Some(pr) = str_p(p, "preset") {
                    if !pr.is_empty() && preset(pr).is_none() {
                        return Err(bad("project.ingestSettings", format!("unknown preset `{pr}`")));
                    }
                    ing.preset = pr.to_string();
                }
                if ing != s.project.settings.ingest {
                    let v = ing.clone();
                    s.edit("Ingest Settings", |proj, _| {
                        proj.settings.ingest = v;
                        Ok(())
                    })?;
                }
                Ok(serde_json::to_value(&s.project.settings.ingest).unwrap_or_default())
            },
            journal: true,
        },
    ]
}

fn has_file_media(s: &Session) -> std::result::Result<(), String> {
    if s.project.items.values().any(|i| i.as_media().is_some_and(|m| matches!(m.media, MediaRef::File { .. }))) {
        Ok(())
    } else {
        Err("the project has no file-based media".into())
    }
}
