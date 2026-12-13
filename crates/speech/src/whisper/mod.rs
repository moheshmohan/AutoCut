//! Whisper speech recognition in pure Rust (candle, CPU).
//!
//! Transcription follows the procedure described with the model (sequential 30-second windows):
//!
//! 1. The whole clip's log-mel spectrogram is computed once ([`crate::mel`]), padded with 30 s of
//!    silence. A window of 3000 frames starting at `seek` is encoded.
//! 2. **Language**: unless given, the first window's decoder logits after `<|startoftranscript|>`
//!    are compared over the language tokens and the most likely language is used.
//! 3. **Decoding** is greedy with timestamp tokens: the first token must be a timestamp (≤ 1 s),
//!    timestamps come in pairs and never go backwards, timestamps win whenever their summed
//!    probability beats the best text token, and special tokens are suppressed. Windows whose
//!    `<|nospeech|>` probability exceeds 0.6 while the text is improbable are skipped. A loop
//!    guard stops a window that keeps repeating itself.
//! 4. `seek` advances to the last complete timestamp pair (or the whole window).
//! 5. **Word timestamps**: the window's text tokens are run once more through the decoder
//!    (`<|notimestamps|>` prompt) and the cross-attention logits of the model's alignment heads
//!    (`generation_config.json`; default: every head of the second half of the decoder) are
//!    softmaxed over the window's audio frames, standardised per token, median-filtered (width 7)
//!    and averaged; dynamic time warping through the negated matrix gives each token's start frame
//!    (20 ms resolution). Tokens are grouped into words at spaces, punctuation joins its word.
//!
//! 6. Word bounds are tightened past silent frames ([`crate::vad`]), so pauses stay pauses.
//!
//! Optional speaker labelling runs afterwards ([`crate::diarize`]).

mod align;
mod model;
pub mod tokenizer;

use std::path::Path;
use std::sync::Mutex;

use candle_core::Tensor;
use filmcraft_project::{Transcript, Word};

use crate::{Options, ProgressFn, SpeechError, Transcriber, sample_tick};
use model::{Config, Model};
use tokenizer::Tokenizer;

/// Mel frames per window (30 s).
const N_FRAMES: usize = 3000;
/// Mel frames per timestamp step (0.02 s).
const FRAMES_PER_TS: usize = 2;
const SAMPLES_PER_FRAME: usize = crate::mel::HOP;
const SAMPLE_RATE_USIZE: usize = crate::SAMPLE_RATE as usize;
const MAX_TOKENS: usize = 224;
/// More than the total alignment heads in any published Whisper architecture.
const MAX_ALIGNMENT_HEADS: usize = 4_096;

fn merr(e: candle_core::Error) -> SpeechError {
    SpeechError::Model(e.to_string())
}

pub struct Whisper {
    id: String,
    model: Mutex<Model>,
    tok: Tokenizer,
    alignment_heads: Vec<(usize, usize)>,
    suppress: Vec<u32>,
    begin_suppress: Vec<u32>,
}

impl Whisper {
    /// Load a model directory (`config.json`, `generation_config.json`, `tokenizer.json`,
    /// `model.safetensors`).
    pub fn load(dir: &Path, id: &str) -> Result<Self, SpeechError> {
        Self::load_on(dir, id, false)
    }

