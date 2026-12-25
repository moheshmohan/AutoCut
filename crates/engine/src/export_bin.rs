//! Send a bin to the export queue (`export.queue.addBin`): one export for every clip, subclip and
//! sequence in it and in the bins inside it, each over its own range.
//!
//! A clip or subclip is exported through a sequence made to match it (its size, rate, pixel aspect
//! and sound), over its In/Out marks or the subclip's range. Those sequences are in the queue's
//! copy of the project only: the open project, its history and its selection don't change.
//!
//! Every file is named after its item ([`crate::export_outputs`] numbers a name that is taken, by
//! another export or by a file already in the folder). Items the format can't take (a sound file
//! sent to a video format) and items that aren't footage are left out and listed in `skipped`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use filmcraft_export::ExportSettings;
use filmcraft_project::{AudioChannels, BinId, ItemId, ItemKind, MediaClip, MediaRef, Project, TrackKind, resolve_auto_points};
use filmcraft_time::{Tick, TimeRange};
use serde_json::{Value, json};

use crate::commands::{audio_placement_specs, bad, checked_u64_p, default_seq_settings_for, frame_360};
use crate::export_outputs::{MAX_QUEUE, Names, Writes};
use crate::export_tools::{Pending, default_export_dir, enqueue, expand_home, file_safe, range_param, settings_from_params};
use crate::{Result, Session};

const CMD: &str = "export.queue.addBin";

/// What asks for a range. Each item has its own, so one given here is an error, not ignored
/// (`start` alone is the queue's flag).
const RANGE_KEYS: [&str; 10] =
    ["range", "ranges", "startTime", "startFrame", "startSeconds", "startTimecode", "endTime", "endFrame", "endSeconds", "endTimecode"];

/// An item of the bin, ready to queue.
struct Prepared {
    /// The file's name, without folder and extension.
    name: String,
    sequence: ItemId,
    /// The clip, when `sequence` was made for it.
    source: Option<ItemId>,
    range: Option<TimeRange>,
}

pub(crate) fn queue_add_bin(s: &mut Session, p: &Value) -> Result<Value> {
    let id = checked_u64_p(p, "bin").map(BinId).ok_or_else(|| bad(CMD, "need `bin`: the id of a Project bin"))?;
    let bin = s.project.root.find_bin(id).ok_or_else(|| bad(CMD, format!("no bin {}", id.0)))?;
    let bin_name = bin.name.clone();
    let mut ids = Vec::new();
    bin.all_items(&mut ids);
    if ids.is_empty() {
        return Err(bad(CMD, format!("the bin `{bin_name}` is empty")));
    }
    if s.export_queue.items.len().saturating_add(ids.len()) > MAX_QUEUE {
        return Err(bad(CMD, format!("the export queue holds at most {MAX_QUEUE} exports")));
    }
    if let Some(k) = RANGE_KEYS.iter().find(|k| p.get(**k).is_some_and(|v| !v.is_null())) {
        return Err(bad(CMD, format!("`{k}`: each item is exported over its own range (its In/Out marks, or a subclip's range)")));
    }
    let (preset, settings) = settings_from_params(s, p, CMD)?;
    let dir = folder(s, p)?;

    // all the sequences first: the names then share one copy of the project
    let mut project = Project::clone(&s.project);
    let mut prepared = Vec::new();
    let mut skipped = Vec::new();
    for id in ids {
        match prepare(s, &mut project, id, &settings) {
            Ok(x) => prepared.push(x),
            Err(reason) => skipped.push(json!({"item": id.0, "name": s.project.item(id).map(|i| i.name.as_str()), "reason": reason})),
        }
    }
    if prepared.is_empty() {
        let why = skipped.first().and_then(|x| x["reason"].as_str()).unwrap_or_default();
        return Err(bad(CMD, format!("nothing in the bin `{bin_name}` can be exported ({why})")));
    }
    let project = Arc::new(project);
    let mut names = Names::in_folder(s, &dir);
    let mut items = Vec::new();
    for x in prepared {
        let mut st = settings.clone();
        st.range = x.range;
        let path = dir.join(format!("{}.{}", file_safe(&x.name), st.extension()));
        let writes = Writes::new(&project, x.sequence, &st);
        st.path = names.numbered(&writes, &path.to_string_lossy(), 1, true, CMD)?;
        items.push(Pending { sequence: x.sequence, source_item: x.source, settings: st });
    }
    let mut out = enqueue(s, p, &project, preset.as_ref(), items);
    out["skipped"] = json!(skipped);
    Ok(out)
}

/// The folder the exports go to: `path`, else where exports go by default.
fn folder(s: &Session, p: &Value) -> Result<PathBuf> {
    let dir = match p.get("path") {
        None | Some(Value::Null) => return Ok(default_export_dir(s)),
        Some(v) => v.as_str().filter(|x| !x.trim().is_empty()).map(|x| PathBuf::from(expand_home(x))),
    };
    match dir {
        Some(d) if !d.is_file() => Ok(d),
        _ => Err(bad(CMD, "`path` is the folder the exports go to")),
    }
}

