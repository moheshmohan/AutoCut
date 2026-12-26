//! Settings ▸ Media Analysis & Transcription ▸ Cache analysis results for re-use: a file
//! transcribed in one project is not transcribed again in another ([`crate::transcript_cache`],
//! upstream #5558).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use crate::Session;
use crate::media_test_util::tmp_dir;
use crate::transcript_cache::{Key, MAX_ENTRY_BYTES, load, store};
use filmcraft_project::{ItemId, Transcript, Word};
use filmcraft_speech::{Options, ProgressFn, SpeechError, Transcriber};
use filmcraft_time::Tick;

/// A recogniser that counts its runs and hears "Hello there." in any audio.
struct Counting {
    id: String,
    runs: AtomicUsize,
}

impl Transcriber for Counting {
    fn id(&self) -> String {
        self.id.clone()
    }
    fn transcribe(&self, _: &[f32], opts: &Options, _: ProgressFn) -> Result<Transcript, SpeechError> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let sec = Tick::from_seconds_f64;
        let mut t = Transcript { language: opts.language.clone().unwrap_or_else(|| "en".into()), source: self.id.clone(), ..Default::default() };
        t.words = vec![Word::new("Hello", sec(0.2), sec(0.5)), Word::new("there.", sec(0.6), sec(1.0))];
        Ok(t)
    }
}

/// Two seconds of a quiet tone (the recogniser ignores the audio; the file needs some).
fn write_tone(path: &Path, pitch: f32) -> String {
    let samples: Vec<f32> = (0..96_000).map(|i| 0.1 * (i as f32 * pitch / 48_000.0 * std::f32::consts::TAU).sin()).collect();
    std::fs::write(path, filmcraft_media::wav::write_wav16(&samples, 1, 48_000)).unwrap();
    path.to_string_lossy().into_owned()
}

/// A new project whose media cache is `cache`, with a counting recogniser for `model`.
fn project(cache: &Path, model: &str) -> (Session, Arc<Counting>) {
    let mut s = Session::default();
    s.execute("prefs.set", json!({"values": {"mediaCache.location": cache.to_string_lossy(), "mediaAnalysis.autoTranscribe": false}})).unwrap();
    assert_eq!(s.media_cache_dir().unwrap(), cache);
    let rec = Arc::new(Counting { id: model.into(), runs: AtomicUsize::new(0) });
    s.transcriber = Some(rec.clone());
    (s, rec)
}

fn import(s: &mut Session, file: &str) -> ItemId {
    let r = s.execute("file.import", json!({"paths": [file]})).unwrap();
    ItemId(r["items"][0].as_u64().unwrap_or_else(|| panic!("{r}")))
}

fn generate(s: &mut Session, item: ItemId, extra: Value) -> Value {
    let mut p = json!({"items": [item.0]});
    p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    s.execute("transcript.generate", p).unwrap()
}

/// The kept transcripts' files.
fn entries(cache: &Path) -> Vec<PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(crate::transcript_cache::dir(cache)).into_iter().flatten().flatten().map(|e| e.path()).collect();
    v.sort();
    v
}

/// The same name and size with other sound in it, and a later time of change.
fn replace_tone(path: &Path) {
    write_tone(path, 660.0);
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(later).unwrap();
}