    /// [`Whisper::load`], on the GPU when `gpu` and this machine has one (Metal on macOS;
    /// `FILMCRAFT_SPEECH_CPU` keeps it on the CPU), else on the CPU. A PyTorch checkpoint
    /// (`pytorch_model.bin`) is read with candle's restricted pickle reader (tensors only, no
    /// code runs) when there is no `model.safetensors`.
    pub fn load_on(dir: &Path, id: &str, gpu: bool) -> Result<Self, SpeechError> {
        let read = |n: &str| std::fs::read(dir.join(n)).map_err(|e| SpeechError::Model(format!("{}: {e}", dir.join(n).display())));
        let cfg: Config = serde_json::from_slice(&read("config.json")?).map_err(|e| SpeechError::Model(format!("config.json: {e}")))?;
        let gen_cfg: serde_json::Value = serde_json::from_slice(&read("generation_config.json")?).unwrap_or_default();
        let tok = Tokenizer::from_json(&String::from_utf8_lossy(&read("tokenizer.json")?))?;
        let alignment_heads = alignment_heads(&cfg, &gen_cfg)?;
        let mut suppress: Vec<u32> =
            gen_cfg["suppress_tokens"].as_array().map(|a| a.iter().filter_map(|x| x.as_u64().map(|v| v as u32)).collect()).unwrap_or_default();
        suppress.extend(tok.non_text_specials());
        suppress.sort_unstable();
        suppress.dedup();
        let begin_suppress = gen_cfg["begin_suppress_tokens"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_u64().map(|v| v as u32)).collect())
            .unwrap_or_else(|| vec![220, tok.eot]);
        if cfg.vocab_size <= tok.timestamp_begin as usize {
            return Err(SpeechError::Model(format!(
                "tokenizer.json does not fit the model ({} tokens, timestamps from {})",
                cfg.vocab_size, tok.timestamp_begin
            )));
        }
        let model = if dir.join("model.safetensors").is_file() {
            Model::load(cfg, read("model.safetensors")?, device(gpu))
        } else {
            Model::load_pth(cfg, &dir.join("pytorch_model.bin"), device(gpu))
        }
        .map_err(merr)?;
        Ok(Self { id: id.to_string(), model: Mutex::new(model), tok, alignment_heads, suppress, begin_suppress })
    }

    pub fn languages(&self) -> Vec<String> {
        self.tok.languages.iter().map(|l| l.0.clone()).collect()
    }

    fn window(mel: &[f32], n_mels: usize, frames: usize, seek: usize) -> Vec<f32> {
        let mut w = vec![0f32; n_mels * N_FRAMES];
        for m in 0..n_mels {
            let end = (seek + N_FRAMES).min(frames);
            if seek < end {
                w[m * N_FRAMES..m * N_FRAMES + end - seek].copy_from_slice(&mel[m * frames + seek..m * frames + end]);
            }
        }
        w
    }

    fn detect_language(&self, m: &mut Model, xa: &Tensor) -> Result<String, SpeechError> {
        m.decoder.reset();
        let (logits, _) = m.decoder.forward(&[self.tok.sot], xa, false, None).map_err(merr)?;
        let l = Model::last_logits(&logits).map_err(merr)?;
        let best = self.tok.languages.iter().max_by(|a, b| l[a.1 as usize].total_cmp(&l[b.1 as usize])).map(|x| x.0.clone());
        Ok(best.unwrap_or_else(|| "en".into()))
    }

    /// Apply the timestamp rules and suppression to `logits` for the next token after `seq`
    /// (sampled tokens of this window, prompt excluded).
    fn constrain(&self, logits: &mut [f32], seq: &[u32], max_ts: Option<u32>) {
        let tb = self.tok.timestamp_begin as usize;
        let ninf = f32::NEG_INFINITY;
        for &s in &self.suppress {
            if let Some(v) = logits.get_mut(s as usize) {
                *v = ninf;
            }
        }
        if seq.is_empty() {
            for &s in &self.begin_suppress {
                if let Some(v) = logits.get_mut(s as usize) {
                    *v = ninf;
                }
            }
        }
        let last_ts = seq.last().is_some_and(|&t| self.tok.is_timestamp(t));
        let penult_ts = seq.len() < 2 || self.tok.is_timestamp(seq[seq.len() - 2]);
        if last_ts {
            if penult_ts {
                logits[tb..].iter_mut().for_each(|v| *v = ninf);
            } else {
                logits[..self.tok.eot as usize].iter_mut().for_each(|v| *v = ninf);
            }
        }
        if let Some(&last) = seq.iter().rev().find(|&&t| self.tok.is_timestamp(t)) {
            let lim = (if last_ts && !penult_ts { last } else { last + 1 } as usize).min(logits.len());
            logits[tb..lim].iter_mut().for_each(|v| *v = ninf);
        }
        if seq.is_empty() {
            logits[..tb].iter_mut().for_each(|v| *v = ninf);
            if let Some(m) = max_ts {
                let cut = (tb + m as usize + 1).min(logits.len());
                logits[cut..].iter_mut().for_each(|v| *v = ninf);
            }
        }
        // timestamps win when their total probability beats every text token
        let max = logits.iter().copied().fold(ninf, f32::max);
        if max.is_finite() {
            let lse = |s: &[f32]| -> f32 {
                let m = s.iter().copied().fold(ninf, f32::max);
                if !m.is_finite() {
                    return ninf;
                }
                m + s.iter().map(|v| (v - m).exp()).sum::<f32>().ln()
            };
            let ts = lse(&logits[tb..]);
            let best_text = logits[..tb].iter().copied().fold(ninf, f32::max);
            if ts > best_text {
                logits[..tb].iter_mut().for_each(|v| *v = ninf);
            }
        }
    }

    /// Greedy decode of one window. Returns sampled tokens (no prompt, no end-of-text), each
    /// token's probability (before the timestamp rules), the mean log-probability and the
    /// no-speech probability.
    fn decode_window(&self, m: &mut Model, xa: &Tensor, prompt: &[u32]) -> Result<(Vec<u32>, Vec<f32>, f32, f32), SpeechError> {
        m.decoder.reset();
        let mut seq: Vec<u32> = Vec::new();
        let mut probs: Vec<f32> = Vec::new();
        let (logits, _) = m.decoder.forward(prompt, xa, true, None).map_err(merr)?;
        // no-speech probability from the start-of-transcript position
        let first = logits.get(0).and_then(|l| l.get(0)).and_then(|l| l.to_vec1::<f32>()).map_err(merr)?;
        let no_speech = self.tok.no_speech.map(|ns| softmax_at(&first, ns as usize)).unwrap_or(0.0);
        let mut cur = Model::last_logits(&logits).map_err(merr)?;
        let mut sum_lp = 0f32;
        for _ in 0..MAX_TOKENS.min(m.cfg.max_target_positions / 2) {
            let lp = log_softmax(&cur);
            self.constrain(&mut cur, &seq, Some(50));
            let next = argmax(&cur);
            let lpn = lp.get(next as usize).copied().unwrap_or(f32::NEG_INFINITY);
            sum_lp += lpn;
            if next == self.tok.eot {
                break;
            }
            seq.push(next);
            probs.push(lpn.exp());
            if repeating(&seq, self.tok.timestamp_begin) {
                break;
            }
            let (logits, _) = m.decoder.forward(&[next], xa, true, None).map_err(merr)?;
            cur = Model::last_logits(&logits).map_err(merr)?;
        }
        let avg = sum_lp / (seq.len() + 1) as f32;
        Ok((seq, probs, avg, no_speech))
    }

    /// Greedy decode of one window as plain text (`<|notimestamps|>`): text tokens only, up to
    /// what the decoder's context holds after the prompt.
    fn decode_text(&self, m: &mut Model, xa: &Tensor, prompt: &[u32]) -> Result<Vec<u32>, SpeechError> {
        Ok(self.decode_text_probs(m, xa, prompt)?.0)
    }

    /// [`Whisper::decode_text`] with each token's probability (before suppression).
    fn decode_text_probs(&self, m: &mut Model, xa: &Tensor, prompt: &[u32]) -> Result<(Vec<u32>, Vec<f32>), SpeechError> {
        m.decoder.reset();
        let mut seq: Vec<u32> = Vec::new();
        let mut probs: Vec<f32> = Vec::new();
        let (logits, _) = m.decoder.forward(prompt, xa, true, None).map_err(merr)?;
        let mut cur = Model::last_logits(&logits).map_err(merr)?;
        let room = m.cfg.max_target_positions.saturating_sub(prompt.len() + 1);
        for _ in 0..room {
            let raw = cur.clone();
            for &s in &self.suppress {
                if let Some(v) = cur.get_mut(s as usize) {
                    *v = f32::NEG_INFINITY;
                }
            }
            // no timestamps, and something before the end
            if let Some(ts) = cur.get_mut(self.tok.timestamp_begin as usize..) {
                ts.iter_mut().for_each(|v| *v = f32::NEG_INFINITY);
            }
            if seq.is_empty() {
                for &s in &self.begin_suppress {
                    if let Some(v) = cur.get_mut(s as usize) {
                        *v = f32::NEG_INFINITY;
                    }
                }
            }
            let next = argmax(&cur);
            if next == self.tok.eot || !cur.get(next as usize).is_some_and(|v| v.is_finite()) {
                break;
            }
            seq.push(next);
            probs.push(softmax_at(&raw, next as usize));
            if repeating(&seq, self.tok.timestamp_begin) {
                break;
            }
            let (logits, _) = m.decoder.forward(&[next], xa, true, None).map_err(merr)?;
            cur = Model::last_logits(&logits).map_err(merr)?;
        }
        Ok((seq, probs))
    }
}

