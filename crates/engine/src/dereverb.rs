//! Remove Room Echo: weighted prediction error de-reverberation (`filmcraft_audio_dsp::wpe`) of
//! the sound clips play, as a copy their DeReverb (WPE) effect mixes in, and straight on files
//! (`audio.enhanceFile` with `mode: "dereverb"` or `dereverb: true`).
//!
//! | command | does |
//! |---|---|
//! | `audio.dereverb` | job: take the room's echo out of audio clips (`clips`, default the selection; a video clip's linked audio): a copy of the sound of their media over the range they play (2 s either side) is made by WPE and written beside the media (or in `folder`) as a 32-bit float WAV, then each clip gets a DeReverb (WPE) effect mixing it in at `amount` % (100), one undo step when the copy is in (`wait: true` waits for it). A copy that covers the clips already is used as it is. `off: true` takes the effect off the clips (the copy stays with the media) |
//!
//! **An offline process in a live chain.** WPE estimates each room's prediction filters from tens
//! of seconds of sound and iterates over them, so it cannot run block by block as playback pulls
//! sound. The work is done once, as a copy of the media's sound (`Interpretation::dereverbed`,
//! never written over the media), and the clip's DeReverb (WPE) effect decides how much of it the
//! clip hears: the renderer mixes `mix` % of the copy into the clip's own sound at the source,
//! before every other effect (`filmcraft_render::audio::with_copy`), keyframable, per clip. Other
//! clips of the media hear it as it is; removing the effect (or `off: true`) brings the room back;
//! until the copy is made (or when its file is missing) the clip plays its own sound. Essential
//! Sound's Reduce Reverb with the method WPE puts the effect there and starts the copy.
//!
//! The copy covers one audio stream of the media (the clips'); 1–2 channels are processed together
//! (a phone's pair helps WPE), more each alone. At most four hours and 4 GB of WAV a copy; memory
//! stays at a 30-second block's spectrum however long the media is.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_audio_dsp::wpe::{WpeParams, WpeStream};
use filmcraft_media::SharedSource;
use filmcraft_project::{ClipId, Dereverbed, ItemId, ItemKind, TrackKind};
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, audio_effect_targets, bad, bool_p, clips_p, has_seq, str_p};
use crate::{EngineError, Result, Session};

pub const CMD: &str = "audio.dereverb";
/// The effect that mixes the copy in.
pub const EFFECT: &str = filmcraft_render::audio::DEREVERB_WPE;
/// The rate copies are made at (WPE's defaults are measured there).
pub const RATE: u32 = 48_000;
/// Media either side of the clips the copy covers, seconds (room for trims).
pub const HANDLE_SECONDS: i64 = 2;
/// Longest copy, seconds, and the largest WAV data.
pub const MAX_SECONDS: f64 = 4.0 * 3600.0;
const MAX_DATA_BYTES: u64 = 4_000_000_000;
/// Channels processed together at most (more go one by one).
const JOINT_CHANNELS: usize = 2;
const MAX_CHANNELS: usize = 16;
/// Media items one job copies.
const MAX_ITEMS: usize = 64;
const MAX_OUTCOMES: usize = 32;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// WPE as the copies use it (48 kHz).
pub fn params() -> WpeParams {
    WpeParams::for_rate(RATE)
}

/// How copies are made, as stored with them: a copy made otherwise is made again.
pub fn method() -> String {
    let p = params();
    format!("wpe:{}/{}/{}/{}/{}/{}", p.frame, p.hop, p.taps, p.delay, p.iterations, p.context)
}

/// De-reverberate planar audio at `rate` with the defaults: one or two channels together, more
/// each alone. The output is the input's length.
pub fn wpe_planar(audio: &[Vec<f32>], rate: u32) -> std::result::Result<Vec<Vec<f32>>, String> {
    let p = WpeParams::for_rate(rate);
    let groups: Vec<Vec<&[f32]>> =
        if audio.len() <= JOINT_CHANNELS { vec![audio.iter().map(Vec::as_slice).collect()] } else { audio.iter().map(|c| vec![c.as_slice()]).collect() };
    let mut out = Vec::with_capacity(audio.len());
    for g in groups {
        out.extend(filmcraft_audio_dsp::wpe::dereverberate(&g, rate, &p).map_err(|e| e.to_string())?);
    }
    Ok(out)
}

