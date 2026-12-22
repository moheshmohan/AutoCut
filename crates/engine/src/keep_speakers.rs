//! Keep or silence chosen speakers of clips, from who speaks when (`filmcraft_speech::keep`):
//! the other speakers' stretches are faded down by a Keep Speakers effect's keyframed level.
//! Where a kept and a silenced speaker talk at once, a file (`path` and `out`) keeps the kept
//! voice alone when the separation model is installed (`overlaps: "separate"`, the default:
//! SepFormer pulls the stretch apart and the voice closer to the kept speakers' turns stays,
//! [`filmcraft_speech::keep::separate_overlaps`]); otherwise, and in clips, both stay (or both go,
//! `overlaps: "silence"`), and those stretches are reported.
//!
//! | command | does |
//! |---|---|
//! | `audio.keepSpeakers` | job: keep `speakers` (default `"main"`, the one who talks most; or 1-based numbers as the labels say, or names from the media's transcript) in audio clips (`clips`, default the selection; a video clip's linked audio) and lower everyone else's stretches by `depth` dB (−60) with `fade` s ramps (0.04) inside them, as keyframes of a Keep Speakers effect first in each clip's chain; one undo step when the analysis is done (`wait: true` waits). With `path` and `out`: the same on a media file's sound, written to a .wav, where two talk at once the kept voice separated from the other when the separation model is installed (`overlaps`: `separate`, the default; `keep` both; `silence` both); the answer comes when it is written, or with `wait: false` from a job. `analyse: true` only reports |
//! | `audio.removeSpeakers` | the same, silencing `speakers` (required) and keeping the rest |
//!
//! Who speaks when: the media's transcript's speaker labels when it has them (the names the Text
//! panel shows), else speaker embeddings over its speech (ECAPA-TDNN when downloaded and built
//! in, else cepstral statistics); speakers are numbered by their first turn in the analysed range
//! of each media. Clips of one media share one analysis (their range together).

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_media::SharedSource;
use filmcraft_project::{ClipId, ItemId, ParamValue, TrackKind};
use filmcraft_speech::keep::{self, Analysis, OverlapParams};
use filmcraft_speech::speakers::{self, Embedder, Turn};
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, audio_effect_targets, bad, bool_p, str_p, target_clips_p};
use crate::{EngineError, Result, Session};

pub const KEEP: &str = "audio.keepSpeakers";
pub const REMOVE: &str = "audio.removeSpeakers";
/// The effect whose level does the silencing.
pub const EFFECT: &str = "keep_speakers";
/// Longest stretch of one media analysed, seconds.
pub const MAX_SECONDS: f64 = 3600.0;
/// Longest file processed straight (`path`), seconds.
const MAX_FILE_SECONDS: f64 = 30.0 * 60.0;
const FILE_RATE: u32 = 48_000;
const MAX_ITEMS: usize = 32;
const MAX_OUTCOMES: usize = 32;
/// Shortest stretch silenced, seconds.
const MIN_MUTE: f64 = 0.2;
/// Words of one speaker closer than this are one turn, seconds.
const WORD_BRIDGE: f64 = 0.6;
/// How close the quieter separated voice must come to the louder for a stretch to count as both
/// talking (dB; measured, crate README "Keeping speakers through overlaps").
#[cfg(feature = "separation")]
const SEPARATION_WITHIN_DB: f32 = 15.0;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Which speakers.
#[derive(Clone, Debug, PartialEq)]
enum Pick {
    Main,
    Number(usize),
    Name(String),
}

#[derive(Clone, Debug)]
struct Settings {
    picks: Vec<Pick>,
    remove: bool,
    depth: f64,
    fade: f64,
    keep_overlaps: bool,
    /// Separate the overlaps where the model allows (files).
    separate: bool,
    max_speakers: usize,
}