/// The device a model runs on: the GPU when asked and there is one, else the CPU.
pub(crate) fn device(gpu: bool) -> candle_core::Device {
    #[cfg(target_os = "macos")]
    {
        if gpu
            && std::env::var_os("FILMCRAFT_SPEECH_CPU").is_none()
            && let Ok(d) = candle_core::Device::new_metal(0)
        {
            return d;
        }
    }
    let _ = gpu;
    candle_core::Device::Cpu
}

fn alignment_heads(cfg: &Config, generation: &serde_json::Value) -> Result<Vec<(usize, usize)>, SpeechError> {
    let bad = |message: &str| SpeechError::Model(format!("generation_config.json: {message}"));
    if let Some(values) = generation["alignment_heads"].as_array().filter(|values| !values.is_empty()) {
        if values.len() > MAX_ALIGNMENT_HEADS {
            return Err(bad("too many alignment heads"));
        }
        return values
            .iter()
            .map(|pair| {
                let layer =
                    pair.get(0).and_then(serde_json::Value::as_u64).and_then(|v| usize::try_from(v).ok()).ok_or_else(|| bad("invalid alignment head"))?;
                let head =
                    pair.get(1).and_then(serde_json::Value::as_u64).and_then(|v| usize::try_from(v).ok()).ok_or_else(|| bad("invalid alignment head"))?;
                if layer >= cfg.decoder_layers || head >= cfg.decoder_attention_heads {
                    return Err(bad("alignment head is outside the decoder architecture"));
                }
                Ok((layer, head))
            })
            .collect();
    }
    let first_layer = cfg.decoder_layers / 2;
    let count = cfg.decoder_layers.saturating_sub(first_layer).checked_mul(cfg.decoder_attention_heads).ok_or_else(|| bad("alignment-head count overflow"))?;
    if count > MAX_ALIGNMENT_HEADS {
        return Err(bad("alignment-head fallback is too large"));
    }
    Ok((first_layer..cfg.decoder_layers).flat_map(|layer| (0..cfg.decoder_attention_heads).map(move |head| (layer, head))).collect())
}