/// Pending and finished jobs.
#[derive(Default)]
pub struct Dereverbs {
    pending: Vec<Pending>,
    outcomes: BTreeMap<u64, Value>,
}

impl Dereverbs {
    /// Media items a running job is making a copy of.
    pub fn busy(&self) -> Vec<ItemId> {
        self.pending.iter().flat_map(|p| p.items.iter().copied()).collect()
    }
}

struct Pending {
    job: u64,
    amount: f64,
    clips: Vec<ClipId>,
    items: Vec<ItemId>,
    out: Arc<Mutex<Option<std::result::Result<Vec<Made>, String>>>>,
}

/// One copy to make.
struct Work {
    item: ItemId,
    name: String,
    src: SharedSource,
    stream: usize,
    channels: usize,
    start: Tick,
    end: Tick,
    out: PathBuf,
}

#[derive(Clone)]
struct Made {
    item: ItemId,
    copy: Dereverbed,
    seconds: f64,
    removed_db: f64,
}

/// A clip's media, the stream it plays and the media times it covers.
struct Span {
    clip: ClipId,
    item: ItemId,
    stream: usize,
    a: Tick,
    b: Tick,
}

fn spans(s: &Session, clips: &[ClipId]) -> Vec<Span> {
    let Some(seq) = s.active_sequence() else { return Vec::new() };
    let mut out = Vec::new();
    for t in seq.all_tracks().filter(|t| t.kind == TrackKind::Audio) {
        for it in t.items.iter().filter(|i| clips.contains(&i.id)) {
            let Some((media, _, _)) = s.project.resolve_media(it.item) else { continue };
            let (x, y) = (it.source_time_at(it.start), it.source_time_at((it.end() - Tick(1)).max(it.start)));
            out.push(Span { clip: it.id, item: media, stream: it.audio_stream, a: x.min(y), b: x.max(y) + Tick(1) });
        }
    }
    out
}

fn amount_p(p: &Value) -> Result<f64> {
    match p.get("amount") {
        None | Some(Value::Null) => Ok(100.0),
        Some(v) => v.as_f64().filter(|a| a.is_finite() && (0.0..=100.0).contains(a)).ok_or_else(|| bad(CMD, "`amount` is a number from 0 to 100")),
    }
}

/// Put DeReverb (WPE) at `mix` on the clips that have none (a non-essential one of theirs is set
/// to `mix`; Essential Sound's own is left to it). Returns how many clips have the effect.
fn attach(seq: &mut filmcraft_project::Sequence, clips: &[ClipId], mix: f64) -> usize {
    let mut n = 0;
    for t in seq.audio_tracks.iter_mut() {
        for it in t.items.iter_mut().filter(|i| clips.contains(&i.id)) {
            if it.effects.iter().any(|e| e.effect == EFFECT && e.essential) {
                n += 1;
                continue;
            }
            n += usize::from(crate::voice_fx::upsert(it, EFFECT, "mix", mix));
        }
    }
    n
}

fn dereverb(s: &mut Session, p: &Value) -> Result<Value> {
    let clips = audio_effect_targets(s, &clips_p(s, p));
    if clips.is_empty() {
        return Err(bad(CMD, "select audio clips (or video clips with linked audio)"));
    }
    if bool_p(p, "off").unwrap_or(false) {
        return off(s, &clips);
    }
    let amount = amount_p(p)?;
    let wait = bool_p(p, "wait").unwrap_or(false);
    let folder = str_p(p, "folder").map(PathBuf::from);
    start(s, &clips, amount, folder, wait)
}

