//! Separate Voices: two people talking at once pulled apart, each voice to a file of its own
//! (`filmcraft_speech::sepformer`, SepFormer on candle; `filmcraft_speech::separate`), and the
//! separation model's status and download.
//!
//! | command | does |
//! |---|---|
//! | `audio.separateVoices` | job: the sound of a media file (`path`), or of the clips' media (`clips`, default the selection; a video clip's linked audio), pulled apart into its two voices and written beside the media (or in `folder`) as "<name> (voice 1).wav" and "<name> (voice 2).wav": mono 32-bit float at the media's rate (at most 48 kHz), the media's whole length (at most 30 minutes), never over a file. `dereverb: true` takes the room's echo out first (WPE, as `audio.dereverb`). `band`: how each voice gets the sound above the model's 4 kHz — `hybrid` (default, measured best: the model's own voices below 3.8 kHz, above it the media's own sound shared between them as they share its 2–3.8 kHz), `masks` (every frequency of the media's sound shared that way: the two files add up to the sound) or `upsampled` (the model's voices alone, nothing above 4 kHz). `wait: true` waits |
//! | `audio.separationModelStatus` | whether SepFormer is downloaded and built in, its size, source and licence |
//! | `audio.downloadSeparationModel` | download SepFormer (113 MB, SHA-256 checked; Apache-2.0, trained on Libri2Mix, CC BY 4.0) as a background job, after the user agreed |
//!
//! The model hears 8 kHz and was trained on clean read speech: it pulls two voices apart well
//! when they differ (a man and a woman: about 24 dB better than the mixture on synthetic
//! voices), less when they are alike, and a room's echo hurts it — `dereverb` first in rooms.
//! Which file holds which person is the model's choice and is kept from window to window
//! (16 s windows); the order between two files is not a speaker label.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_media::SharedSource;
use filmcraft_project::{ItemId, TrackKind};
use filmcraft_speech::separate::Band;
use filmcraft_time::TICKS_PER_SECOND;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, audio_effect_targets, bad, bool_p, clips_p, str_p};
use crate::{EngineError, Result, Session};

pub const CMD: &str = "audio.separateVoices";
pub const STATUS: &str = "audio.separationModelStatus";
pub const DOWNLOAD: &str = "audio.downloadSeparationModel";
/// Longest media separated, seconds.
pub const MAX_SECONDS: f64 = 30.0 * 60.0;
/// Highest rate the voices are written at.
const MAX_RATE: u32 = 48_000;
const MAX_ITEMS: usize = 16;
const MAX_OUTCOMES: usize = 32;
/// The full-band voices are made a block at a time (seconds), with a margin either side.
#[cfg(feature = "separation")]
const BLOCK_SECONDS: usize = 30;
#[cfg(feature = "separation")]
const MARGIN_SECONDS: usize = 1;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Finished jobs' outcomes (`jobs.list`), and the jobs whose voices are still to be recorded
/// with their media ([`poll`]).
#[derive(Default)]
pub struct Separations {
    outcomes: Arc<Mutex<BTreeMap<u64, Value>>>,
    unrecorded: Vec<u64>,
}

/// One media's sound to separate.
struct Work {
    item: Option<ItemId>,
    name: String,
    src: SharedSource,
    stream: usize,
    rate: u32,
    seconds: f64,
    out: [PathBuf; 2],
}

fn band_p(p: &Value) -> Result<Band> {
    match str_p(p, "band") {
        None | Some("hybrid") => Ok(Band::Hybrid),
        Some("masks") => Ok(Band::Masks),
        Some("upsampled") => Ok(Band::Upsampled),
        Some(b) => Err(bad(CMD, format!("`band` is hybrid, masks or upsampled, not {b:?}"))),
    }
}

/// The model's catalogue entry.
fn model() -> Option<&'static filmcraft_speech::models::ModelInfo> {
    filmcraft_speech::models::find_any(filmcraft_speech::models::SEPFORMER_MODEL)
}

fn installed() -> bool {
    match (crate::transcript::models_dir(), model()) {
        (Some(d), Some(m)) => filmcraft_speech::models::installed(&d, m),
        _ => false,
    }
}