fn softmax_at(x: &[f32], i: usize) -> f32 {
    let m = x.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let s: f32 = x.iter().map(|v| (v - m).exp()).sum();
    x.get(i).map(|v| (v - m).exp() / s).unwrap_or(0.0)
}

fn log_softmax(x: &[f32]) -> Vec<f32> {
    let m = x.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let lse = m + x.iter().map(|v| (v - m).exp()).sum::<f32>().ln();
    x.iter().map(|v| v - lse).collect()
}

fn argmax(x: &[f32]) -> u32 {
    let mut best = 0;
    for (i, v) in x.iter().enumerate() {
        if *v > x[best] {
            best = i;
        }
    }
    best as u32
}

/// The tail of `seq` (text tokens) repeats a short pattern many times: a decoding loop.
fn repeating(seq: &[u32], tb: u32) -> bool {
    let text: Vec<u32> = seq.iter().copied().filter(|&t| t < tb).collect();
    for n in 1..=8 {
        let reps = if n == 1 { 12 } else { 5 };
        if text.len() < n * reps {
            continue;
        }
        let tail = &text[text.len() - n * reps..];
        if (1..reps).all(|r| tail[r * n..(r + 1) * n] == tail[..n]) {
            return true;
        }
    }
    false
}

impl Transcriber for Whisper {
    fn id(&self) -> String {
        self.id.clone()
    }