fn settings(cmd: &str, p: &Value) -> Result<Settings> {
    let remove = cmd == REMOVE;
    let one = |v: &Value| -> Result<Pick> {
        match v {
            Value::String(t) if t.eq_ignore_ascii_case("main") => Ok(Pick::Main),
            Value::String(t) if t.trim().parse::<usize>().is_ok_and(|n| (1..=64).contains(&n)) => Ok(Pick::Number(t.trim().parse::<usize>().unwrap_or(1) - 1)),
            Value::String(t) if !t.trim().is_empty() && t.len() <= 256 => Ok(Pick::Name(t.trim().to_string())),
            Value::Number(n) => {
                n.as_u64().filter(|n| (1..=64).contains(n)).map(|n| Pick::Number(n as usize - 1)).ok_or_else(|| bad(cmd, "a speaker number is 1 to 64"))
            }
            _ => Err(bad(cmd, "`speakers` are \"main\", numbers from 1 or names")),
        }
    };
    let picks = match p.get("speakers").or_else(|| p.get("speaker")) {
        None | Some(Value::Null) if remove => return Err(bad(cmd, "say which `speakers` to silence (numbers from 1, names or \"main\")")),
        None | Some(Value::Null) => vec![Pick::Main],
        Some(Value::Array(a)) if a.is_empty() || a.len() > 64 => return Err(bad(cmd, "`speakers` lists 1 to 64 speakers")),
        Some(Value::Array(a)) => a.iter().map(one).collect::<Result<Vec<_>>>()?,
        Some(v) => vec![one(v)?],
    };
    let num = |key: &str, lo: f64, hi: f64, def: f64| -> Result<f64> {
        match p.get(key) {
            None | Some(Value::Null) => Ok(def),
            Some(v) => v.as_f64().filter(|x| x.is_finite() && (lo..=hi).contains(x)).ok_or_else(|| bad(cmd, format!("`{key}` is {lo} to {hi}"))),
        }
    };
    let depth = num("depth", -96.0, 0.0, -60.0)?;
    let fade = num("fade", 0.005, 0.5, 0.04)?;
    let max_speakers = num("maxSpeakers", 1.0, 10.0, 6.0)? as usize;
    let (keep_overlaps, separate) = match str_p(p, "overlaps") {
        None | Some("separate") => (true, true),
        Some("keep") => (true, false),
        Some("silence") => (false, false),
        Some(o) => return Err(bad(cmd, format!("`overlaps` is separate, keep or silence, not {o:?}"))),
    };
    Ok(Settings { picks, remove, depth, fade, keep_overlaps, separate, max_speakers })
}

/// One media's analysis to run: its sound from media time `start`, the transcript's turns.
struct Work {
    item: ItemId,
    name: String,
    src: SharedSource,
    stream: usize,
    start: Tick,
    end: Tick,
    words: Option<(Vec<Turn>, Vec<String>)>,
}

#[derive(Clone)]
struct Found {
    item: ItemId,
    start: Tick,
    end: Tick,
    method: String,
    analysis: Analysis,
    names: Vec<String>,
}

/// Pending and finished jobs.
#[derive(Default)]
pub struct KeepJobs {
    pending: Vec<Pending>,
    /// Jobs on files (`path`), and their answers when done.
    files: Vec<(u64, FileAnswer)>,
    outcomes: BTreeMap<u64, Value>,
}

type FileAnswer = Arc<Mutex<Option<std::result::Result<Value, String>>>>;

impl KeepJobs {
    fn keep(&mut self, job: u64, outcome: Value) {
        self.outcomes.insert(job, outcome);
        if self.outcomes.len() > MAX_OUTCOMES
            && let Some(old) = self.outcomes.keys().min().copied()
        {
            self.outcomes.remove(&old);
        }
    }
}

struct Pending {
    job: u64,
    cmd: &'static str,
    set: Settings,
    clips: Vec<ClipId>,
    analyse_only: bool,
    out: Arc<Mutex<Option<std::result::Result<Vec<Found>, String>>>>,
}

/// The models directory, when the app has one.
fn models() -> Option<std::path::PathBuf> {
    crate::transcript::models_dir()
}

/// Turns and overlaps of mono 16 kHz `audio` (`words`: the transcript's turns, if any).
fn analyse(audio: &[f32], words: Option<&[Turn]>, max_speakers: usize) -> std::result::Result<(Analysis, String), String> {
    let dir = models();
    let silero = dir.as_deref().and_then(filmcraft_speech::vad::load_silero);
    let segs = filmcraft_speech::vad::speech_segments(audio, silero.as_deref(), &filmcraft_speech::silero::SegmentParams::default()).0;
    let (emb, p, name) = embedder(dir.as_deref(), max_speakers);
    let o = OverlapParams::default();
    match words {
        Some(turns) if !turns.is_empty() => {
            let overlaps = keep::overlaps(audio, turns, emb.as_ref(), p.center, &o).map_err(|e| e.to_string())?;
            Ok((Analysis { turns: turns.to_vec(), overlaps, talk: keep::talk_time(turns) }, format!("transcript+{name}")))
        }
        _ => keep::analyse(audio, &segs, emb.as_ref(), &p, &o).map(|a| (a, name.to_string())).map_err(|e| e.to_string()),
    }
}