/// Where the voices of media `path` go: `folder`, else beside it.
fn out_dir(path: &str, folder: Option<&Path>) -> Option<PathBuf> {
    match folder {
        Some(f) => Some(f.to_path_buf()),
        None => {
            let p = Path::new(path);
            std::fs::metadata(p).is_ok_and(|m| m.is_file()).then(|| p.parent().map(Path::to_path_buf)).flatten()
        }
    }
}

fn separate_voices(s: &mut Session, p: &Value) -> Result<Value> {
    let band = band_p(p)?;
    let dereverb = bool_p(p, "dereverb").unwrap_or(false);
    let wait = bool_p(p, "wait").unwrap_or(false);
    let folder = str_p(p, "folder").map(PathBuf::from);
    // (item, name, source, stream, file path)
    let mut want: Vec<(Option<ItemId>, String, SharedSource, usize, String)> = Vec::new();
    let mut skipped = Vec::new();
    if let Some(path) = str_p(p, "path") {
        let src = crate::voice_fx::open_media_for(CMD, path)?;
        let name = Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
        want.push((None, name, src, 0, path.to_string()));
    } else {
        let clips = audio_effect_targets(s, &clips_p(s, p));
        if clips.is_empty() {
            return Err(bad(CMD, "select audio clips (or video clips with linked audio), or give `path`"));
        }
        let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
        let mut items: BTreeMap<ItemId, usize> = BTreeMap::new();
        for t in seq.all_tracks().filter(|t| t.kind == TrackKind::Audio) {
            for it in t.items.iter().filter(|i| clips.contains(&i.id)) {
                if let Some((media, _, _)) = s.project.resolve_media(it.item) {
                    items.entry(media).or_insert(it.audio_stream);
                }
            }
        }
        for (item, stream) in items.into_iter().take(MAX_ITEMS) {
            let Some(pi) = s.project.item(item) else { continue };
            let Some(m) = pi.as_media() else { continue };
            let filmcraft_project::MediaRef::File { path } = &m.media else {
                skipped.push(json!({"item": item.0, "why": "not a file"}));
                continue;
            };
            let Some(src) = s.media.full_res_source(&s.project, item, &*s.services) else {
                skipped.push(json!({"item": item.0, "why": "offline"}));
                continue;
            };
            want.push((Some(item), pi.name.clone(), src, stream, path.clone()));
        }
    }
    let mut work = Vec::new();
    let mut taken: Vec<String> = Vec::new();
    for (item, name, src, stream, path) in want {
        let info = src.info().clone();
        let id = item.map(|i| json!(i.0)).unwrap_or(Value::Null);
        let Some(a) = info.audio_streams.get(stream).or(info.audio_streams.first()) else {
            skipped.push(json!({"item": id, "path": path, "why": "no sound"}));
            continue;
        };
        let seconds = info.duration.0 as f64 / TICKS_PER_SECOND as f64;
        if seconds.is_nan() || seconds <= 0.0 || seconds > MAX_SECONDS {
            skipped.push(
                json!({"item": id, "path": path, "why": format!("{:.0} minutes: at most {:.0} are separated at once", seconds / 60.0, MAX_SECONDS / 60.0)}),
            );
            continue;
        }
        let Some(dir) = out_dir(&path, folder.as_deref()) else {
            skipped.push(json!({"item": id, "path": path, "why": "its file is not on this computer's disk: give `folder` for the voices"}));
            continue;
        };
        let stem = Path::new(&path).file_stem().map_or_else(|| "sound".to_string(), |s| s.to_string_lossy().into_owned());
        let one = crate::proxies::unique_path(&dir, &stem, " (voice 1)", "wav", &taken);
        taken.push(one.to_string_lossy().into_owned());
        let two = crate::proxies::unique_path(&dir, &stem, " (voice 2)", "wav", &taken);
        taken.push(two.to_string_lossy().into_owned());
        let rate = if a.sample_rate == 0 { MAX_RATE } else { a.sample_rate.clamp(filmcraft_speech::separate::NETWORK_RATE, MAX_RATE) };
        work.push(Work { item, name, src, stream, rate, seconds, out: [one, two] });
    }
    if work.is_empty() {
        return Err(bad(CMD, format!("nothing to separate: {}", skipped.iter().filter_map(|v| v["why"].as_str()).collect::<Vec<_>>().join("; "))));
    }
    if !installed() {
        return Err(bad(
            CMD,
            format!(
                "the separation model is not downloaded: run {DOWNLOAD} ({:.0} MB, Apache-2.0) once the user agreed",
                model().map_or(0.0, |m| m.size() as f64 / 1e6)
            ),
        ));
    }
    if !cfg!(feature = "separation") {
        return Err(bad(CMD, "speech separation is not built into this version (feature `separation`)"));
    }
    if let Some(dir) = work.iter().flat_map(|w| w.out.iter()).filter_map(|o| o.parent()).find(|d| std::fs::create_dir_all(d).is_err()) {
        return Err(bad(CMD, format!("{}: cannot write there", dir.display())));
    }
    let planned: Vec<Value> = work
        .iter()
        .map(|w| json!({"item": w.item.map(|i| i.0), "name": w.name, "voices": w.out.iter().map(|o| o.to_string_lossy()).collect::<Vec<_>>(), "seconds": (w.seconds * 10.0).round() / 10.0, "rate": w.rate}))
        .collect();
    let job = crate::narration::new_job(s, format!("Separate Voices ({} media)", work.len()));
    let total: u64 = work.iter().map(|w| (w.seconds * 10.0) as u64).sum();
    job.progress.total.store(total.max(1), Ordering::Relaxed);
    let (prog, res, job_id) = (job.progress.clone(), job.result.clone(), job.id);
    let outcomes = s.separations.outcomes.clone();
    let id = crate::narration::spawn(s, job, wait, "filmcraft-separate", move || {
        let t0 = web_time::Instant::now();
        let mut made = Vec::new();
        let mut failed = None;
        for w in &work {
            if prog.cancel.load(Ordering::Relaxed) {
                failed = Some("stopped".to_string());
                break;
            }
            *lock(&prog.status) = format!("Separating the voices of {}", w.name);
            match run_one(w, dereverb, band, &prog) {
                Ok(v) => made.push(v),
                Err(e) => {
                    failed = Some(format!("{}: {e}", w.name));
                    break;
                }
            }
        }
        let n = made.len();
        let outcome = match &failed {
            Some(e) if made.is_empty() => json!({"error": e}),
            Some(e) => json!({"made": made, "error": e}),
            None => json!({"made": made}),
        };
        let mut o = lock(&outcomes);
        o.insert(job_id, outcome);
        while o.len() > MAX_OUTCOMES {
            let Some(old) = o.keys().next().copied() else { break };
            o.remove(&old);
        }
        drop(o);
        let status = match failed {
            Some(e) if n == 0 => Err(e),
            Some(e) => Ok(format!("{n} separated; then {e}")),
            None => Ok(format!("the voices of {n} separated")),
        };
        crate::narration::finish(&prog, &res, status, t0);
    })?;
    // the voices of clips' media are recorded with that media once they are written
    if planned.iter().any(|w| !w["item"].is_null()) {
        s.separations.unrecorded.push(id);
    }
    if wait {
        poll(s);
    }
    let outcome = lock(&s.separations.outcomes).get(&id).cloned();
    if wait && let Some(e) = outcome.as_ref().and_then(|o| o.get("error")).and_then(Value::as_str) {
        return Err(EngineError::Other(format!("{CMD}: {e}")));
    }
    Ok(json!({"job": id, "media": planned, "skipped": skipped, "outcome": outcome}))
}