    fn transcribe(&self, audio: &[f32], opts: &Options, progress: ProgressFn) -> Result<Transcript, SpeechError> {
        let mut m = self.model.lock().unwrap_or_else(|e| e.into_inner());
        let n_mels = m.cfg.num_mel_bins;
        let content_frames = audio.len() / SAMPLES_PER_FRAME;
        // the recording plus 30 s of silence, then its spectrogram: gigabytes for a long recording,
        // so a shortage is an error for this transcription, never an abort of the editor
        let pad = N_FRAMES * SAMPLES_PER_FRAME;
        let mut padded = Vec::new();
        padded
            .try_reserve_exact(audio.len().saturating_add(pad))
            .map_err(|e| SpeechError::Model(format!("not enough memory to analyse {} min of audio: {e}", audio.len() / SAMPLE_RATE_USIZE / 60)))?;
        padded.extend_from_slice(audio);
        padded.extend(std::iter::repeat_n(0.0, pad));
        if !progress(0.0, "Analysing audio") {
            return Err(SpeechError::Cancelled);
        }
        let trace = std::env::var_os("FILMCRAFT_SPEECH_TRACE").is_some();
        let clock = std::time::Instant::now();
        let (frames, mel) = crate::mel::log_mel(&padded, n_mels).map_err(SpeechError::Model)?;
        drop(padded);
        if trace {
            eprintln!("mel {:.3}s", clock.elapsed().as_secs_f64());
        }
        let mut language = opts.language.clone().filter(|l| !l.is_empty() && l != "auto");
        if language.as_deref().is_some_and(|l| self.tok.multilingual() && self.tok.language_token(l).is_none()) {
            return Err(SpeechError::Model(format!("the model does not know the language `{}`", language.unwrap_or_default())));
        }
        let mut words: Vec<Word> = Vec::new();
        let mut seek = 0usize;
        while seek < content_frames {
            let frac = seek as f32 / content_frames.max(1) as f32;
            if !progress(frac * 0.95, &format!("Transcribing {:.0}%", frac * 100.0)) {
                return Err(SpeechError::Cancelled);
            }
            let seg_frames = N_FRAMES.min(content_frames - seek);
            let win = Self::window(&mel, n_mels, frames, seek);
            let x = Tensor::from_vec(win, (1, n_mels, N_FRAMES), &m.device).map_err(merr)?;
            let xa = m.encoder.forward(&x).map_err(merr)?;
            if trace {
                eprintln!("encode {:.3}s", clock.elapsed().as_secs_f64());
            }
            let mut prompt = vec![self.tok.sot];
            if self.tok.multilingual() {
                if language.is_none() {
                    language = Some(self.detect_language(&mut m, &xa)?);
                }
                let lang = language.as_deref().unwrap_or("en");
                prompt.push(self.tok.language_token(lang).unwrap_or(self.tok.sot + 1));
                prompt.push(self.tok.transcribe);
            }
            let (toks, probs, avg_lp, no_speech) = self.decode_window(&mut m, &xa, &prompt)?;
            if trace {
                eprintln!("decode {} tokens {:.3}s", toks.len(), clock.elapsed().as_secs_f64());
            }
            let skip = no_speech > 0.6 && avg_lp < -1.0;
            // where the next window starts
            let is_ts: Vec<bool> = toks.iter().map(|&t| self.tok.is_timestamp(t)).collect();
            let single_ending = is_ts.len() >= 2 && !is_ts[is_ts.len() - 2] && is_ts[is_ts.len() - 1];
            let last_pair = (1..is_ts.len()).rev().find(|&i| is_ts[i] && is_ts[i - 1]);
            let advance = match last_pair {
                Some(i) if !single_ending => ((toks[i - 1] - self.tok.timestamp_begin) as usize * FRAMES_PER_TS).clamp(1, seg_frames),
                _ => seg_frames,
            };
            let text: Vec<u32> = toks.iter().copied().filter(|&t| t < self.tok.eot).collect();
            if !skip && !text.is_empty() {
                // the text up to the last complete segment (what `advance` covers)
                let upto = match last_pair {
                    Some(i) if !single_ending => i,
                    _ => toks.len(),
                };
                let kept: Vec<(u32, f32)> = toks
                    .iter()
                    .zip(probs.iter().copied().chain(std::iter::repeat(1.0)))
                    .take(upto)
                    .map(|(t, p)| (*t, p))
                    .filter(|(t, _)| *t < self.tok.eot)
                    .collect();
                let text: Vec<u32> = kept.iter().map(|k| k.0).collect();
                let mut aprompt = prompt.clone();
                aprompt.push(self.tok.no_timestamps);
                let times = align::align(&mut m, &xa, &aprompt, &text, self.tok.eot, &self.alignment_heads, seg_frames).map_err(merr)?;
                let offset = seek * SAMPLES_PER_FRAME;
                let limit = (seek + advance) * SAMPLES_PER_FRAME;
                for (wtext, r) in tokenizer::group_words(&self.tok, &text) {
                    let (Some(first), Some(last)) = (times.get(r.start), r.end.checked_sub(1).and_then(|i| times.get(i))) else { continue };
                    let (s, e) = (first.0, last.1);
                    let a = (offset + s * SAMPLES_PER_FRAME).min(limit);
                    let b = (offset + e * SAMPLES_PER_FRAME).min(limit).max(a);
                    // the word's confidence: the geometric mean of its tokens' probabilities
                    let lps: Vec<f32> = kept.get(r.clone()).unwrap_or(&[]).iter().map(|k| k.1.max(1e-6).ln()).collect();
                    let conf = if lps.is_empty() { 1.0 } else { (lps.iter().sum::<f32>() / lps.len() as f32).exp() };
                    let mut w = Word::new(wtext, sample_tick(a as i64), sample_tick(b as i64));
                    w.confidence = if conf.is_finite() { conf.clamp(0.0, 1.0) } else { 0.0 };
                    words.push(w);
                }
            }
            if trace {
                eprintln!("align {:.3}s", clock.elapsed().as_secs_f64());
            }
            seek += advance;
        }
        let mut t = Transcript { language: language.unwrap_or_else(|| "en".into()), source: self.id.clone(), speakers: Vec::new(), words };
        t.normalize();
        crate::vad::tighten_words(audio, &mut t.words);
        if opts.diarize && !t.words.is_empty() {
            if !progress(0.96, "Labelling speakers") {
                return Err(SpeechError::Cancelled);
            }
            let p = crate::diarize::Params { max_speakers: opts.max_speakers, ..Default::default() };
            crate::diarize::diarize(audio, &mut t, &p);
        }
        progress(1.0, "Done");
        Ok(t)
    }