/// ECAPA-TDNN when it is downloaded and built in, else the cepstral stand-in.
fn embedder(dir: Option<&std::path::Path>, max_speakers: usize) -> (Box<dyn Embedder>, speakers::Params, &'static str) {
    #[cfg(feature = "whisper")]
    if let Some(m) = dir.and_then(filmcraft_speech::ecapa::load_cached) {
        return (Box::new(Ecapa(m)), speakers::Params { max_speakers, ..Default::default() }, "ecapa");
    }
    #[cfg(not(feature = "whisper"))]
    let _ = dir;
    (Box::new(keep::MfccEmbedder), speakers::Params { max_speakers, center: true, threshold: CEPSTRAL_THRESHOLD, ..Default::default() }, "cepstral")
}

/// Cosine similarity above which the cepstral stand-in's clusters are one speaker (centred
/// features; measured on two synthetic voices, crate README "Keeping speakers").
pub const CEPSTRAL_THRESHOLD: f32 = 0.0;

#[cfg(feature = "whisper")]
struct Ecapa(Arc<filmcraft_speech::ecapa::Ecapa>);

#[cfg(feature = "whisper")]
impl Embedder for Ecapa {
    fn embed_many(&self, clips: &[&[f32]]) -> std::result::Result<Vec<Vec<f32>>, filmcraft_speech::SpeechError> {
        self.0.embed_many(clips)
    }
}

/// The speakers to keep of `f` (0-based), and the picks no speaker answered.
fn kept(f: &Found, set: &Settings) -> (Vec<usize>, Vec<String>) {
    let n = f.analysis.talk.len();
    let mut chosen = Vec::new();
    let mut unknown = Vec::new();
    for pick in &set.picks {
        let k = match pick {
            Pick::Main => f.analysis.main(),
            Pick::Number(k) => Some(*k).filter(|k| *k < n),
            Pick::Name(name) => f.names.iter().position(|x| x.eq_ignore_ascii_case(name)).filter(|k| *k < n),
        };
        match k {
            Some(k) if !chosen.contains(&k) => chosen.push(k),
            Some(_) => {}
            None => unknown.push(match pick {
                Pick::Main => "main".to_string(),
                Pick::Number(k) => (k + 1).to_string(),
                Pick::Name(s) => s.clone(),
            }),
        }
    }
    if set.remove { ((0..n).filter(|k| !chosen.contains(k)).collect(), unknown) } else { (chosen, unknown) }
}

/// The gain keyframes of `f` for `set`, at media seconds.
fn keyframes(f: &Found, set: &Settings) -> (Vec<(f64, f64)>, keep::Plan) {
    let (keep_ids, _) = kept(f, set);
    let plan = keep::plan(&f.analysis, &keep_ids, set.keep_overlaps, MIN_MUTE);
    let t0 = f.start.0 as f64 / TICKS_PER_SECOND as f64;
    let len = (f.end - f.start).0 as f64 / TICKS_PER_SECOND as f64;
    let keys = keep::gain_keyframes(&plan.mute, 0.0, len, set.depth, set.fade).into_iter().map(|(t, v)| (t + t0, v)).collect();
    (keys, plan)
}

fn report(f: &Found, set: &Settings) -> Value {
    let (keep_ids, unknown) = kept(f, set);
    let (_, plan) = keyframes(f, set);
    let t0 = f.start.0 as f64 / TICKS_PER_SECOND as f64;
    let r1 = |v: f64| (v * 100.0).round() / 100.0;
    json!({
        "item": f.item.0,
        "method": f.method,
        "speakers": f.analysis.talk.iter().enumerate().map(|(k, s)| json!({
            "speaker": k + 1,
            "name": f.names.get(k).cloned().unwrap_or_else(|| format!("Speaker {}", k + 1)),
            "seconds": r1(*s),
            "kept": keep_ids.contains(&k),
        })).collect::<Vec<_>>(),
        "main": f.analysis.main().map(|k| k + 1),
        "silencedSeconds": r1(plan.muted),
        "overlaps": f.analysis.overlaps.iter().map(|r| {
            let s = |x: usize| r1(t0 + x as f64 / f64::from(filmcraft_speech::SAMPLE_RATE));
            json!({"start": s(r.start), "end": s(r.end)})
        }).collect::<Vec<_>>(),
        "overlapsWithSilenced": plan.mixed.iter().map(|(a, b)| json!({"start": r1(t0 + a), "end": r1(t0 + b)})).collect::<Vec<_>>(),
        "unknown": unknown,
    })
}