/// Take DeReverb (WPE) off `clips`: their own effects removed, Essential Sound's Reduce Reverb
/// set back to the spectral method where it used WPE; one undo step.
fn off(s: &mut Session, clips: &[ClipId]) -> Result<Value> {
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let n = s.edit("Remove Room Echo Off", |pr, _| {
        let seq = pr.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
        let mut n = 0;
        for it in seq.audio_tracks.iter_mut().flat_map(|t| t.items.iter_mut()).filter(|i| clips.contains(&i.id)) {
            let before = it.effects.len();
            it.effects.retain(|e| e.effect != EFFECT || e.essential);
            let old = it.essential.clone();
            if let Some(es) = it.essential.as_mut().filter(|e| e.repair.reverb_wpe()) {
                es.repair.reverb_method = filmcraft_project::essential::REVERB_METHODS[0].into();
                let mt = it.source_time_at(it.start);
                filmcraft_project::essential::apply(it, old.as_ref(), mt);
            }
            n += usize::from(it.effects.len() != before || it.essential != old);
        }
        Ok(n)
    })?;
    Ok(json!({"off": n}))
}

/// Start making the copies `clips` need (or use the ones there are) and give the clips the effect.
pub(crate) fn start(s: &mut Session, clips: &[ClipId], amount: f64, folder: Option<PathBuf>, wait: bool) -> Result<Value> {
    let spans = spans(s, clips);
    if spans.is_empty() {
        return Err(bad(CMD, "no audio clips of media files in the active sequence"));
    }
    // one copy per media item: the union of its clips' ranges, handles either side
    let handle = Tick(HANDLE_SECONDS * TICKS_PER_SECOND);
    let mut want: BTreeMap<ItemId, (usize, Tick, Tick)> = BTreeMap::new();
    let mut skipped = Vec::new();
    for sp in &spans {
        match want.get_mut(&sp.item) {
            Some(w) if w.0 != sp.stream => skipped.push(json!({"clip": sp.clip.0, "why": "it plays another audio stream of the media than the other clips"})),
            Some(w) => {
                w.1 = w.1.min(sp.a);
                w.2 = w.2.max(sp.b);
            }
            None => {
                want.insert(sp.item, (sp.stream, sp.a, sp.b));
            }
        }
    }
    let busy = s.dereverbs.busy();
    let (mut work, mut ready) = (Vec::new(), Vec::new());
    for (item, (stream, a, b)) in want.into_iter().take(MAX_ITEMS) {
        let Some(pi) = s.project.item(item) else { continue };
        let Some(m) = pi.as_media() else { continue };
        let name = pi.name.clone();
        let end_of_media = if m.info.duration.0 > 0 { m.info.duration } else { b + handle };
        let (mut a, mut b) = ((a - handle).max(Tick::ZERO), (b + handle).min(end_of_media));
        if let Some(d) = &m.interpret.dereverbed
            && d.stream as usize == stream
            && d.method == method()
        {
            if d.covers(a, b) && std::fs::metadata(&d.path).is_ok() {
                ready.push(item);
                continue;
            }
            // a larger copy covering both
            a = a.min(d.start);
            b = b.max(d.start + d.duration);
        }
        if busy.contains(&item) {
            skipped.push(json!({"item": item.0, "why": "a copy of it is being made"}));
            continue;
        }
        let Some(info) = m.info.audio_streams.get(stream).or(m.info.audio_streams.first()) else {
            skipped.push(json!({"item": item.0, "why": "no sound"}));
            continue;
        };
        let channels = (info.channels as usize).clamp(1, MAX_CHANNELS);
        let secs = (b - a).0 as f64 / TICKS_PER_SECOND as f64;
        if secs.is_nan() || secs <= 0.0 {
            skipped.push(json!({"item": item.0, "why": "nothing to copy"}));
            continue;
        }
        let frames = (secs * f64::from(RATE)).ceil() as u64;
        if secs > MAX_SECONDS || frames.saturating_mul(channels as u64 * 4) > MAX_DATA_BYTES {
            skipped
                .push(json!({"item": item.0, "why": format!("{:.0} minutes of {channels} channels is more than one copy holds (4 hours, 4 GB)", secs / 60.0)}));
            continue;
        }
        let filmcraft_project::MediaRef::File { path } = &m.media else {
            skipped.push(json!({"item": item.0, "why": "not a file"}));
            continue;
        };
        let media = Path::new(path);
        let dir = match (&folder, media.parent()) {
            (Some(f), _) => f.clone(),
            (None, Some(d)) if std::fs::metadata(media).is_ok_and(|m| m.is_file()) => d.to_path_buf(),
            _ => {
                skipped.push(json!({"item": item.0, "why": "its file is not on this computer's disk: give `folder` for the copy"}));
                continue;
            }
        };
        let src = s.media.full_res_source(&s.project, item, &*s.services).ok_or_else(|| bad(CMD, format!("{name}: the media does not open")))?;
        let stem = media.file_stem().map_or_else(|| "sound".to_string(), |s| s.to_string_lossy().into_owned());
        let taken: Vec<String> = work.iter().map(|w: &Work| w.out.to_string_lossy().into_owned()).collect();
        let out = crate::proxies::unique_path(&dir, &stem, " (echo removed)", "wav", &taken);
        work.push(Work { item, name, src, stream, channels, start: a, end: b, out });
    }
    let targets: Vec<ClipId> = spans.iter().filter(|sp| ready.contains(&sp.item) || work.iter().any(|w| w.item == sp.item)).map(|sp| sp.clip).collect();
    if !ready.is_empty() && work.is_empty() {
        let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
        let n = s.edit("Remove Room Echo", |pr, _| Ok(attach(pr.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?, &targets, amount)))?;
        return Ok(json!({"job": null, "clips": n, "reused": ready.iter().map(|i| i.0).collect::<Vec<_>>(), "skipped": skipped}));
    }
    if work.is_empty() {
        return Err(bad(CMD, format!("nothing to do: {}", skipped.iter().filter_map(|v| v["why"].as_str()).collect::<Vec<_>>().join("; "))));
    }
    if let Some(dir) = work.iter().filter_map(|w| w.out.parent()).find(|d| std::fs::create_dir_all(d).is_err()) {
        return Err(bad(CMD, format!("{}: cannot write there", dir.display())));
    }
    let planned: Vec<Value> = work
        .iter()
        .map(|w| json!({"item": w.item.0, "path": w.out.to_string_lossy(), "start": w.start.0, "duration": (w.end - w.start).0, "channels": w.channels}))
        .collect();
    let items: Vec<ItemId> = work.iter().map(|w| w.item).collect();
    let job = crate::narration::new_job(s, format!("Remove Room Echo ({} item{})", work.len(), if work.len() == 1 { "" } else { "s" }));
    let frames: u64 = work.iter().map(|w| ((w.end - w.start).0 as f64 / TICKS_PER_SECOND as f64 * f64::from(RATE)) as u64).sum();
    job.progress.total.store(frames.max(1), Ordering::Relaxed);
    let out: Arc<Mutex<Option<std::result::Result<Vec<Made>, String>>>> = Arc::default();
    let (prog, res, made_out) = (job.progress.clone(), job.result.clone(), out.clone());
    let id = crate::narration::spawn(s, job, wait, "filmcraft-dereverb", move || {
        let t0 = web_time::Instant::now();
        let mut made = Vec::new();
        let mut failed = None;
        for w in &work {
            if prog.cancel.load(Ordering::Relaxed) {
                failed = Some("stopped".to_string());
                break;
            }
            *lock(&prog.status) = format!("Removing the room's echo from {}", w.name);
            match make_copy(w, &prog) {
                Ok(m) => made.push(m),
                Err(e) => {
                    failed = Some(format!("{}: {e}", w.name));
                    break;
                }
            }
        }
        let n = made.len();
        *lock(&made_out) = Some(match &failed {
            Some(e) if made.is_empty() => Err(e.clone()),
            _ => Ok(made),
        });
        let status = match failed {
            Some(e) if n == 0 => Err(e),
            Some(e) => Ok(format!("{n} copied; then {e}")),
            None => Ok(format!("{n} without the room's echo")),
        };
        crate::narration::finish(&prog, &res, status, t0);
    })?;
    s.dereverbs.pending.push(Pending { job: id, amount, clips: targets, items, out });
    if wait {
        poll(s);
        if let Some(o) = s.dereverbs.outcomes.get(&id).filter(|o| o.get("error").is_some()) {
            return Err(EngineError::Other(format!("{CMD}: {}", o["error"].as_str().unwrap_or("failed"))));
        }
    }
    Ok(
        json!({"job": id, "items": planned, "reused": ready.iter().map(|i| i.0).collect::<Vec<_>>(), "skipped": skipped, "outcome": s.dereverbs.outcomes.get(&id)}),
    )
}