    /// Speech chunk by chunk (each at most 30 s, from voice activity): every chunk decoded
    /// without timestamps, as [`Transcriber::hear`] does (models fine-tuned without timestamps,
    /// such as the Malayalam ones, read best this way, and nothing is decoded in silence), its
    /// words timed by cross-attention alignment over the chunk.
    fn transcribe_chunks(&self, audio: &[f32], chunks: &[std::ops::Range<usize>], opts: &Options, progress: ProgressFn) -> Result<Transcript, SpeechError> {
        let mut m = self.model.lock().unwrap_or_else(|e| e.into_inner());
        let n_mels = m.cfg.num_mel_bins;
        let window = N_FRAMES * SAMPLES_PER_FRAME;
        let mut language = opts.language.clone().filter(|l| !l.is_empty() && l != "auto");
        if language.as_deref().is_some_and(|l| self.tok.multilingual() && self.tok.language_token(l).is_none()) {
            return Err(SpeechError::Model(format!("the model does not know the language `{}`", language.unwrap_or_default())));
        }
        let total: usize = chunks.iter().map(|c| c.len()).sum::<usize>().max(1);
        let mut done = 0usize;
        let mut words: Vec<Word> = Vec::new();
        for c in chunks {
            let frac = done as f32 / total as f32;
            if !progress(frac * 0.95, &format!("Transcribing {:.0}%", frac * 100.0)) {
                return Err(SpeechError::Cancelled);
            }
            done += c.len();
            let a = c.start.min(audio.len());
            let b = c.end.min(audio.len()).min(a + window);
            if b <= a {
                continue;
            }
            let mut padded = audio[a..b].to_vec();
            padded.resize(window, 0.0);
            let (frames, mel) = crate::mel::log_mel(&padded, n_mels).map_err(SpeechError::Model)?;
            let win = Self::window(&mel, n_mels, frames, 0);
            let x = Tensor::from_vec(win, (1, n_mels, N_FRAMES), &m.device).map_err(merr)?;
            let xa = m.encoder.forward(&x).map_err(merr)?;
            let mut prompt = vec![self.tok.sot];
            if self.tok.multilingual() {
                if language.is_none() {
                    language = Some(self.detect_language(&mut m, &xa)?);
                }
                let lang = language.as_deref().unwrap_or("en");
                prompt.push(self.tok.language_token(lang).unwrap_or(self.tok.sot + 1));
                prompt.push(self.tok.transcribe);
            }
            prompt.push(self.tok.no_timestamps);
            let (toks, probs) = self.decode_text_probs(&mut m, &xa, &prompt)?;
            let kept: Vec<(u32, f32)> = toks.iter().copied().zip(probs).filter(|(t, _)| *t < self.tok.eot).collect();
            let text: Vec<u32> = kept.iter().map(|k| k.0).collect();
            if text.is_empty() {
                continue;
            }
            let seg_frames = ((b - a) / SAMPLES_PER_FRAME).max(1);
            let times = align::align(&mut m, &xa, &prompt, &text, self.tok.eot, &self.alignment_heads, seg_frames).map_err(merr)?;
            for (wtext, r) in tokenizer::group_words(&self.tok, &text) {
                let (Some(first), Some(last)) = (times.get(r.start), r.end.checked_sub(1).and_then(|i| times.get(i))) else { continue };
                let s = (a + first.0 * SAMPLES_PER_FRAME).min(b);
                let e = (a + last.1 * SAMPLES_PER_FRAME).min(b).max(s);
                let lps: Vec<f32> = kept.get(r.clone()).unwrap_or(&[]).iter().map(|k| k.1.max(1e-6).ln()).collect();
                let conf = if lps.is_empty() { 1.0 } else { (lps.iter().sum::<f32>() / lps.len() as f32).exp() };
                let mut w = Word::new(wtext, sample_tick(s as i64), sample_tick(e as i64));
                w.confidence = if conf.is_finite() { conf.clamp(0.0, 1.0) } else { 0.0 };
                words.push(w);
            }
        }
        drop(m);
        let mut t = Transcript { language: language.unwrap_or_else(|| "en".into()), source: self.id.clone(), speakers: Vec::new(), words };
        t.normalize();
        crate::vad::tighten_words(audio, &mut t.words);
        if opts.diarize && !t.words.is_empty() {
            let p = crate::diarize::Params { max_speakers: opts.max_speakers, ..Default::default() };
            crate::diarize::diarize(audio, &mut t, &p);
        }
        progress(1.0, "Done");
        Ok(t)
    }