/// Records the voices finished jobs wrote with the media they came from: on each media item, a
/// copy per voice (`voice1`, `voice2`) with how it was made (`audio.separateVoices` on the media's
/// file with its band and echo setting, the model's pinned files, the item by fingerprint). One
/// undo step a job. Called each UI frame, by `jobs.list` and after a `wait: true` run.
pub fn poll(s: &mut Session) {
    let mut i = 0;
    while let Some(&job) = s.separations.unrecorded.get(i) {
        let outcome = lock(&s.separations.outcomes).get(&job).cloned();
        let finished = s.jobs.iter().find(|j| j.id == job).is_none_or(|j| j.progress.finished.load(Ordering::Relaxed));
        match outcome {
            Some(o) => {
                s.separations.unrecorded.remove(i);
                record(s, &o);
            }
            // a job that ended without an outcome made nothing
            None if finished => {
                s.separations.unrecorded.remove(i);
            }
            None => i += 1,
        }
    }
}

/// The records of one finished job's voices (see [`poll`]).
fn record(s: &mut Session, outcome: &Value) {
    let weights = model().map(|m| crate::provenance::catalog_pin(m.files.iter().map(|f| (f.name, f.sha256))));
    let mut records: Vec<(ItemId, filmcraft_project::provenance::Provenance)> = Vec::new();
    for m in outcome["made"].as_array().into_iter().flatten().take(MAX_ITEMS) {
        let Some(item) = m["item"].as_u64().map(ItemId) else { continue };
        let Some(filmcraft_project::MediaRef::File { path }) = s.project.item(item).and_then(|it| it.as_media()).map(|c| c.media.clone()) else { continue };
        let voices = m["voices"].as_array().into_iter().flatten().filter_map(Value::as_str).take(2);
        for (k, voice) in voices.enumerate() {
            let params = json!({"path": path, "band": m["band"], "dereverb": m["dereverb"]});
            let mut r = crate::provenance::recipe(CMD, params, None, false);
            r.output = Some(format!("voice {}", k + 1));
            r.model = Some(filmcraft_project::provenance::ModelRef { id: filmcraft_speech::models::SEPFORMER_MODEL.to_string(), weights: weights.clone() });
            records.push((item, crate::provenance::copy_of(s, item, &format!("voice{}", k + 1), voice, r)));
        }
    }
    if records.is_empty() {
        return;
    }
    let r = s.edit("Separate Voices", |pr, _| {
        let mut any = false;
        for (item, rec) in records {
            any |= crate::provenance::record_in(pr, item, rec);
        }
        if any { Ok(()) } else { Err(EngineError::Other("nothing recorded".into())) }
    });
    if r.is_err() {
        log::debug!("{CMD}: the voices' records were not written");
    }
}