fn run(s: &mut Session, p: &Value, cmd: &'static str) -> Result<Value> {
    let set = settings(cmd, p)?;
    if let Some(path) = str_p(p, "path") {
        return file(s, p, cmd, path, set);
    }
    // clips that are named must be readable: an unreadable name never silences the selection
    let named = target_clips_p(s, p, cmd)?;
    let clips = audio_effect_targets(s, &named.unwrap_or_else(|| s.state.selection.clone()));
    if clips.is_empty() {
        return Err(bad(cmd, "select audio clips (or video clips with linked audio), or give `path`"));
    }
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    // one analysis per media item, over its clips' range together
    let mut want: BTreeMap<ItemId, (usize, Tick, Tick)> = BTreeMap::new();
    for t in seq.all_tracks().filter(|t| t.kind == TrackKind::Audio) {
        for it in t.items.iter().filter(|i| clips.contains(&i.id)) {
            let Some((media, _, _)) = s.project.resolve_media(it.item) else { continue };
            let (x, y) = (it.source_time_at(it.start), it.source_time_at((it.end() - Tick(1)).max(it.start)));
            let w = want.entry(media).or_insert((it.audio_stream, x.min(y), x.max(y)));
            w.1 = w.1.min(x.min(y));
            w.2 = w.2.max(x.max(y) + Tick(1));
        }
    }
    let mut work = Vec::new();
    let mut skipped = Vec::new();
    for (item, (stream, a, b)) in want.into_iter().take(MAX_ITEMS) {
        let Some(pi) = s.project.item(item) else { continue };
        let secs = (b - a).0 as f64 / TICKS_PER_SECOND as f64;
        if secs.is_nan() || secs <= 0.0 || secs > MAX_SECONDS {
            skipped.push(json!({"item": item.0, "why": format!("{:.0} minutes: at most {:.0} are analysed at once", secs / 60.0, MAX_SECONDS / 60.0)}));
            continue;
        }
        let Some(src) = s.media.full_res_source(&s.project, item, &*s.services) else {
            skipped.push(json!({"item": item.0, "why": "offline"}));
            continue;
        };
        if !src.info().has_audio() {
            skipped.push(json!({"item": item.0, "why": "no sound"}));
            continue;
        }
        let words = s.project.transcripts.get(&item).filter(|t| t.words.iter().any(|w| w.speaker.is_some())).map(|t| {
            let names = (0..t.speakers.len().min(64)).map(|k| t.speakers.get(k).map(|x| x.name.clone()).unwrap_or_default()).collect();
            (keep::turns_from_words(&t.words, a, b, WORD_BRIDGE), names)
        });
        work.push(Work { item, name: pi.name.clone(), src, stream, start: a, end: b, words });
    }
    if work.is_empty() {
        return Err(bad(cmd, format!("nothing to analyse: {}", skipped.iter().filter_map(|v| v["why"].as_str()).collect::<Vec<_>>().join("; "))));
    }
    let wait = bool_p(p, "wait").unwrap_or(false);
    let analyse_only = bool_p(p, "analyse").unwrap_or(false);
    let label = if set.remove { "Remove Speakers" } else { "Keep Speakers" };
    let job = crate::narration::new_job(s, format!("{label} ({} media)", work.len()));
    let total: u64 = work.iter().map(|w| ((w.end - w.start).0 / TICKS_PER_SECOND).max(1) as u64).sum();
    job.progress.total.store(total, Ordering::Relaxed);
    let out: Arc<Mutex<Option<std::result::Result<Vec<Found>, String>>>> = Arc::default();
    let (prog, res, found_out) = (job.progress.clone(), job.result.clone(), out.clone());
    let max_speakers = set.max_speakers;
    let id = crate::narration::spawn(s, job, wait, "filmcraft-speakers", move || {
        let t0 = web_time::Instant::now();
        let sr = filmcraft_speech::SAMPLE_RATE;
        let mut found = Vec::new();
        let mut failed = None;
        for w in &work {
            if prog.cancel.load(Ordering::Relaxed) {
                failed = Some("stopped".to_string());
                break;
            }
            *lock(&prog.status) = format!("Listening for who speaks in {}", w.name);
            let s0 = w.start.to_units_floor(i64::from(sr));
            let len = usize::try_from(w.end.to_units_floor(i64::from(sr)) - s0).unwrap_or(0);
            // mono 16 kHz, decoded a minute at a time
            let mut audio: Vec<f32> = Vec::new();
            let mut at = 0usize;
            while at < len && failed.is_none() {
                let k = (60 * sr as usize).min(len - at);
                match w.src.audio_stream(w.stream, s0 + at as i64, k, sr) {
                    Ok(b) => {
                        let mut piece = filmcraft_speech::downmix(&b.channels);
                        piece.resize(k, 0.0);
                        audio.extend(piece);
                    }
                    Err(e) => failed = Some(format!("{}: {e}", w.name)),
                }
                at += k;
            }
            if failed.is_some() {
                break;
            }
            match analyse(&audio, w.words.as_ref().map(|x| x.0.as_slice()), max_speakers) {
                Ok((analysis, method)) => found.push(Found {
                    item: w.item,
                    start: Tick::from_units(s0, i64::from(sr)),
                    end: w.end,
                    method,
                    analysis,
                    names: w.words.as_ref().map(|x| x.1.clone()).unwrap_or_default(),
                }),
                Err(e) => {
                    failed = Some(format!("{}: {e}", w.name));
                    break;
                }
            }
            prog.done.fetch_add(((w.end - w.start).0 / TICKS_PER_SECOND).max(1) as u64, Ordering::Relaxed);
        }
        let n = found.len();
        *lock(&found_out) = Some(match &failed {
            Some(e) if found.is_empty() => Err(e.clone()),
            _ => Ok(found),
        });
        let status = match failed {
            Some(e) if n == 0 => Err(e),
            Some(e) => Ok(format!("{n} analysed; then {e}")),
            None => Ok(format!("{n} analysed")),
        };
        crate::narration::finish(&prog, &res, status, t0);
    })?;
    s.keep_speakers.pending.push(Pending { job: id, cmd, set, clips, analyse_only, out });
    if wait {
        poll(s);
        if let Some(o) = s.keep_speakers.outcomes.get(&id).filter(|o| o.get("error").is_some()) {
            return Err(EngineError::Other(format!("{cmd}: {}", o["error"].as_str().unwrap_or("failed"))));
        }
    }
    Ok(json!({"job": id, "skipped": skipped, "outcome": s.keep_speakers.outcomes.get(&id)}))
}