    /// The words of `audio` as plain text, in `language`: each 30 s window decoded without
    /// timestamps (models fine-tuned without them read this way), no word times or speakers.
    fn hear(&self, audio: &[f32], language: &str) -> Result<String, SpeechError> {
        let mut text = String::new();
        for toks in self.hear_tokens(audio, language)? {
            let part = self.tok.decode(&toks);
            if !text.is_empty() && !part.starts_with(' ') {
                text.push(' ');
            }
            text.push_str(&part);
        }
        Ok(text.trim().to_string())
    }
}

impl Whisper {
    /// The text tokens [`Transcriber::hear`] decodes, window by window (the oracle test compares
    /// them with the reference implementation's).
    pub fn hear_tokens(&self, audio: &[f32], language: &str) -> Result<Vec<Vec<u32>>, SpeechError> {
        let mut m = self.model.lock().unwrap_or_else(|e| e.into_inner());
        let n_mels = m.cfg.num_mel_bins;
        let window = N_FRAMES * SAMPLES_PER_FRAME;
        let lang = Some(language).filter(|l| !l.is_empty() && *l != "auto");
        if lang.is_some_and(|l| self.tok.multilingual() && self.tok.language_token(l).is_none()) {
            return Err(SpeechError::Model(format!("the model does not know the language `{language}`")));
        }
        let mut detected: Option<String> = None;
        let mut out = Vec::new();
        for chunk in audio.chunks(window).take(MAX_HEARD_WINDOWS) {
            let mut padded = chunk.to_vec();
            padded.resize(window, 0.0);
            let (frames, mel) = crate::mel::log_mel(&padded, n_mels).map_err(SpeechError::Model)?;
            let win = Self::window(&mel, n_mels, frames, 0);
            let x = Tensor::from_vec(win, (1, n_mels, N_FRAMES), &m.device).map_err(merr)?;
            let xa = m.encoder.forward(&x).map_err(merr)?;
            let mut prompt = vec![self.tok.sot];
            if self.tok.multilingual() {
                let l = match (lang, &detected) {
                    (Some(l), _) => l.to_string(),
                    (None, Some(d)) => d.clone(),
                    (None, None) => {
                        let d = self.detect_language(&mut m, &xa)?;
                        detected = Some(d.clone());
                        d
                    }
                };
                prompt.push(self.tok.language_token(&l).unwrap_or(self.tok.sot + 1));
                prompt.push(self.tok.transcribe);
            }
            prompt.push(self.tok.no_timestamps);
            let clock = std::time::Instant::now();
            let toks = self.decode_text(&mut m, &xa, &prompt)?;
            if std::env::var_os("FILMCRAFT_SPEECH_TRACE").is_some() {
                eprintln!("decoded {} tokens in {:.2} s", toks.len(), clock.elapsed().as_secs_f64());
            }
            out.push(toks);
        }
        Ok(out)
    }
}