/// Decode, de-reverberate and write one copy, a piece at a time.
fn make_copy(w: &Work, prog: &filmcraft_export::Progress) -> std::result::Result<Made, String> {
    let t0 = web_time::Instant::now();
    let s0 = w.start.to_units_floor(i64::from(RATE));
    let frames = usize::try_from(w.end.to_units_floor(i64::from(RATE)) - s0).map_err(|_| "an empty range".to_string())?;
    let joint = w.channels <= JOINT_CHANNELS;
    let mut streams: Vec<WpeStream> = Vec::new();
    for _ in 0..if joint { 1 } else { w.channels } {
        streams.push(WpeStream::new(RATE, if joint { w.channels } else { 1 }, params()).map_err(|e| e.to_string())?);
    }
    let part = w.out.with_extension("wav.part");
    let mut file = WavOut::create(&part, w.channels, RATE)?;
    let (mut e_in, mut e_out) = (0.0f64, 0.0f64);
    let piece = RATE as usize * 10;
    let mut at = 0usize;
    let write = |file: &mut WavOut, outs: Vec<Vec<Vec<f32>>>, e_out: &mut f64| -> std::result::Result<(), String> {
        let planar: Vec<Vec<f32>> = outs.into_iter().flatten().collect();
        *e_out += planar.iter().flat_map(|c| c.iter()).map(|v| f64::from(*v).powi(2)).sum::<f64>();
        file.write(&planar)
    };
    let result = (|| {
        while at < frames {
            if prog.cancel.load(Ordering::Relaxed) {
                return Err("stopped".to_string());
            }
            let len = piece.min(frames - at);
            let buf = w.src.audio_stream(w.stream, s0 + at as i64, len, RATE).map_err(|e| e.to_string())?;
            let planar: Vec<Vec<f32>> = (0..w.channels)
                .map(|c| {
                    let mut v: Vec<f32> = buf
                        .channels
                        .get(c)
                        .or(buf.channels.first())
                        .map(|x| x.iter().take(len).map(|s| if s.is_finite() { *s } else { 0.0 }).collect())
                        .unwrap_or_default();
                    v.resize(len, 0.0);
                    v
                })
                .collect();
            e_in += planar.iter().flat_map(|c| c.iter()).map(|v| f64::from(*v).powi(2)).sum::<f64>();
            let outs: Vec<Vec<Vec<f32>>> = if joint {
                let refs: Vec<&[f32]> = planar.iter().map(Vec::as_slice).collect();
                vec![streams[0].push(&refs).map_err(|e| e.to_string())?]
            } else {
                let mut o = Vec::new();
                for (c, st) in planar.iter().zip(streams.iter_mut()) {
                    o.push(st.push(&[c.as_slice()]).map_err(|e| e.to_string())?);
                }
                o
            };
            write(&mut file, outs, &mut e_out)?;
            at += len;
            prog.done.fetch_add(len as u64, Ordering::Relaxed);
        }
        let mut outs = Vec::new();
        for st in std::mem::take(&mut streams) {
            outs.push(st.finish().map_err(|e| e.to_string())?);
        }
        write(&mut file, outs, &mut e_out)?;
        file.finish()
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, &w.out).map_err(|e| format!("{}: {e}", w.out.display()))?;
    let removed_db = if e_out > 0.0 && e_in > 0.0 { 10.0 * (e_in / e_out).log10() } else { 0.0 };
    Ok(Made {
        item: w.item,
        copy: Dereverbed {
            path: w.out.to_string_lossy().into_owned(),
            start: Tick::from_units(s0, i64::from(RATE)),
            duration: Tick::from_units(frames as i64, i64::from(RATE)),
            stream: w.stream as u32,
            method: method(),
        },
        seconds: t0.elapsed().as_secs_f64(),
        removed_db,
    })
}

/// A 32-bit float WAV written as it goes; the sizes go in at the end.
pub(crate) struct WavOut {
    file: std::io::BufWriter<std::fs::File>,
    channels: usize,
    rate: u32,
    frames: u64,
}

impl WavOut {
    pub(crate) fn create(path: &Path, channels: usize, rate: u32) -> std::result::Result<WavOut, String> {
        use std::io::Write;
        let f = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut file = std::io::BufWriter::new(f);
        file.write_all(&wav_header(0, channels, rate)).map_err(|e| e.to_string())?;
        Ok(WavOut { file, channels, rate, frames: 0 })
    }

    pub(crate) fn write(&mut self, planar: &[Vec<f32>]) -> std::result::Result<(), String> {
        use std::io::Write;
        let n = planar.iter().map(Vec::len).min().unwrap_or(0);
        let mut bytes = Vec::with_capacity(n * self.channels * 4);
        for i in 0..n {
            for c in 0..self.channels {
                let v = planar.get(c).and_then(|x| x.get(i)).copied().unwrap_or(0.0);
                bytes.extend_from_slice(&(if v.is_finite() { v } else { 0.0 }).to_le_bytes());
            }
        }
        self.file.write_all(&bytes).map_err(|e| e.to_string())?;
        self.frames += n as u64;
        Ok(())
    }

    pub(crate) fn finish(mut self) -> std::result::Result<(), String> {
        use std::io::{Seek, Write};
        let header = wav_header(self.frames, self.channels, self.rate);
        self.file.flush().map_err(|e| e.to_string())?;
        let f = self.file.get_mut();
        f.seek(std::io::SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        f.write_all(&header).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())
    }
}

/// The 44-byte header of a 32-bit float WAV (WAVE_FORMAT_IEEE_FLOAT) of `frames` frames (sizes
/// saturate at the format's 32 bits; copies are capped below that).
fn wav_header(frames: u64, channels: usize, rate: u32) -> [u8; 44] {
    let block = (channels * 4) as u32;
    let data = u32::try_from(frames.saturating_mul(u64::from(block))).unwrap_or(u32::MAX - 36).min(u32::MAX - 36);
    let mut v = [0u8; 44];
    v[0..4].copy_from_slice(b"RIFF");
    v[4..8].copy_from_slice(&(36 + data).to_le_bytes());
    v[8..16].copy_from_slice(b"WAVEfmt ");
    v[16..20].copy_from_slice(&16u32.to_le_bytes());
    v[20..22].copy_from_slice(&3u16.to_le_bytes());
    v[22..24].copy_from_slice(&(channels as u16).to_le_bytes());
    v[24..28].copy_from_slice(&rate.to_le_bytes());
    v[28..32].copy_from_slice(&rate.saturating_mul(block).to_le_bytes());
    v[32..34].copy_from_slice(&(block as u16).to_le_bytes());
    v[34..36].copy_from_slice(&32u16.to_le_bytes());
    v[36..40].copy_from_slice(b"data");
    v[40..44].copy_from_slice(&data.to_le_bytes());
    v
}

/// Attaches finished copies and gives the clips the effect (one undo step a job). Called each UI
/// frame, by `jobs.list` and after a `wait: true` run.
pub fn poll(s: &mut Session) {
    let mut i = 0;
    while i < s.dereverbs.pending.len() {
        let Some(pj) = s.dereverbs.pending.get(i) else { break };
        let finished = s.jobs.iter().find(|j| j.id == pj.job).is_none_or(|j| j.progress.finished.load(Ordering::Relaxed));
        if lock(&pj.out).is_none() && !finished {
            i += 1;
            continue;
        }
        let pj = s.dereverbs.pending.remove(i);
        let outcome = match lock(&pj.out).take() {
            Some(Ok(made)) if !made.is_empty() => {
                let seq_id = s.state.active_sequence;
                // each copy's record: how it was made from its item (by fingerprint)
                let records: Vec<(ItemId, filmcraft_project::provenance::Provenance)> = made
                    .iter()
                    .map(|m| {
                        let c = &m.copy;
                        let params = json!({"amount": pj.amount, "method": c.method, "stream": c.stream, "start": c.start.0, "duration": c.duration.0});
                        (m.item, crate::provenance::copy_of(s, m.item, "dereverbed", &c.path, crate::provenance::recipe(CMD, params, None, false)))
                    })
                    .collect();
                let r = s.edit("Remove Room Echo", |pr, _| {
                    for m in &made {
                        if let Some(ItemKind::Media(c)) = pr.item_mut(m.item).map(|it| &mut it.kind) {
                            c.interpret.dereverbed = Some(m.copy.clone());
                        }
                    }
                    for (item, rec) in records {
                        crate::provenance::record_in(pr, item, rec);
                    }
                    let n = match seq_id.and_then(|q| pr.sequence_mut(q)) {
                        Some(seq) => attach(seq, &pj.clips, pj.amount),
                        None => 0,
                    };
                    Ok(n)
                });
                match r {
                    Ok(n) => json!({
                        "clips": n,
                        "made": made.iter().map(|m| json!({
                            "item": m.item.0,
                            "path": m.copy.path,
                            "seconds": (m.seconds * 10.0).round() / 10.0,
                            "removedDb": (m.removed_db * 10.0).round() / 10.0,
                        })).collect::<Vec<_>>()
                    }),
                    Err(e) => json!({"error": e.to_string()}),
                }
            }
            Some(Ok(_)) => json!({"made": []}),
            Some(Err(e)) => json!({"error": e}),
            None => json!({"error": "stopped: nothing was changed"}),
        };
        s.dereverbs.outcomes.insert(pj.job, outcome);
        if s.dereverbs.outcomes.len() > MAX_OUTCOMES
            && let Some(old) = s.dereverbs.outcomes.keys().min().copied()
        {
            s.dereverbs.outcomes.remove(&old);
        }
    }
}

/// What a finished job made (`dereverb` in `jobs.list`).
pub fn outcome_json(s: &Session, job: u64) -> Option<Value> {
    s.dereverbs.outcomes.get(&job).cloned()
}

/// After Essential Sound settings change: start the copies the clips now using Reduce Reverb by
/// WPE need (none when they have them or one is being made).
pub(crate) fn follow_essential(s: &mut Session, clips: &[ClipId]) -> Option<u64> {
    let seq = s.active_sequence()?;
    let wants: Vec<ClipId> = seq
        .audio_tracks
        .iter()
        .flat_map(|t| t.items.iter())
        .filter(|it| clips.contains(&it.id))
        .filter(|it| it.essential.as_ref().is_some_and(|e| e.repair.reverb.on && e.repair.reverb_wpe()))
        .map(|it| it.id)
        .collect();
    if wants.is_empty() {
        return None;
    }
    let busy = s.dereverbs.busy();
    let missing: Vec<ClipId> = spans(s, &wants)
        .into_iter()
        .filter(|sp| !busy.contains(&sp.item))
        .filter(|sp| {
            let copy = s.project.item(sp.item).and_then(|i| i.as_media()).and_then(|m| m.interpret.dereverbed.as_ref());
            !copy.is_some_and(|d| d.stream as usize == sp.stream && d.method == method() && d.covers(sp.a, sp.b))
        })
        .map(|sp| sp.clip)
        .collect();
    if missing.is_empty() {
        return None;
    }
    start(s, &missing, 100.0, None, false).ok().and_then(|v| v["job"].as_u64())
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Remove Room Echo",
        menu: &[],
        shortcut: None,
        params: r#"{"clips":[id]?,"clip":id?,"amount":0..100=100,"folder":str?,"wait":bool=false,"off":bool=false}"#,
        enabled: has_seq,
        run: dereverb,
        journal: true,
    }]
}

#[cfg(test)]
#[path = "dereverb_tests.rs"]
mod tests;