/// Decode, separate and write one media's voices.
#[cfg(feature = "separation")]
fn run_one(w: &Work, dereverb: bool, band: Band, prog: &filmcraft_export::Progress) -> std::result::Result<Value, String> {
    use filmcraft_speech::separate::{self, NETWORK_RATE, WindowParams};
    let t0 = web_time::Instant::now();
    let rate = w.rate;
    let frames = (w.seconds * f64::from(rate)).ceil() as usize;
    // mono at the media's rate, a minute at a time
    let mut mix: Vec<f32> = Vec::with_capacity(frames);
    let piece = 60 * rate as usize;
    let mut at = 0usize;
    while at < frames {
        if prog.cancel.load(Ordering::Relaxed) {
            return Err("stopped".into());
        }
        let k = piece.min(frames - at);
        let b = w.src.audio_stream(w.stream, at as i64, k, rate).map_err(|e| e.to_string())?;
        let mut m = filmcraft_speech::downmix(&b.channels);
        m.resize(k, 0.0);
        mix.extend(m.into_iter().map(|v| if v.is_finite() { v } else { 0.0 }));
        at += k;
    }
    if dereverb {
        *lock(&prog.status) = format!("Removing the room's echo from {}", w.name);
        mix = crate::dereverb::wpe_planar(&[mix], rate)?.into_iter().next().ok_or("the room's echo: no output")?;
    }
    let models = crate::transcript::models_dir().ok_or("no data directory for the model")?;
    let net = filmcraft_speech::sepformer::load_cached(&models).ok_or("the separation model is not downloaded or does not load")?;
    let mix8 = filmcraft_audio_dsp::resample::resample_sinc(&mix, rate, NETWORK_RATE);
    let ([v0, v1], st) = {
        let _gpu = if net.on_gpu() { crate::motion_graphics::gpu("separating voices", std::time::Duration::from_secs(30 * 60))? } else { None };
        *lock(&prog.status) = format!("Separating the voices of {}", w.name);
        let base = prog.done.load(Ordering::Relaxed);
        let span = (w.seconds * 10.0) as u64;
        separate::separate(&*net, &mix8, &WindowParams::default(), &mut |f| {
            prog.done.store(base + (f64::from(f) * span as f64 * 0.9) as u64, Ordering::Relaxed);
            !prog.cancel.load(Ordering::Relaxed)
        })
        .map_err(|e| e.to_string())?
    };
    // the full-band voices, a block at a time (block edges fall on whole 8 kHz samples)
    let g = gcd(rate, NETWORK_RATE).max(1);
    let unit = (rate / g) as usize;
    let block = (BLOCK_SECONDS * rate as usize / unit).max(1) * unit;
    let margin = (MARGIN_SECONDS * rate as usize / unit).max(1) * unit;
    let to8 = |i: usize| -> usize { (i as u64 * u64::from(NETWORK_RATE) / u64::from(rate)) as usize };
    let parts = [w.out[0].with_extension("wav.part"), w.out[1].with_extension("wav.part")];
    let mut files = [crate::dereverb::WavOut::create(&parts[0], 1, rate)?, crate::dereverb::WavOut::create(&parts[1], 1, rate)?];
    let result = (|| -> std::result::Result<(), String> {
        let len = mix.len();
        let mut start = 0usize;
        while start < len {
            if prog.cancel.load(Ordering::Relaxed) {
                return Err("stopped".into());
            }
            let (lo, hi) = (start.saturating_sub(margin), (start + block + margin).min(len));
            let (lo8, hi8) = (to8(lo).min(v0.len()), to8(hi).min(v0.len()));
            let span = mix.get(lo..hi).unwrap_or(&[]);
            let e = [v0.get(lo8..hi8).unwrap_or(&[]), v1.get(lo8..hi8).unwrap_or(&[])];
            let [a, b] = separate::full_band(span, rate, e, NETWORK_RATE, band);
            let keep = (start - lo)..((start + block).min(len) - lo);
            for (f, v) in files.iter_mut().zip([a, b]) {
                f.write(&[v.get(keep.clone()).unwrap_or(&[]).to_vec()])?;
            }
            start += block;
        }
        Ok(())
    })();
    let finish = result.and_then(|()| {
        let [f0, f1] = files;
        f0.finish()?;
        f1.finish()
    });
    if let Err(e) = finish {
        for p in &parts {
            let _ = std::fs::remove_file(p);
        }
        return Err(e);
    }
    for (p, o) in parts.iter().zip(&w.out) {
        std::fs::rename(p, o).map_err(|e| format!("{}: {e}", o.display()))?;
    }
    prog.done.fetch_add(((w.seconds * 10.0) as u64) / 10, Ordering::Relaxed);
    Ok(json!({
        "item": w.item.map(|i| i.0),
        "voices": w.out.iter().map(|o| o.to_string_lossy()).collect::<Vec<_>>(),
        "rate": rate,
        "seconds": (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        "gpu": net.on_gpu(),
        "windows": st.windows,
        "swapped": st.swapped,
        "uncertain": st.uncertain,
        "dereverb": dereverb,
        "band": band,
    }))
}

#[cfg(not(feature = "separation"))]
fn run_one(w: &Work, _: bool, _: Band, _: &filmcraft_export::Progress) -> std::result::Result<Value, String> {
    let _ = (&w.src, w.stream, w.rate);
    Err("speech separation is not built into this version".into())
}

#[cfg(feature = "separation")]
fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// What a finished job made (`separate` in `jobs.list`).
pub fn outcome_json(s: &Session, job: u64) -> Option<Value> {
    lock(&s.separations.outcomes).get(&job).cloned()
}

// ------------------------------------------------------------------------------------- the model

fn status(_: &mut Session, _: &Value) -> Result<Value> {
    let m = model().ok_or_else(|| bad(STATUS, "the separation model is not in the catalogue"))?;
    let dir = crate::transcript::models_dir();
    let installed = dir.as_deref().is_some_and(|d| filmcraft_speech::models::installed(d, m));
    let mut v = json!({
        "model": m.id,
        "name": m.name,
        "available": cfg!(feature = "separation"),
        "installed": installed,
        "size": m.size(),
        "missingBytes": dir.as_deref().map_or(m.size(), |d| filmcraft_speech::models::missing_bytes(d, m)),
        "license": m.license,
        "source": m.source,
        "rate": 8000,
        "files": m.files,
    });
    if !installed {
        v["hint"] = json!(format!(
            "run {DOWNLOAD} ({:.0} MB; {}) once the user agreed, for {CMD} and to keep a voice through overlaps in audio.keepSpeakers",
            m.size() as f64 / 1e6,
            m.license
        ));
    }
    Ok(v)
}

/// Download the model in the background.
fn download(s: &mut Session, p: &Value) -> Result<Value> {
    let dir = crate::transcript::models_dir().ok_or_else(|| bad(DOWNLOAD, "no data directory for the model"))?;
    let m = model().ok_or_else(|| bad(DOWNLOAD, "the separation model is not in the catalogue"))?;
    if filmcraft_speech::models::installed(&dir, m) {
        return Ok(json!({"job": null, "installed": true}));
    }
    if !cfg!(feature = "speech-download") {
        return Err(bad(DOWNLOAD, "model downloads are not available in this build (built without the `speech-download` feature)"));
    }
    let wait = bool_p(p, "wait").unwrap_or(false);
    let job = crate::narration::new_job(s, format!("Downloading {}", m.name));
    job.progress.total.store(filmcraft_speech::models::missing_bytes(&dir, m), Ordering::Relaxed);
    let (prog, res) = (job.progress.clone(), job.result.clone());
    let id = crate::narration::spawn(s, job, wait, "filmcraft-separation-download", move || {
        let t0 = web_time::Instant::now();
        let r = fetch(&dir, m, &prog).map(|()| "Speech separation model installed".to_string());
        crate::narration::finish(&prog, &res, r, t0);
    })?;
    if wait && let Some(e) = s.jobs.iter().find(|j| j.id == id).and_then(|j| lock(&j.progress.error).clone()) {
        return Err(EngineError::Other(format!("{DOWNLOAD}: {e}")));
    }
    Ok(json!({"job": id, "installed": false}))
}

#[cfg(feature = "speech-download")]
fn fetch(dir: &Path, m: &filmcraft_speech::models::ModelInfo, prog: &filmcraft_export::Progress) -> std::result::Result<(), String> {
    let mut progress = |done: u64, total: u64, file: &str| {
        prog.done.store(done, Ordering::Relaxed);
        prog.total.store(total, Ordering::Relaxed);
        *lock(&prog.status) = format!("Downloading {file}");
        !prog.cancel.load(Ordering::Relaxed)
    };
    filmcraft_speech::models::download(dir, m, &mut progress).map_err(|e| e.to_string())
}

#[cfg(not(feature = "speech-download"))]
fn fetch(_: &Path, _: &filmcraft_speech::models::ModelInfo, _: &filmcraft_export::Progress) -> std::result::Result<(), String> {
    Err("model downloads are not available in this build".into())
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: CMD,
            label: "Separate Voices",
            menu: &[],
            shortcut: None,
            params: r#"{"clips":[id]?,"clip":id?,"path":str?,"folder":str?,"dereverb":bool=false,"band":"hybrid"|"masks"|"upsampled"="hybrid","wait":bool=false}"#,
            enabled: always,
            run: separate_voices,
            journal: false,
        },
        CommandSpec {
            id: STATUS,
            label: "Speech Separation Model Status",
            menu: &[],
            shortcut: None,
            params: "{}",
            enabled: always,
            run: status,
            journal: false,
        },
        CommandSpec {
            id: DOWNLOAD,
            label: "Download Speech Separation Model",
            menu: &[],
            shortcut: None,
            params: r#"{"wait":bool?}"#,
            enabled: always,
            run: download,
            journal: false,
        },
    ]
}

#[cfg(test)]
#[path = "separate_voices_tests.rs"]
mod tests;