/// Writes finished analyses into the clips (one undo step a job). Called each UI frame, by
/// `jobs.list` and after a `wait: true` run.
pub fn poll(s: &mut Session) {
    let over = |s: &Session, id: u64| s.jobs.iter().find(|j| j.id == id).is_none_or(|j| j.progress.finished.load(Ordering::Relaxed));
    for (job, answer) in std::mem::take(&mut s.keep_speakers.files) {
        // (looked at first: a job that is over has said by then what it will)
        let finished = over(s, job);
        let said = lock(&answer).take();
        match said {
            // the whole answer (`crate::waited`)
            Some(Ok(v)) => s.keep_speakers.keep(job, json!({"answer": v})),
            Some(Err(e)) => s.keep_speakers.keep(job, json!({"error": e})),
            None if finished => s.keep_speakers.keep(job, json!({"error": "stopped: nothing was written"})),
            None => s.keep_speakers.files.push((job, answer)),
        }
    }
    let mut i = 0;
    while i < s.keep_speakers.pending.len() {
        let Some(pj) = s.keep_speakers.pending.get(i) else { break };
        let finished = s.jobs.iter().find(|j| j.id == pj.job).is_none_or(|j| j.progress.finished.load(Ordering::Relaxed));
        if lock(&pj.out).is_none() && !finished {
            i += 1;
            continue;
        }
        let pj = s.keep_speakers.pending.remove(i);
        let outcome = match lock(&pj.out).take() {
            Some(Ok(found)) => {
                let reports: Vec<Value> = found.iter().map(|f| report(f, &pj.set)).collect();
                if pj.analyse_only {
                    json!({"media": reports, "clips": 0})
                } else {
                    let label = if pj.set.remove { "Remove Speakers" } else { "Keep Speakers" };
                    let seq_id = s.state.active_sequence;
                    let keys: Vec<(ItemId, Vec<(f64, f64)>)> = found.iter().map(|f| (f.item, keyframes(f, &pj.set).0)).collect();
                    let project = s.project.clone();
                    let r = s.edit(label, |pr, _| {
                        let Some(seq) = seq_id.and_then(|q| pr.sequence_mut(q)) else { return Ok(0) };
                        let mut n = 0;
                        for t in seq.audio_tracks.iter_mut() {
                            for it in t.items.iter_mut().filter(|c| pj.clips.contains(&c.id)) {
                                let Some(media) = project.resolve_media(it.item).map(|m| m.0) else { continue };
                                let Some((_, k)) = keys.iter().find(|(m, _)| *m == media) else { continue };
                                n += usize::from(apply(it, k));
                            }
                        }
                        Ok(n)
                    });
                    match r {
                        Ok(n) => json!({"media": reports, "clips": n, "command": pj.cmd}),
                        Err(e) => json!({"error": e.to_string()}),
                    }
                }
            }
            Some(Err(e)) => json!({"error": e}),
            None => json!({"error": "stopped: nothing was changed"}),
        };
        s.keep_speakers.keep(pj.job, outcome);
    }
}