/// Windows (30 s each) [`Transcriber::hear`] reads at most: a check of a few seconds of speech.
const MAX_HEARD_WINDOWS: usize = 20;

#[cfg(test)]
mod tests {
    use super::*;

    fn config(layers: usize, heads: usize) -> Config {
        Config {
            num_mel_bins: 80,
            d_model: 384,
            encoder_layers: 4,
            encoder_attention_heads: 6,
            decoder_layers: layers,
            decoder_attention_heads: heads,
            max_source_positions: 1_500,
            max_target_positions: 448,
            vocab_size: 51_865,
        }
    }

    #[test]
    fn fallback_alignment_heads_are_bounded_before_collection() {
        let error = alignment_heads(&config(usize::MAX, usize::MAX), &serde_json::Value::Null).unwrap_err();
        assert!(error.to_string().contains("alignment-head"));
        assert_eq!(alignment_heads(&config(4, 6), &serde_json::Value::Null).unwrap().len(), 12);
    }

    #[test]
    fn repetition_guard() {
        let tb = 1000;
        assert!(repeating(&[5; 12], tb));
        assert!(!repeating(&[5, 5, 5, 6, 7, 8], tb));
        let mut s = Vec::new();
        for _ in 0..5 {
            s.extend([1, 2, 3]);
        }
        assert!(repeating(&s, tb));
        assert!(!repeating(&[1, 2, 3, 4, 5, 6, 7], tb));
    }
}