#[test]
fn another_project_reuses_the_transcript_without_running_the_recogniser() {
    let dir = tmp_dir("transcript-cache-reuse");
    let cache = dir.join(crate::settings::CUSTOM_CACHE_FOLDER);
    let file = write_tone(&dir.join("Interview.wav"), 440.0);
    let (mut first, rec) = project(&cache, "whisper-base");
    let item = import(&mut first, &file);
    let r = generate(&mut first, item, json!({}));
    assert_eq!((rec.runs.load(Ordering::SeqCst), &r["cached"]), (1, &json!([])), "nothing to reuse yet: {r}");
    assert_eq!(entries(&cache).len(), 1, "what was heard went into the media cache");

    // another project imports a copy of the file under another name
    let copy = dir.join("Interview copy.wav");
    std::fs::copy(&file, &copy).unwrap();
    let (mut second, rec) = project(&cache, "whisper-base");
    let item2 = import(&mut second, &copy.to_string_lossy());
    let r = generate(&mut second, item2, json!({}));
    assert_eq!((rec.runs.load(Ordering::SeqCst), &r["cached"]), (0, &json!([item2.0])), "{r}");
    assert_eq!(second.project.transcripts[&item2], first.project.transcripts[&item]);
    assert_eq!(r["items"][0]["source"], "whisper-base", "the result still names the model");
    // an ordinary transcript of that project: one undo step
    second.execute("edit.undo", json!({})).unwrap();
    assert!(second.project.transcripts.is_empty());
    // on request it is heard again
    let r = generate(&mut second, item2, json!({"reuse": false}));
    assert_eq!((rec.runs.load(Ordering::SeqCst), &r["cached"]), (1, &json!([])), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn another_model_language_option_or_content_is_transcribed_again() {
    let dir = tmp_dir("transcript-cache-miss");
    let cache = dir.join(crate::settings::CUSTOM_CACHE_FOLDER);
    let path = dir.join("Take.wav");
    let file = write_tone(&path, 440.0);
    let runs = |model: &str, extra: Value| {
        let (mut s, rec) = project(&cache, model);
        let item = import(&mut s, &file);
        generate(&mut s, item, extra);
        rec.runs.load(Ordering::SeqCst)
    };
    assert_eq!(runs("whisper-base", json!({"language": "en"})), 1);
    assert_eq!(runs("whisper-base", json!({"language": "en"})), 0, "the same request reuses it");
    for (model, extra, what) in [
        ("whisper-small", json!({"language": "en"}), "another model"),
        ("whisper-base", json!({"language": "ml"}), "another language"),
        ("whisper-base", json!({"language": "auto"}), "auto-detect is not English"),
        ("whisper-base", json!({"language": "en", "diarize": false}), "without speaker labels"),
    ] {
        assert_eq!(runs(model, extra), 1, "{what}");
    }
    replace_tone(&path);
    assert_eq!(runs("whisper-base", json!({"language": "en"})), 1, "other sound in the file");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn in_the_project_neither_reads_nor_writes_the_cache() {
    let dir = tmp_dir("transcript-cache-project");
    let cache = dir.join(crate::settings::CUSTOM_CACHE_FOLDER);
    let file = write_tone(&dir.join("Take.wav"), 440.0);
    for _ in 0..2 {
        let (mut s, rec) = project(&cache, "whisper-base");
        s.execute("prefs.set", json!({"key": "mediaAnalysis.cacheResults", "value": "project"})).unwrap();
        let item = import(&mut s, &file);
        generate(&mut s, item, json!({}));
        assert_eq!(rec.runs.load(Ordering::SeqCst), 1);
    }
    assert!(entries(&cache).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_damaged_entry_is_transcribed_again_and_delete_clears_the_cache() {
    let dir = tmp_dir("transcript-cache-damaged");
    let cache = dir.join(crate::settings::CUSTOM_CACHE_FOLDER);
    let file = write_tone(&dir.join("Take.wav"), 440.0);
    let fresh_runs = || {
        let (mut s, rec) = project(&cache, "whisper-base");
        let item = import(&mut s, &file);
        generate(&mut s, item, json!({}));
        (s, rec.runs.load(Ordering::SeqCst))
    };
    assert_eq!(fresh_runs().1, 1);
    let entry = entries(&cache).pop().unwrap();
    let sound = std::fs::read(&entry).unwrap();
    let changed = |change: &dyn Fn(&mut Value)| {
        let mut v = serde_json::from_slice::<Value>(&sound).unwrap();
        change(&mut v);
        serde_json::to_vec(&v).unwrap()
    };
    for damaged in [
        sound[..sound.len() / 2].to_vec(),
        changed(&|v| v["transcript"]["words"][0]["text"] = json!("")),
        changed(&|v| v["version"] = json!(99)),
        // a transcript's fields have defaults; an entry without its words is still no transcript
        changed(&|v| drop(v["transcript"].as_object_mut().unwrap().remove("words"))),
    ] {
        std::fs::write(&entry, damaged).unwrap();
        assert_eq!(fresh_runs().1, 1, "a damaged entry was used");
        assert_eq!(fresh_runs().1, 0, "the damaged entry was not replaced");
    }
    // an entry over the size cap is not read at all
    std::fs::File::options().write(true).open(&entry).unwrap().set_len(MAX_ENTRY_BYTES + 1).unwrap();
    assert_eq!(fresh_runs().1, 1, "an oversized entry was used");
    // Media Cache ▸ Delete… removes them too
    let (mut s, _) = fresh_runs();
    assert!(!entries(&cache).is_empty());
    s.execute("mediaCache.clean", json!({})).unwrap();
    assert!(entries(&cache).is_empty());
    assert_eq!(fresh_runs().1, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file that changed after the project opened it is still heard from the source the project
/// holds, so nothing is kept under the new file's identity until the change is picked up.
#[test]
fn a_changed_file_is_kept_only_once_the_project_reads_it_again() {
    let dir = tmp_dir("transcript-cache-changed");
    let cache = dir.join(crate::settings::CUSTOM_CACHE_FOLDER);
    let path = dir.join("Take.wav");
    let file = write_tone(&path, 440.0);
    let (mut s, rec) = project(&cache, "whisper-base");
    let item = import(&mut s, &file);
    s.execute("media.refreshChanged", json!({})).unwrap();
    replace_tone(&path);
    generate(&mut s, item, json!({}));
    assert_eq!(rec.runs.load(Ordering::SeqCst), 1);
    assert!(entries(&cache).is_empty(), "kept under an identity the audio did not come from");
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
    generate(&mut s, item, json!({}));
    assert_eq!(entries(&cache).len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A proxy may sound different from its original: while proxies are on, its transcript is neither
/// kept under the original's identity nor replaced by the original's.
#[test]
fn a_proxys_transcript_is_not_the_originals() {
    use filmcraft_media::DemoScene;
    let dir = tmp_dir("transcript-cache-proxy");
    let cache = dir.join(crate::settings::CUSTOM_CACHE_FOLDER);
    let (original, proxy) = (dir.join("a.mov"), dir.join("a-proxy.mov"));
    crate::media_test_util::make_movie(&original, DemoScene::Aurora, 64, 36, 48);
    crate::media_test_util::make_movie(&proxy, DemoScene::Plasma, 32, 18, 48);
    let (mut s, rec) = project(&cache, "whisper-base");
    let item = import(&mut s, &original.to_string_lossy());
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy.to_string_lossy()})).unwrap();
    // (proxies on, runs of the recogniser so far, entries)
    for (on, runs, kept) in [(true, 1, 0), (false, 2, 1), (true, 3, 1), (false, 3, 1)] {
        s.execute("media.toggleProxies", json!({"enabled": on})).unwrap();
        generate(&mut s, item, json!({}));
        assert_eq!((rec.runs.load(Ordering::SeqCst), entries(&cache).len()), (runs, kept), "proxies {on}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// An entry too large to read back is refused before anything is written, so the one already
/// there stays.
#[test]
fn an_entry_too_large_to_read_back_is_not_written() {
    let dir = tmp_dir("transcript-cache-cap");
    let sec = Tick::from_seconds_f64;
    let key = Key {
        identity: filmcraft_project::MediaIdentity { size: 96_044, fingerprint: 7 },
        duration: sec(2.0).0,
        model: "whisper-base".into(),
        language: None,
        diarize: false,
        max_speakers: 0,
        support: Vec::new(),
    };
    let small = Transcript { language: "en".into(), source: "whisper-base".into(), words: vec![Word::new("Hello", sec(0.2), sec(0.5))], ..Default::default() };
    store(&dir, &key, &small).unwrap();
    let mut large = small.clone();
    large.words[0].text = "a".repeat(MAX_ENTRY_BYTES as usize + 1);
    assert!(store(&dir, &key, &large).is_err());
    assert_eq!(load(&dir, &key), Some(small));
    // a support model downloaded since then is another key
    assert_eq!(load(&dir, &Key { support: vec!["silero-vad".into()], ..key }), None);
    let _ = std::fs::remove_dir_all(&dir);
}