/// Keep Speakers on `it` (first among its standard effects) with `keys` (media seconds, dB) as its
/// level's keyframes within the clip's media range (one keyframe either side of it).
fn apply(it: &mut filmcraft_project::TrackItem, keys: &[(f64, f64)]) -> bool {
    if !crate::voice_fx::upsert(it, EFFECT, "level", 0.0) {
        return false;
    }
    let (x, y) = (it.source_time_at(it.start), it.source_time_at((it.end() - Tick(1)).max(it.start)));
    let (a, b) = (x.min(y).0 as f64 / TICKS_PER_SECOND as f64, x.max(y).0 as f64 / TICKS_PER_SECOND as f64);
    let first = keys.iter().rposition(|k| k.0 <= a).unwrap_or(0);
    let last = keys.iter().position(|k| k.0 >= b).unwrap_or(keys.len().saturating_sub(1));
    let Some(par) = it.effect_mut(EFFECT).and_then(|e| e.param_mut("level")) else { return false };
    par.keyframes.clear();
    let mut any_down = false;
    for &(t, v) in keys.iter().skip(first).take(last.saturating_sub(first) + 1) {
        any_down |= v < 0.0;
        par.put_keyframe(Tick::from_seconds_f64(t), ParamValue::Float(v));
    }
    if !any_down {
        // nobody to silence here: a level of 0 dB, no keyframes
        par.keyframes.clear();
        par.value = ParamValue::Float(0.0);
    }
    true
}

/// A media file whose sound is to have speakers kept or silenced, checked and open.
struct FileWork {
    path: String,
    /// The .wav to write; `None` only reports.
    out: Option<String>,
    src: SharedSource,
    channels: usize,
    end: Tick,
    secs: f64,
    set: Settings,
}

fn open_file(p: &Value, cmd: &str, path: &str, set: Settings) -> Result<FileWork> {
    let out = str_p(p, "out");
    let analyse_only = bool_p(p, "analyse").unwrap_or(false);
    if out.is_none() && !analyse_only {
        return Err(bad(cmd, "need `out` (a .wav file to write), or `analyse: true`"));
    }
    if let Some(o) = out
        && !o.to_ascii_lowercase().ends_with(".wav")
    {
        return Err(bad(cmd, "`out` must end in .wav"));
    }
    let src = crate::voice_fx::open_media_for(cmd, path)?;
    let info = src.info().clone();
    let a = info.audio().ok_or_else(|| bad(cmd, format!("{path} has no sound")))?;
    let secs = info.duration.0 as f64 / TICKS_PER_SECOND as f64;
    if secs.is_nan() || secs <= 0.0 || secs > MAX_FILE_SECONDS {
        return Err(bad(cmd, format!("{path}: files of at most {:.0} minutes are processed (split it)", MAX_FILE_SECONDS / 60.0)));
    }
    let channels = (a.channels as usize).clamp(1, 8);
    let out = out.filter(|_| !analyse_only).map(String::from);
    Ok(FileWork { path: path.to_string(), out, src, channels, end: info.duration, secs, set })
}