/// Make the item `id` ready in `project`, or say why it can't be exported with `settings`.
fn prepare(s: &Session, project: &mut Project, id: ItemId, settings: &ExportSettings) -> std::result::Result<Prepared, String> {
    let item = s.project.item(id).ok_or("the item is missing")?;
    if let ItemKind::Sequence(q) = &item.kind {
        if q.duration() <= Tick::ZERO {
            return Err("the sequence is empty".into());
        }
        let picture = q.video_tracks.iter().any(|t| !t.items.is_empty()) || settings.burn_captions && q.caption_tracks.iter().any(|t| !t.captions.is_empty());
        needs(settings, picture, q.audio_tracks.iter().any(|t| !t.items.is_empty()))?;
        // its In/Out when set, else all of it
        let range = range_param(s, project, id, None, &Value::Null, CMD).map_err(|e| e.to_string())?;
        return Ok(Prepared { name: item.name.clone(), sequence: id, source: None, range });
    }
    if !matches!(item.kind, ItemKind::Media(_) | ItemKind::Subclip { .. }) {
        return Err("not a clip or a sequence".into());
    }
    let (_, media, subclip) = s.project.resolve_media(id).ok_or("the clip's media is missing")?;
    needs(settings, media.info.has_video(), media.info.has_audio())?;
    let range = subclip.or_else(|| crate::clip_ops::source_view(s, id).map(|v| v.selected_range())).ok_or("the clip has no range")?;
    filmcraft_export::validate_range(range).map_err(|e| e.to_string())?;
    let sequence = sequence_of(project, id, &item.name, media, range).ok_or("the clip can't be put in a sequence")?;
    Ok(Prepared { name: export_name(&item.name, media), sequence, source: Some(id), range: Some(TimeRange::new(Tick::ZERO, range.duration)) })
}

/// Whether the format has something to export: a picture for a video format, else sound.
fn needs(settings: &ExportSettings, picture: bool, sound: bool) -> std::result::Result<(), String> {
    match settings.has_video() {
        true if !picture => Err(format!("no picture for {}", settings.format.label())),
        false if !sound => Err(format!("no sound for {}", settings.format.label())),
        _ => Ok(()),
    }
}

/// `C0012.MP4` is exported as `C0012`: the media file's own extension is no part of the name.
fn export_name(name: &str, media: &MediaClip) -> String {
    let own = match &media.media {
        MediaRef::File { path } => Path::new(path).extension(),
        MediaRef::Generator(_) => None,
    };
    let n = Path::new(name);
    match (n.extension(), own, n.file_stem()) {
        (Some(a), Some(b), Some(stem)) if a.eq_ignore_ascii_case(b) => stem.to_string_lossy().into_owned(),
        _ => name.to_string(),
    }
}

/// A sequence in `project` that matches the clip `item` and holds `range` of it.
fn sequence_of(project: &mut Project, item: ItemId, name: &str, media: &MediaClip, range: TimeRange) -> Option<ItemId> {
    let mut settings = default_seq_settings_for(media);
    let size = (settings.width, settings.height);
    let rate = settings.frame_rate;
    let mut picture = None;
    if media.info.has_video() {
        let mut clip = project.make_track_item(item, TrackKind::Video, Tick::ZERO, range, rate)?;
        // to the clip's own end, also between two frames
        clip.duration = range.duration;
        frame_360(project, item, &mut clip, size);
        for e in &mut clip.effects {
            resolve_auto_points(e, size, size);
        }
        picture = Some(clip);
    }
    let mut sound = Vec::new();
    if media.info.has_audio() {
        let map = media.interpret.audio_channels.as_ref().map_or(&[][..], |m| m.clips.as_slice());
        for spec in audio_placement_specs(map, media.info.audio_streams.len()) {
            let mut clip = project.make_track_item(item, TrackKind::Audio, Tick::ZERO, range, rate)?;
            clip.duration = range.duration;
            clip.audio_stream = spec.audio_stream;
            if spec.audio_stream > 0 {
                clip.source_channels.clear();
            }
            if let Some(c) = spec.source_channels {
                clip.source_channels = c;
            }
            let channels = match clip.source_channels.len() {
                0 => media.info.audio_streams.get(clip.audio_stream).map_or(0, |a| a.channels as usize),
                n => n,
            };
            let layout = match channels {
                0 | 1 => AudioChannels::Mono,
                2..=5 => AudioChannels::Stereo,
                _ => AudioChannels::Surround51,
            };
            if layout == AudioChannels::Surround51 {
                settings.audio_master = layout;
            }
            sound.push((layout, clip));
        }
    }
    let id = project.new_sequence(name, settings, usize::from(picture.is_some()), sound.len(), None);
    let q = project.sequence_mut(id)?;
    if let Some((track, clip)) = q.video_tracks.first_mut().zip(picture) {
        track.items.push(clip);
    }
    for (track, (layout, clip)) in q.audio_tracks.iter_mut().zip(sound) {
        track.channels = layout;
        track.items.push(clip);
    }
    Some(id)
}
