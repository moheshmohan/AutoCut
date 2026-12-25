# filmcraft-voice

Voice isolation for FilmCraft: **DeepFilterNet 3** (Hendrik Schröter et al., Interspeech 2023;
MIT OR Apache-2.0) in plain Rust. It is the neural model behind the **Voice Isolation** and
**Enhance Voice** audio effects (`filmcraft_audio_dsp::effects::voice`, `enhance_voice`), the
Essential Sound repair options *Isolate Voice* and *Enhance Voice*, `audio.isolateVoice`,
`audio.enhanceVoice` and `filmcraft-cli audio enhance`. L2; pure Rust (dependencies:
`filmcraft-audio-dsp`, `filmcraft-vision` for its ONNX reader, `miniz_oxide`, `serde`,
`thiserror`; no `-sys` crate, no `cc` build).

## Model

Downloaded by `audio.downloadVoiceModel` after the user agrees, pinned to a commit and SHA-256
(`catalog`), never bundled or committed:

| file | size | source | licence |
|---|---|---|---|
| `DeepFilterNet3_onnx.tar.gz` (encoder, ERB decoder, DF decoder as ONNX; `config.ini`) | 7,983,136 B | `Rikorose/DeepFilterNet` at `d375b2d8309e0935d165700c91da9de862a99c31`, `models/` | MIT OR Apache-2.0, © 2021 Hendrik Schröter |

It goes into `<data dir>/models/deepfilternet3/`. Hosts call `install_loader(models_dir)` once;
the first effect that needs the model loads it (46 ms) and every later one shares the weights.
Without it the effects run their DSP fallback (a decision-directed Wiener filter on the same
frames, its noise floor by minimum statistics, with the same 40 ms latency: SI-SDR 5.0 → 11.9 dB
on speech-like sound in white noise).

Engine commands (`crates/engine/src/voice_fx.rs`): `audio.isolateVoice`, `audio.enhanceVoice`
(and the loudness match to −16 LUFS), `audio.enhanceFile` (with `wait: false` a job, as agents'
tools run it), `audio.voiceModelStatus`,
`audio.downloadVoiceModel`; MCP tools `isolate_voice`, `enhance_voice`, `enhance_audio_file`;
`filmcraft-cli audio enhance|isolate <file> --out <wav|m4a> [--download]`, `audio model`.

## Why not libDF

DeepFilterNet's own Rust library runs the ONNX files on `tract`. `tract-linalg` compiles
hand-written assembly kernels with the C toolchain (`cc`) in its build script, and `psm` (through
`liquid`) does the same at build time, so it is not pure Rust. This crate implements the network
by hand instead (`net`, about 3.3 M multiply-adds per 10 ms frame as plain loops the compiler
vectorises), and takes the weights out of the same ONNX files (`weights`): each layer is found
by the node that computes it, and its operator, groups, kernel, strides, padding and tensor shapes
are checked against what the code implements, so another file is refused, never misread.
`df3` follows libDF's streaming implementation (`tract.rs`, `lib.rs`: features, normalisation,
the local-SNR stages, the deep filter).

## Measured (2026-10-22, M3 Max, release build, the machine shared with other builds)

| | |
|---|---|
| matches libDF (`DfTract`, defaults) on 20 s of test signal | the difference is 92.6 dB below the signal; worst sample 5·10⁻⁶ |
| the model stream, mono | 0.21 ms per 10 ms hop: real-time factor 0.021 (libDF on tract: 0.017) |
| the Voice Isolation effect, 48 kHz | RTF 0.027 mono, 0.031 stereo (32× real time); latency 1920 samples |
| the effect at 44.1 kHz stereo (resampled to 48 kHz and back) | RTF 0.048; latency 1802 samples |
| speech-like test signal, SI-SDR | clean: 15.4 dB out (gaps gated); white noise 0 dB: −0.3 → 12.7 dB (+13.0); pink noise and hum 5 dB: 3.5 → 9.3 dB (+5.8) |

Tests: `cargo test -p filmcraft-voice` runs the plumbing with random weights (block sizes,
per-stream state, hostile input, archive fuzzing). With the model,
`FILMCRAFT_VOICE_MODELS=<models dir>` adds the SI-SDR test; with also
`FILMCRAFT_VOICE_ORACLE=<dir>` holding `noisy.f32` and libDF's `enhanced.f32` (mono 48 kHz
little-endian f32), the comparison with libDF. `examples/voice_bench.rs` measures the speed and
`--dump <dir>` writes `noisy.f32`; libDF's output is made outside this repository (a scratch
crate on `deep_filter` with `tract`, as an external oracle only: never linked or shipped).

## De-reverberation and speakers (2026-12-05)

`examples/dereverb_lab.rs` measures de-reverberation: the spectral DeReverb, offline WPE
(`filmcraft_audio_dsp::wpe`), this crate's DeepFilterNet 3 and WPE then DeepFilterNet 3 on speech
put in image-method rooms; the results are in the audio-dsp README ("De-reverberation (WPE)").
WPE is what the earlier online attempt (2026-10-22: an RLS WPE inside DeReverb's STFT, 1.2–2.6 dB
off a synthetic tail, not shipped) was not: offline, iterative, with the power averaged over
neighbouring frames, and multichannel when the phone has two microphones; it runs as a copy of the
media's sound (`audio.dereverb`) that a clip's DeReverb (WPE) effect mixes in.

Two things this crate's model does that the lab found:

- It keeps every voice. Keeping one speaker and fading the others is `audio.keepSpeakers`
  (speaker labels, no separation; `filmcraft_speech::keep`); separating voices that overlap needs a
  separation model (speech README, "Keeping speakers").
- It silenced speech recorded quieter than about −49 dBFS RMS: a reverberant clip at −45.5 dBFS
  kept its speech, the same clip 4.4 dB quieter came out 30 dB down (SI-SDR −19 dB). The cause is
  the fixed floor (`1e-10`) under the log band powers of the network's features: in a quiet
  recording it swallows the bands and every frame looks like noise. Fixed the same day: the
  network is shown the sound brought up towards −35 dBFS RMS (a gain that follows the recording's
  level over about 3 s, 1× to 100×, `df3::QUIET_TARGET_MS`), while its band gains and deep filter,
  both scale-free, work on the sound as it is. Sound at or above −35 dBFS is untouched, so the
  output still matches libDF there (`the_real_model_keeps_quiet_speech`,
  `a_quiet_recording_gives_the_network_the_same_features`).