/// `audio.keepSpeakers` of a file: the answer now, or with `wait: false` from a job, which says
/// it as `speakers` in `jobs.list`.
fn file(s: &mut Session, p: &Value, cmd: &'static str, path: &str, set: Settings) -> Result<Value> {
    let work = open_file(p, cmd, path, set)?;
    if bool_p(p, "wait") != Some(false) {
        return work.run(&mut |_, _| true).map_err(|e| bad(cmd, e));
    }
    let name = std::path::Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
    let label = if work.set.remove { "Remove Speakers" } else { "Keep Speakers" };
    let job = crate::narration::new_job(s, format!("{label} ({name})"));
    job.progress.total.store(FILE_STEPS, Ordering::Relaxed);
    let out = FileAnswer::default();
    let (prog, res, answer) = (job.progress.clone(), job.result.clone(), out.clone());
    let id = crate::narration::spawn(s, job, false, "filmcraft-speakers", move || {
        let t0 = web_time::Instant::now();
        let r = work.run(&mut |step, what| {
            prog.done.store(step, Ordering::Relaxed);
            *lock(&prog.status) = format!("{what} {name}");
            !prog.cancel.load(Ordering::Relaxed)
        });
        let status = r.as_ref().map(|_| format!("{name} done")).map_err(Clone::clone);
        // (before the job reads as finished)
        *lock(&answer) = Some(r);
        crate::narration::finish(&prog, &res, status, t0);
    })?;
    s.keep_speakers.files.push((id, out));
    Ok(json!({"job": id}))
}

/// Steps [`FileWork::run`] tells of.
const FILE_STEPS: u64 = 3;

impl FileWork {
    /// The sound with the speakers kept or silenced, to `out` (.wav, 24-bit): the command's
    /// answer. `go` is told each step (from 0) and what is done to the file, and stops it by
    /// `false`; nothing is written then.
    fn run(&self, go: &mut dyn FnMut(u64, &str) -> bool) -> std::result::Result<Value, String> {
        let Self { path, src, set, .. } = self;
        let mut step = |n: u64, what: &str| if go(n, what) { Ok(()) } else { Err("stopped: nothing was written".to_string()) };
        step(0, "Listening for who speaks in")?;
        let sr = filmcraft_speech::SAMPLE_RATE;
        let len16 = (self.secs * f64::from(sr)).ceil() as usize;
        let mono = src.audio(0, len16, sr).map(|b| filmcraft_speech::downmix(&b.channels)).map_err(|e| format!("{path}: {e}"))?;
        let (analysis, method) = analyse(&mono, None, set.max_speakers)?;
        let f = Found { item: ItemId(0), start: Tick::ZERO, end: self.end, method, analysis, names: Vec::new() };
        let mut rep = report(&f, set);
        if let Some(item) = rep.as_object_mut() {
            item.remove("item");
        }
        let Some(out) = &self.out else { return Ok(json!({"path": path, "media": [rep]})) };
        let (keys, _) = keyframes(&f, set);
        // where a kept and a silenced speaker talk at once: the kept voice alone, when the model is
        // there (the network finds its own overlaps too, so this runs whenever someone is silenced)
        let someone_goes = kept(&f, set).0.len() < f.analysis.talk.len();
        step(1, "Separating the voices in")?;
        let separated = if set.separate && set.keep_overlaps && someone_goes { separate_overlaps(&mono, &f, set) } else { Ok(Vec::new()) };
        let (separated, why) = match separated {
            Ok(v) => (v, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        step(2, "Writing the voices kept of")?;
        let channels = self.channels;
        let frames = (self.secs * f64::from(FILE_RATE)).ceil() as usize;
        let buf = src.audio(0, frames, FILE_RATE).map_err(|e| format!("{path}: {e}"))?;
        let per: Vec<Vec<f32>> = (0..channels)
            .map(|c| {
                let mut x: Vec<f32> = buf.channels.get(c).or(buf.channels.first()).map(|x| x.iter().take(frames).copied().collect()).unwrap_or_default();
                x.resize(frames, 0.0);
                keep::kept_signal(
                    &x,
                    FILE_RATE,
                    &keys,
                    &separated,
                    filmcraft_speech::separate::NETWORK_RATE,
                    filmcraft_speech::separate::Band::Hybrid,
                    set.fade,
                )
            })
            .collect();
        let mut inter = Vec::with_capacity(frames * channels);
        for i in 0..frames {
            for ch in &per {
                inter.push(ch.get(i).copied().filter(|v| v.is_finite()).unwrap_or(0.0));
            }
        }
        if let Some(m) = rep.as_object_mut() {
            let r2 = |v: f64| (v * 100.0).round() / 100.0;
            let sr = f64::from(filmcraft_speech::SAMPLE_RATE);
            m.insert(
                "overlapMethod".into(),
                json!(if !set.keep_overlaps {
                    "silenced"
                } else if !separated.is_empty() {
                    "separated"
                } else {
                    "kept"
                }),
            );
            m.insert(
                "separated".into(),
                json!(
                    separated
                        .iter()
                        .map(|o| json!({"start": r2(o.range.start as f64 / sr), "end": r2(o.range.end as f64 / sr), "margin": r2(f64::from(o.margin))}))
                        .collect::<Vec<_>>()
                ),
            );
            if let Some(w) = why.filter(|_| set.separate) {
                m.insert("separation".into(), json!(w));
            }
        }
        let data = filmcraft_export::write_wav(&inter, channels as u16, FILE_RATE, filmcraft_export::SampleFormat::Int24)?;
        step(FILE_STEPS, "Writing the voices kept of")?;
        filmcraft_format::atomic_write(std::path::Path::new(out), &data).map_err(|e| format!("{out}: {e}"))?;
        Ok(json!({"path": path, "out": out, "bytes": data.len(), "media": [rep]}))
    }
}

/// The overlaps of `f` with silenced speakers pulled apart (SepFormer), the kept speakers' voice
/// first; an error says why not (no model, not built in).
#[cfg(feature = "separation")]
fn separate_overlaps(mono: &[f32], f: &Found, set: &Settings) -> std::result::Result<Vec<keep::SeparatedOverlap>, String> {
    let dir = models().ok_or("no data directory for the models")?;
    let sep = filmcraft_speech::sepformer::load_cached(&dir)
        .ok_or_else(|| format!("the separation model is not installed ({})", crate::separate_voices::DOWNLOAD))?;
    let (keep_ids, _) = kept(f, set);
    let (emb, p, _) = embedder(Some(dir.as_path()), set.max_speakers);
    let _gpu = if sep.on_gpu() { crate::motion_graphics::gpu("keeping speakers through overlaps", std::time::Duration::from_secs(30 * 60))? } else { None };
    // the network finds far more of the overlapped speech than the embeddings (crate README)
    let found = keep::overlaps_by_separation(mono, &*sep, SEPARATION_WITHIN_DB).map_err(|e| e.to_string())?;
    let an = keep::Analysis { overlaps: keep::union_ranges(&f.analysis.overlaps, &found), ..f.analysis.clone() };
    keep::separate_overlaps(mono, &an, &keep_ids, &*sep, emb.as_ref(), p.center).map_err(|e| e.to_string())
}

#[cfg(not(feature = "separation"))]
fn separate_overlaps(_: &[f32], _: &Found, _: &Settings) -> std::result::Result<Vec<keep::SeparatedOverlap>, String> {
    Err("speech separation is not built into this version".into())
}

fn keep_speakers(s: &mut Session, p: &Value) -> Result<Value> {
    run(s, p, KEEP)
}

fn remove_speakers(s: &mut Session, p: &Value) -> Result<Value> {
    run(s, p, REMOVE)
}

/// What a finished job found and did (`speakers` in `jobs.list`).
pub fn outcome_json(s: &Session, job: u64) -> Option<Value> {
    s.keep_speakers.outcomes.get(&job).cloned()
}

pub fn commands() -> Vec<CommandSpec> {
    let params = r#"{"clips":[id]?,"clip":id?,"speakers":"main"|n|str|[…]="main","depth":-96..0=-60,"fade":0.005..0.5=0.04,"overlaps":"separate"|"keep"|"silence"="separate","maxSpeakers":1..10=6,"analyse":bool=false,"wait":bool=false,"path":str?,"out":"….wav"?}"#;
    vec![
        CommandSpec { id: KEEP, label: "Keep Speakers", menu: &[], shortcut: None, params, enabled: always, run: keep_speakers, journal: true },
        CommandSpec { id: REMOVE, label: "Remove Speakers", menu: &[], shortcut: None, params, enabled: always, run: remove_speakers, journal: true },
    ]
}

#[cfg(test)]
#[path = "keep_speakers_tests.rs"]
mod tests;
