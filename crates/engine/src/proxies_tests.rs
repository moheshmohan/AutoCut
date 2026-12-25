//! Proxies end to end: create (background job) + attach + toggle gives the same composite modulo
//! resolution (scale-aware effects and Motion), attach checks, export ignores proxies, toggling
//! doesn't dirty the project, ingest copies on import.

use filmcraft_media::DemoScene;
use filmcraft_project::{ParamValue, find_effect};
use serde_json::json;

use crate::Session;
use crate::media_test_util::{frame_rgba, make_movie, psnr, session_with, tmp_dir};

const W: u32 = 320;
const H: u32 = 180;

/// Give V1's clip a Motion move and a blur, so proxies must render effects scale-aware.
fn add_effects(s: &mut Session) {
    let seq = s.state.active_sequence.unwrap();
    let mut p = (*s.project).clone();
    let q = p.sequence_mut(seq).unwrap();
    let it = &mut q.video_tracks[0].items[0];
    let m = it.effect_mut("motion").unwrap();
    m.params.get_mut("scale").unwrap().value = ParamValue::Float(70.0);
    m.params.get_mut("rotation").unwrap().value = ParamValue::Float(8.0);
    let mut blur = find_effect("gaussian_blur").unwrap().instance();
    if let Some(b) = blur.params.get_mut("blurriness") {
        b.value = ParamValue::Float(6.0);
    }
    it.effects.push(blur);
    s.project = std::sync::Arc::new(p);
}

#[test]
fn create_attach_toggle_renders_the_same_picture() {
    let root = tmp_dir("proxy-create");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::OceanSunset, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    add_effects(&mut s);
    let full = frame_rgba(&mut s, 5, 1.0);
    let full_half = frame_rgba(&mut s, 5, 0.5);
    let r = s.execute("media.createProxies", json!({"items": [items[0].0], "preset": "prores_proxy_half", "wait": true})).unwrap();
    let out = r["outputs"][0]["path"].as_str().unwrap().to_string();
    assert!(std::path::Path::new(&out).ends_with(std::path::Path::new("Proxies").join("a_Proxy.mov")), "{out}");
    let job = s.execute("jobs.list", json!({})).unwrap();
    assert_eq!(job[0]["finished"], json!(true), "{job}");
    let m = s.project.item(items[0]).unwrap().as_media().unwrap().clone();
    assert_eq!(m.proxy, Some(filmcraft_project::MediaRef::File { path: out.clone() }), "attached when the job finished");
    // proxies off: unchanged
    assert_eq!(frame_rgba(&mut s, 5, 1.0), full);
    let rev = s.revision;
    let dirty = s.is_dirty();
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    assert!(s.revision > rev, "frame caches refresh");
    assert_eq!(s.is_dirty(), dirty, "toggling proxies is not an edit");
    let px = frame_rgba(&mut s, 5, 1.0);
    assert_eq!((px.0, px.1), (full.0, full.1));
    assert_ne!(px.2, full.2, "the proxy is really used");
    let q = psnr(&px.2, &full.2);
    let q_half = psnr(&frame_rgba(&mut s, 5, 0.5).2, &full_half.2);
    eprintln!("proxy vs full: {q:.1} dB at full scale, {q_half:.1} dB at ½");
    assert!(q > 30.0, "proxy composite matches full res modulo resolution: {q:.1} dB");
    assert!(q_half > 33.0, "at ½ playback resolution the proxy is near-identical: {q_half:.1} dB");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn attach_checks_duration_and_export_ignores_proxies() {
    let root = tmp_dir("proxy-attach");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let short = root.join("short.mov");
    make_movie(&short, DemoScene::Aurora, W / 2, H / 2, 6);
    // a "proxy" with other pictures but the right duration and rate
    let other = root.join("other.mp4");
    make_movie(&other, DemoScene::Plasma, W / 4, H / 4, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let e = s.execute("media.attachProxies", json!({"item": items[0].0, "path": short.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("long"), "{e}");
    s.execute("media.attachProxies", json!({"item": items[0].0, "path": other.to_string_lossy()})).unwrap();
    let full = frame_rgba(&mut s, 4, 1.0);
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    assert!(psnr(&frame_rgba(&mut s, 4, 1.0).2, &full.2) < 20.0, "monitors show the (different) proxy");
    let png = root.join("out.png").to_string_lossy().into_owned();
    s.execute("file.exportMedia", json!({"path": png, "format": "png", "wait": true})).unwrap();
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    assert!(jobs.as_array().unwrap().iter().all(|j| j["result"].get("error").is_none()), "{jobs}");
    let f = image::open(root.join("out004.png")).unwrap().to_rgba8();
    assert_eq!(psnr(f.as_raw(), &full.2), f64::INFINITY, "export renders full-resolution media");
    s.execute("media.detachProxies", json!({"items": [items[0].0]})).unwrap();
    assert_eq!(frame_rgba(&mut s, 4, 1.0), full);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn attach_proxy_batch_is_atomic_and_rejects_mismatched_item_path_lists() {
    let root = tmp_dir("proxy-attach-batch");
    let a = root.join("a.mov");
    let b = root.join("b.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::Plasma, W, H, 12);
    let (mut s, items, _) = session_with(&[&a, &b]);

    let result = s.execute("media.attachProxies", json!({"items": [items[0].0, items[1].0], "paths": [a.to_string_lossy(), b.to_string_lossy()]})).unwrap();
    assert_eq!(result["attached"].as_array().map(Vec::len), Some(2));
    for (item, path) in items.iter().zip([&a, &b]) {
        assert_eq!(
            s.project.item(*item).and_then(|i| i.as_media()).and_then(|m| m.proxy.as_ref()),
            Some(&filmcraft_project::MediaRef::File { path: path.to_string_lossy().into_owned() })
        );
    }

    s.execute("edit.undo", json!({})).unwrap();
    for item in &items {
        assert_eq!(s.project.item(*item).and_then(|i| i.as_media()).and_then(|m| m.proxy.as_ref()), None);
    }

    let revision = s.revision;
    assert!(s.execute("media.attachProxies", json!({"items": [items[0].0, items[1].0], "paths": [a.to_string_lossy()]})).is_err());
    assert_eq!(s.revision, revision, "a malformed batch must not partially attach proxies");
    assert!(s.execute("media.attachProxies", json!({"items": [items[0].0, "bad"], "paths": [a.to_string_lossy(), b.to_string_lossy()]})).is_err());
    assert_eq!(s.revision, revision, "invalid item ids must be rejected before editing");
    let _ = std::fs::remove_dir_all(&root);
}

/// Proxies picked together come in any order: each pairs with the clip it is named for, by its
/// name or the `_Proxy` names Create Proxies writes, ignoring case (beyond ASCII too). A file
/// named for two clips goes to the one that leaves the other a file.
#[test]
fn proxies_pair_with_clips_by_name() {
    use crate::proxies::match_by_name;
    use filmcraft_project::ItemId;
    let clips = |names: &[&str]| names.iter().enumerate().map(|(i, n)| (ItemId(i as u64 + 1), format!("/Footage/{n}"))).collect::<Vec<_>>();
    let files = |names: &[&str]| names.iter().map(|n| format!("/Proxies/{n}")).collect::<Vec<_>>();
    let pairs = match_by_name(&clips(&["Scene A.mov", "Scene B.mp4", "Café.mov"]), &files(&["CAFÉ_Proxy 2.mov", "scene b_proxy.MOV", "Scene A.mov"])).unwrap();
    let named: Vec<(u64, &str)> = pairs.iter().map(|(i, p)| (i.0, p.rsplit('/').next().unwrap())).collect();
    assert_eq!(named, [(1, "Scene A.mov"), (2, "scene b_proxy.MOV"), (3, "CAFÉ_Proxy 2.mov")]);
    // a capital sigma is both lowercase sigmas; Turkish's dotless i is not an i, nor ß an s
    let pairs = match_by_name(&clips(&["ΟΔΟΣ.mov", "Σ.mov"]), &files(&["ς_Proxy.mov", "οδος.mov"])).unwrap();
    assert!(pairs.iter().all(|(i, p)| p.ends_with(if i.0 == 1 { "/οδος.mov" } else { "/ς_Proxy.mov" })), "{pairs:?}");
    for (clip, file) in [("ı.mov", "i_Proxy.mov"), ("ß.mov", "s_Proxy.mov")] {
        assert!(match_by_name(&clips(&[clip]), &files(&[file])).is_err(), "{clip} and {file}");
    }
    let pairs = match_by_name(&clips(&["Scene.mov", "Scene_Proxy.mov"]), &files(&["Scene_Proxy.mov", "Scene.mov"])).unwrap();
    assert!(pairs.iter().all(|(i, p)| p.ends_with(if i.0 == 1 { "/Scene.mov" } else { "/Scene_Proxy.mov" })), "{pairs:?}");
    // Create Proxies for those two clips writes Scene_Proxy and Scene_Proxy_Proxy: picked in either
    // order, each clip takes the proxy made from it, though Scene_Proxy is also the second clip's name
    for picked in [["Scene_Proxy.mov", "Scene_Proxy_Proxy.mov"], ["Scene_Proxy_Proxy.mov", "Scene_Proxy.mov"]] {
        let pairs = match_by_name(&clips(&["Scene.mov", "Scene_Proxy.mov"]), &files(&picked)).unwrap();
        assert!(pairs.iter().all(|(i, p)| p.ends_with(if i.0 == 1 { "/Scene_Proxy.mov" } else { "/Scene_Proxy_Proxy.mov" })), "{pairs:?}");
    }
    for (c, f, why) in [
        // two files for one clip, which leaves the other clip none
        (clips(&["A.mov", "B.mov"]), files(&["A_Proxy.mov", "A_Proxy 2.mov"]), "no selected file matches b"),
        (clips(&["A.mov", "B.mov"]), files(&["A.mov", "C.mov"]), "no selected file matches b"),
        (clips(&["A.mov"]), files(&["A.mov", "A_Proxy.mov"]), "1 clips, 2 files"),
        (clips(&["A.mov", "a.mp4"]), files(&["A.mov", "a_Proxy.mov"]), "two clips are named a"),
        (clips(&["A.mov"]), files(&["A_Proxyish.mov"]), "no selected file matches a"),
        // two files of one name, each fit for either clip
        (clips(&["A.mov", "A_Proxy.mov"]), files(&["A_Proxy.mov", "a_proxy.mp4"]), "more than one selected file matches a"),
        // and the same beside a clip that has its file
        (clips(&["B.mov", "A.mov", "A_Proxy.mov"]), files(&["A_Proxy.mov", "a_proxy.mp4", "B.mov"]), "more than one selected file matches a"),
    ] {
        let refused = match_by_name(&c, &f).expect_err(why);
        assert!(refused.contains(why), "{c:?} {f:?}: {refused}");
    }
}

/// `media.attachProxies` with `byName` attaches each picked file to the clip it is named for,
/// whatever the order of `paths`, in one undo step.
#[test]
fn attach_by_name_pairs_each_proxy_with_its_clip() {
    let root = tmp_dir("proxy-attach-by-name");
    let a = root.join("Dawn.mov");
    let b = root.join("Dusk.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::Plasma, W, H, 12);
    let proxies = root.join("Proxies");
    std::fs::create_dir_all(&proxies).unwrap();
    let (pa, pb) = (proxies.join("Dawn_Proxy.mov"), proxies.join("dusk.mov"));
    make_movie(&pa, DemoScene::Aurora, W / 2, H / 2, 12);
    make_movie(&pb, DemoScene::Plasma, W / 2, H / 2, 12);
    let (mut s, items, _) = session_with(&[&a, &b]);
    let proxy_of = |s: &Session, i: usize| s.project.item(items[i]).and_then(|it| it.as_media()).and_then(|m| m.proxy.clone());
    s.execute("media.attachProxies", json!({"items": [items[0].0, items[1].0], "paths": [pb.to_string_lossy(), pa.to_string_lossy()], "byName": true}))
        .unwrap();
    assert_eq!(proxy_of(&s, 0), Some(filmcraft_project::MediaRef::File { path: pa.to_string_lossy().into_owned() }));
    assert_eq!(proxy_of(&s, 1), Some(filmcraft_project::MediaRef::File { path: pb.to_string_lossy().into_owned() }));
    s.execute("edit.undo", json!({})).unwrap();
    assert!(proxy_of(&s, 0).is_none() && proxy_of(&s, 1).is_none(), "one undo step takes both back");
    let revision = s.revision;
    let e = s.execute("media.attachProxies", json!({"items": [items[0].0, items[1].0], "paths": [pa.to_string_lossy(), pa.to_string_lossy()], "byName": true}));
    assert!(e.is_err() && s.revision == revision, "a pick that names one clip twice attaches nothing");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn attach_partial_preserves_skipped_proxies_and_reports_invalid_or_ambiguous_picks() {
    let root = tmp_dir("proxy-partial");
    let a = root.join("Dawn.mov");
    let b = root.join("Dusk.mov");
    let pa = root.join("Dawn_Proxy.mov");
    let pb = root.join("Dusk_Proxy.mov");
    let old = root.join("previous.mov");
    for path in [&a, &b, &pa, &old] {
        make_movie(path, DemoScene::Aurora, W, H, 12);
    }
    make_movie(&pb, DemoScene::Plasma, W, H, 6);
    let (mut s, items, _) = session_with(&[&a, &b]);
    let proxy = |s: &Session, i: usize| s.project.item(items[i]).unwrap().as_media().unwrap().proxy.clone();
    s.execute("media.attachProxies", json!({"item":items[1].0,"path":old})).unwrap();
    let previous = proxy(&s, 1);
    assert!(previous.is_some());
    let pick = |paths: serde_json::Value| json!({"items":[items[0].0,items[1].0],"paths":paths,"byName":true,"partial":true});
    for paths in [json!([pa]), json!([pa, pb])] {
        let report = s.execute("media.attachProxies", pick(paths.clone())).unwrap();
        assert_eq!(report["attached"], json!([{"item":items[0].0,"path":pa}]));
        assert_eq!(report["skipped"][0]["source"], json!(b));
        if paths.as_array().unwrap().len() == 2 {
            assert_eq!(report["unused"], json!([pb]));
            assert_eq!(report["skipped"][0]["path"], json!(pb));
        }
        assert_eq!(proxy(&s, 1), previous);
        s.execute("edit.undo", json!({})).unwrap();
        assert!(proxy(&s, 0).is_none());
        assert_eq!(proxy(&s, 1), previous);
    }
    for paths in [json!([old]), json!([pa, root.join("other/Dawn_Proxy.mp4")]), json!([root.join("Dawn_Proxy 2.mov"), root.join("Dawn_Proxy 3.mov")])] {
        let revision = s.revision;
        let report = s.execute("media.attachProxies", pick(paths.clone())).unwrap();
        assert_eq!(report["attached"], json!([]));
        assert_eq!(report["unused"], paths);
        assert_eq!(report["skipped"].as_array().unwrap().len(), 2);
        assert_eq!(s.revision, revision);
    }
    let copy = root.join("Dawn_Proxy 2.mov");
    std::fs::copy(&pa, &copy).unwrap();
    s.execute("media.attachProxies", pick(json!([copy, pa, pb]))).unwrap();
    let saved = root.join("partial.fcproj");
    s.execute("file.saveAs", json!({"path":saved})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path":saved})).unwrap();
    assert_eq!(proxy(&reopened, 0), Some(filmcraft_project::MediaRef::File { path: pa.to_string_lossy().into_owned() }));
    assert_eq!(proxy(&reopened, 1), previous);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn ingest_copies_and_creates_proxies_on_import() {
    let root = tmp_dir("proxy-ingest");
    let cards = root.join("Card");
    std::fs::create_dir_all(&cards).unwrap();
    let a = cards.join("A001.mov");
    make_movie(&a, DemoScene::Forest, W, H, 8);
    let dest = root.join("Ingest");
    let mut s = Session::default();
    s.execute(
        "project.ingestSettings",
        json!({"enabled": true, "action": "copyAndCreateProxies", "destination": dest.to_string_lossy(), "preset": "h264_quarter"}),
    )
    .unwrap();
    let r = s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap();
    let item = filmcraft_project::ItemId(r["items"][0].as_u64().unwrap());
    let job = r["ingest"]["job"]["job"].as_u64().unwrap_or_else(|| panic!("{r}"));
    // wait for the background proxy job, then let the session apply it
    for _ in 0..600 {
        if s.jobs.iter().any(|j| j.id == job && j.progress.finished.load(std::sync::atomic::Ordering::Relaxed)) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    s.poll_persistence();
    let m = s.project.item(item).unwrap().as_media().unwrap();
    let copy = dest.join("A001.mov").to_string_lossy().into_owned();
    assert_eq!(m.media, filmcraft_project::MediaRef::File { path: copy.clone() }, "the clip uses the verified copy");
    assert_eq!(m.identity, Some(crate::relink::identity_of(&crate::FsServices, &a.to_string_lossy()).unwrap()));
    assert_eq!(m.proxy, Some(filmcraft_project::MediaRef::File { path: dest.join("A001_Proxy.mp4").to_string_lossy().into_owned() }));
    let _ = std::fs::remove_dir_all(&root);
}

/// `file.import {wait: true}` returns once the project's ingest settings are met: the proxies are
/// attached, or the transcodes are what the clips play, in the import's own undo step.
#[test]
fn an_import_can_wait_for_its_ingest() {
    use filmcraft_project::MediaRef;
    for (action, preset) in [("createProxies", "h264_quarter"), ("transcode", "prores_lt")] {
        let root = tmp_dir(&format!("ingest-wait-{action}"));
        let a = root.join("A001.mov");
        make_movie(&a, DemoScene::Forest, W, H, 8);
        let mut s = Session::default();
        s.execute("project.ingestSettings", json!({"enabled": true, "action": action, "preset": preset})).unwrap();
        let steps = s.history.undo.len();
        let r = s.execute("file.import", json!({"paths": [a.to_string_lossy()], "wait": true})).unwrap();
        assert!(r["errors"] == json!([]) && r["ingest"].get("error").is_none() && r["ingest"]["job"]["job"].is_u64(), "{action}: {r}");
        let item = filmcraft_project::ItemId(r["items"][0].as_u64().unwrap());
        let m = s.project.item(item).unwrap().as_media().unwrap().clone();
        let made = |r: &MediaRef| matches!(r, MediaRef::File { path } if std::path::Path::new(path) != a && std::path::Path::new(path).is_file());
        assert!(if action == "transcode" { made(&m.media) } else { m.proxy.as_ref().is_some_and(made) }, "{action}: {m:?}");
        assert_eq!(s.history.undo.len(), steps + 1, "{action}: one step to undo");
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// What a waited ingest reports: why its job failed, and nothing for one that worked or runs on.
#[test]
fn a_job_says_why_it_failed() {
    let mut s = Session::default();
    let results = [Some(Err("A001.mov: disk full".to_string())), Some(Ok(filmcraft_export::Report::default())), None];
    for (id, result) in (1..).zip(results) {
        s.jobs.push(crate::Job { id, label: String::new(), progress: Default::default(), result: std::sync::Arc::new(std::sync::Mutex::new(result)) });
    }
    let said: Vec<Option<String>> = (1..=4).map(|id| crate::proxies::failure(&s, id)).collect();
    assert_eq!(said, [Some("A001.mov: disk full".to_string()), None, None, None]);
}

/// A file whose pictures can't be decoded at the times `.1` names, or for which there is no
/// decoder (`.2`).
struct Damaged(filmcraft_media::SharedSource, fn(f64) -> bool, bool);

impl filmcraft_media::MediaSource for Damaged {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.0.info()
    }
    fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<std::sync::Arc<filmcraft_frame::VideoFrame>> {
        match (self.1(req.time.seconds()), self.2) {
            (false, _) => self.0.video_frame(req),
            (true, false) => Err(filmcraft_media::MediaError::Decode("ProRes: slice 0".into())),
            (true, true) => Err(filmcraft_media::MediaError::Unsupported("ProRes: chroma format".into())),
        }
    }
    fn audio(&self, start: i64, frames: usize, rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.0.audio(start, frames, rate)
    }
}

/// A copy of a file whose pictures don't decode has none in it, and was reported as made. Now the
/// job fails and says why, its file is gone, and the clip beside it has its proxy; a file that
/// misses a few keeps its proxy, with a warning.
#[test]
fn a_proxy_without_a_picture_is_a_failure() {
    let root = tmp_dir("proxy-blank");
    let files = [root.join("a.mov"), root.join("b.mov")];
    make_movie(&files[0], DemoScene::Aurora, W, H, 12);
    make_movie(&files[1], DemoScene::Plasma, W, H, 12);
    let cases: [(fn(f64) -> bool, bool, &str); 3] =
        [(|_| true, false, "none of its pictures could be decoded"), (|_| true, true, "can't be decoded"), (|t| t < 0.1, false, "")];
    for (k, (fails, unsupported, said)) in cases.into_iter().enumerate() {
        let (mut s, items, _) = session_with(&[&files[0], &files[1]]);
        let good = s.media.full_res_source(&s.project, items[0], &*s.services).unwrap();
        s.media.insert_file(items[0], &files[0].to_string_lossy(), std::sync::Arc::new(Damaged(good, fails, unsupported)));
        let dir = root.join(format!("proxies-{k}"));
        let p = json!({"items": [items[0].0, items[1].0], "preset": "h264_quarter", "destination": dir, "wait": true});
        let r = s.execute("media.createProxies", p);
        let made = std::fs::read_dir(&dir).unwrap().count();
        assert!(proxy_of(&s, items[1]).is_some(), "case {k}: the other clip has its proxy");
        if said.is_empty() {
            let id = r.unwrap()["job"].as_u64().unwrap();
            let j = s.jobs.iter().find(|j| j.id == id).unwrap().clone();
            let warnings = j.result.lock().unwrap().as_ref().unwrap().as_ref().unwrap().warnings.clone();
            assert!(warnings.len() == 1 && warnings[0].contains("ProRes: slice 0") && warnings[0].contains("missing in the copy"), "{warnings:?}");
            assert!(made == 2 && proxy_of(&s, items[0]).is_some());
        } else {
            let e = r.unwrap_err().to_string();
            assert!(e.contains(said) && e.contains("ProRes: "), "case {k}: {e}");
            assert_eq!((made, proxy_of(&s, items[0])), (1, None), "case {k}: no blank copy is left");
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// An export of a damaged file has nothing where its pictures don't decode, and said nothing of it.
/// Its report now names the file and how much is missing. (Media without a decoder is drawn as the
/// slate, and `offlineMedia` names it, as before.)
#[test]
fn an_export_says_which_pictures_it_misses() {
    let root = tmp_dir("export-damaged");
    let files = [root.join("a.mov"), root.join("b.mov")];
    make_movie(&files[0], DemoScene::Aurora, W, H, 12);
    make_movie(&files[1], DemoScene::Plasma, W, H, 12);
    let cases: [(fn(f64) -> bool, bool, Option<&str>); 4] = [
        (|_| false, false, None),
        (|t| t < 0.1, false, Some("3 pictures could not be decoded and are missing in the export (first at 0.00 s")),
        (|_| true, false, Some("none of its pictures could be decoded")),
        (|_| true, true, None),
    ];
    for (k, (fails, unsupported, said)) in cases.into_iter().enumerate() {
        let (mut s, items, _) = session_with(&[&files[0], &files[1]]);
        let good = s.media.full_res_source(&s.project, items[0], &*s.services).unwrap();
        s.media.insert_file(items[0], &files[0].to_string_lossy(), std::sync::Arc::new(Damaged(good, fails, unsupported)));
        let path = root.join(format!("out-{k}.png"));
        let r = s.execute("file.exportMedia", json!({"path": path, "format": "png", "wait": true})).unwrap();
        let warnings = r["result"]["warnings"].as_array().cloned().unwrap_or_default();
        match said {
            Some(said) => {
                assert_eq!(warnings.len(), 1, "case {k}: only the damaged file is named: {r}");
                let w = warnings[0].as_str().unwrap();
                assert!(w.starts_with("a.mov: ") && w.contains(said) && w.contains("ProRes: slice 0"), "case {k}: {w}");
            }
            None => assert!(warnings.is_empty(), "case {k}: {r}"),
        }
        assert_eq!(r["offlineMedia"].as_array().map(Vec::len), Some(usize::from(unsupported)), "case {k}: {r}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Without a window (`filmcraft-cli mcp`) nothing but `jobs.list` applies what a media job made:
/// a client that polls it for the job's end has the proxies attached by then.
#[test]
fn jobs_list_applies_finished_proxies() {
    let root = tmp_dir("proxy-jobs-list");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::OceanSunset, W, H, 8);
    let (mut s, items, _) = session_with(&[&a]);
    s.execute("media.createProxies", json!({"items": [items[0].0], "preset": "h264_quarter"})).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let jobs = s.execute("jobs.list", json!({})).unwrap();
        if jobs[0]["finished"] == json!(true) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{jobs}");
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    // (the job can end between the list applying results and reading its state)
    s.execute("jobs.list", json!({})).unwrap();
    assert!(s.project.item(items[0]).unwrap().as_media().unwrap().proxy.is_some());
    let _ = std::fs::remove_dir_all(&root);
}

/// Import two different camera takes with the same basename into a folder that already has
/// that name. Check the saved project with a new media pool so cached decoders cannot hide a
/// replaced file.
fn check_ingest_collision(action: &str) {
    use filmcraft_media::FrameRequest;
    use filmcraft_project::{ItemId, MediaRef};
    use filmcraft_time::FrameRate;
    use std::collections::BTreeSet;
    use std::sync::atomic::Ordering;

    let root = tmp_dir(&format!("ingest-collision-{action}"));
    let paths = [root.join("Card A/A001.mov"), root.join("Card B/A001.mov")];
    for (path, scene) in paths.iter().zip([DemoScene::Aurora, DemoScene::Plasma]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        make_movie(path, scene, 160, 96, 4);
    }
    let original: Vec<Vec<u8>> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
    assert_ne!(original[0], original[1], "different source takes");
    let dest = root.join("Ingest");
    std::fs::create_dir_all(&dest).unwrap();
    let existing = dest.join("A001.mov");
    let existing_bytes = b"existing destination must survive ingest";
    std::fs::write(&existing, existing_bytes).unwrap();
    let mut s = Session::default();
    s.execute("project.ingestSettings", json!({"enabled": true, "action": action, "destination": dest.to_string_lossy(), "preset": "prores_proxy_half"}))
        .unwrap();
    let result = s.execute("file.import", json!({"paths": paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>()})).unwrap();
    assert_eq!(result["errors"], json!([]), "{result}");
    let items: Vec<ItemId> = result["items"].as_array().unwrap().iter().map(|i| ItemId(i.as_u64().unwrap())).collect();
    assert_eq!(items.len(), 2, "both takes imported");
    if let Some(id) = result["ingest"]["job"]["job"].as_u64() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let job = s.jobs.iter().find(|j| j.id == id).unwrap();
            if job.progress.finished.load(Ordering::Relaxed) && job.result.lock().unwrap().is_some() {
                assert!(job.result.lock().unwrap().as_ref().unwrap().is_ok(), "ingest job failed");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "ingest job did not finish");
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        s.poll_persistence();
    }
    assert_eq!(std::fs::read(&existing).unwrap(), existing_bytes, "ingest must preserve existing destination files");
    let project_path = root.join("ingested.fcproj");
    s.execute("file.save", json!({"path": project_path.to_string_lossy()})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path": project_path.to_string_lossy()})).unwrap();
    let request = FrameRequest { time: FrameRate::FPS_24.tick_of(2), scale: 1.0 };
    let mut linked = BTreeSet::new();
    let mut proxies = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        let media = reopened.project.item(*item).unwrap().as_media().unwrap();
        let MediaRef::File { path } = &media.media else { panic!("ingest must retain file media") };
        assert!(linked.insert(path.clone()), "different takes must have different ingest paths");
        assert_eq!(std::path::Path::new(path).parent(), Some(dest.as_path()));
        assert_eq!(std::fs::read(&paths[index]).unwrap(), original[index], "source card is unchanged");
        if action != "transcode" {
            assert_eq!(std::fs::read(path).unwrap(), original[index], "each copy retains its own take");
            assert_eq!(media.identity, Some(crate::relink::identity_of_bytes(&original[index])));
        }
        let source = reopened.media.open_file(&paths[index].to_string_lossy(), &*reopened.services).unwrap();
        let expected = source.video_frame(request).unwrap();
        let ingested = reopened.source(*item).unwrap().video_frame(request).unwrap();
        let quality = |frame: &filmcraft_frame::VideoFrame| {
            let rgba = image::RgbaImage::from_raw(frame.width, frame.height, frame.to_rgba8()).unwrap();
            let expected = image::RgbaImage::from_raw(expected.width, expected.height, expected.to_rgba8()).unwrap();
            let expected = image::imageops::resize(&expected, frame.width, frame.height, image::imageops::FilterType::Triangle);
            psnr(rgba.as_raw(), expected.as_raw())
        };
        assert!(quality(&ingested) > 30.0, "saved project retains the correct picture for take {index}");
        if action == "copyAndCreateProxies" {
            let Some(MediaRef::File { path }) = &media.proxy else { panic!("copy should have its proxy attached") };
            assert!(proxies.insert(path.clone()), "different takes must have different proxy paths");
            let proxy = reopened.media.open_file(path, &*reopened.services).unwrap().video_frame(request).unwrap();
            assert!(quality(&proxy) > 30.0, "proxy retains the correct picture for take {index}");
        }
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn ingest_copy_preserves_same_named_takes_and_existing_files() {
    check_ingest_collision("copy");
}

#[test]
fn ingest_copy_and_proxy_preserves_same_named_takes_and_existing_files() {
    check_ingest_collision("copyAndCreateProxies");
}

#[test]
fn ingest_transcode_preserves_same_named_takes_and_existing_files() {
    check_ingest_collision("transcode");
}

#[test]
fn ingest_copy_keeps_sources_already_at_destination_and_extensionless_names() {
    use filmcraft_project::{ItemId, MediaRef};

    for (name, numbered) in [("Take.wav", "Take 2.wav"), ("Take", "Take 2")] {
        let root = tmp_dir("ingest-copy-existing-source");
        let dest = root.join("Ingest");
        let card = root.join("Card");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&card).unwrap();
        let paths = [dest.join(name), card.join(name)];
        let takes = [filmcraft_media::wav::write_wav16(&[0.25; 960], 1, 48_000), filmcraft_media::wav::write_wav16(&[-0.25; 960], 1, 48_000)];
        for (path, bytes) in paths.iter().zip(&takes) {
            std::fs::write(path, bytes).unwrap();
        }
        let mut s = Session::default();
        s.execute("project.ingestSettings", json!({"enabled": true, "action": "copy", "destination": dest.to_string_lossy()})).unwrap();
        let result = s.execute("file.import", json!({"paths": paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>()})).unwrap();
        assert_eq!(result["errors"], json!([]), "{result}");
        assert_eq!(result["items"].as_array().unwrap().len(), 2);
        assert_eq!(result["ingest"]["copied"].as_array().unwrap().len(), 1, "source already at destination is kept");
        for (index, path) in [dest.join(name), dest.join(numbered)].iter().enumerate() {
            let item = ItemId(result["items"][index].as_u64().unwrap());
            let media = s.project.item(item).unwrap().as_media().unwrap();
            assert_eq!(media.media, MediaRef::File { path: path.to_string_lossy().into_owned() });
            assert_eq!(std::fs::read(path).unwrap(), takes[index]);
            assert_eq!(std::fs::read(&paths[index]).unwrap(), takes[index]);
        }
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 2, "no unnecessary copies or trailing-dot filenames");
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn ingest_copy_does_not_create_a_destination_when_the_source_is_missing() {
    use filmcraft_project::ItemId;

    let root = tmp_dir("ingest-copy-missing-source");
    let source = root.join("Take.wav");
    std::fs::write(&source, filmcraft_media::wav::write_wav16(&[0.25; 960], 1, 48_000)).unwrap();
    let mut s = Session::default();
    let imported = s.execute("file.import", json!({"paths": [source.to_string_lossy()]})).unwrap();
    let item = ItemId(imported["items"][0].as_u64().unwrap());
    let dest = root.join("Ingest");
    s.execute("project.ingestSettings", json!({"enabled": true, "action": "copy", "destination": dest.to_string_lossy()})).unwrap();
    let before = s.project.clone();
    std::fs::rename(&source, root.join("Moved.wav")).unwrap();
    assert!(crate::proxies::ingest(&mut s, &[item], false).is_err());
    assert_eq!(s.project, before, "failed copy does not relink the item");
    assert!(!dest.exists(), "no destination is created before the source can be opened");
    let _ = std::fs::remove_dir_all(root);
}

/// Measure: Program-monitor playback cost of 4K H.264 with and without proxies (sequential frames
/// at ½ resolution). Run with `RAYON_NUM_THREADS=1` so wall time ≈ CPU time:
/// `cargo test --release -p filmcraft-engine proxy_playback_perf_4k -- --ignored --nocapture`.
#[test]
#[ignore = "benchmark: 4K fixture via ffmpeg"]
fn proxy_playback_perf_4k() {
    let Some(ffmpeg) = filmcraft_testkit::oracle::ffmpeg_or_skip("proxy_playback_perf_4k") else { return };
    let out = filmcraft_testkit::fixtures_dir("proxies").join("uhd_h264.mp4");
    let src = filmcraft_testkit::fixtures::generate(&out, |tmp| {
        std::process::Command::new(&ffmpeg)
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=3840x2160:rate=24:duration=2",
                "-c:v",
                "libx264",
                "-preset",
                "fast",
                "-pix_fmt",
                "yuv420p",
                "-g",
                "48",
            ])
            .arg(tmp)
            .status()
            .is_ok_and(|s| s.success())
    })
    .expect("fixture");
    let dir = tmp_dir("proxy-perf");
    let media = dir.join("uhd.mp4");
    std::fs::copy(&src, &media).unwrap();
    let (mut s, items, _) = session_with(&[&media]);
    let n = 24;
    // (decode ms/frame as the GPU playback path pays it, CPU composite ms/frame at ½ and ¼)
    let measure = |s: &mut Session| {
        let rate = s.sequence_rate();
        let src = s.source(items[0]).unwrap();
        let _ = src.video_frame(filmcraft_media::FrameRequest { time: rate.tick_of(0), scale: 0.5 });
        let t0 = std::time::Instant::now();
        for f in 1..n {
            let _ = src.video_frame(filmcraft_media::FrameRequest { time: rate.tick_of(f), scale: 0.5 }).unwrap();
        }
        let decode = t0.elapsed().as_secs_f64() * 1000.0 / (n - 1) as f64;
        let mut comp = [0.0; 2];
        for (k, scale) in [0.5f32, 0.25].into_iter().enumerate() {
            s.media.clear();
            frame_rgba(s, 0, scale);
            let t0 = std::time::Instant::now();
            for f in 1..n {
                frame_rgba(s, f, scale);
            }
            comp[k] = t0.elapsed().as_secs_f64() * 1000.0 / (n - 1) as f64;
        }
        (decode, comp[0], comp[1])
    };
    let full = measure(&mut s);
    eprintln!("4K H.264, full res: decode {:.1} ms/frame; CPU composite {:.1} ms/frame at 1/2, {:.1} at 1/4", full.0, full.1, full.2);
    for preset in ["prores_proxy_quarter", "h264_quarter"] {
        let t0 = std::time::Instant::now();
        s.execute("media.createProxies", json!({"items": [items[0].0], "preset": preset, "wait": true})).unwrap();
        let make = t0.elapsed().as_secs_f64();
        s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
        let px = measure(&mut s);
        s.execute("media.toggleProxies", json!({"enabled": false})).unwrap();
        eprintln!(
            "{preset} proxy (made in {make:.1}s): decode {:.1} ms/frame ({:.1}x less); CPU composite {:.1} ms/frame at 1/2 ({:.1}x less), {:.1} at 1/4 ({:.1}x less)",
            px.0,
            full.0 / px.0,
            px.1,
            full.1 / px.1,
            px.2,
            full.2 / px.2
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Render previews are cached by content and reused whether proxies are on or off, so they are
/// always rendered from full-resolution media (like export).
#[test]
fn render_previews_ignore_proxies() {
    let root = tmp_dir("proxy-previews");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let other = root.join("other.mp4");
    make_movie(&other, DemoScene::Plasma, W / 4, H / 4, 12);
    let (mut s, items, _) = session_with(&[&a]);
    add_effects(&mut s);
    let full = frame_rgba(&mut s, 4, 1.0);
    s.execute("media.attachProxies", json!({"item": items[0].0, "path": other.to_string_lossy()})).unwrap();
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    s.execute("sequence.renderInToOut", json!({"wait": true})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    let f = s.previews.frame(&s.media, &s.project, seq, 4, 1.0).expect("frame 4 has a preview");
    let q = psnr(&f.to_rgba8(), &full.2);
    assert!(q > 30.0, "preview rendered from full-resolution media, not the (different) proxy: {q:.1} dB");
    let _ = std::fs::remove_dir_all(&root);
}

/// An Insta360 recording (`VID_…_00_<n>`) and the camera's copy beside it (`LRV_…_01_<n>.lrv`,
/// other pictures, a quarter of the size, `short` frames shorter), in a fresh folder.
fn camera_pair(name: &str, short: i64) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let root = tmp_dir(name);
    let vid = root.join("VID_20260912_214043_00_087.mp4");
    make_movie(&vid, DemoScene::Aurora, 256, 128, 24);
    let tmp = root.join("lrv.mp4");
    make_movie(&tmp, DemoScene::Plasma, 64, 32, 24 - short);
    let lrv = root.join("LRV_20260912_214043_01_087.lrv");
    std::fs::rename(&tmp, &lrv).unwrap();
    // a copy of another recording: not this one's
    make_movie(&root.join("LRV_20260912_214043_01_088.lrv"), DemoScene::Plasma, 64, 32, 24);
    (root, vid, lrv)
}

#[test]
fn an_insta360_recording_comes_in_with_the_cameras_own_proxy() {
    // (the camera's copy ends two frames before its recording)
    let (root, vid, lrv) = camera_pair("camera-proxy", 2);
    let mut s = Session::default();
    let before = s.history.undo.len();
    let r = s.execute("file.import", json!({"paths": [vid.to_string_lossy()]})).unwrap();
    let item = filmcraft_project::ItemId(r["items"][0].as_u64().unwrap());
    assert_eq!(r["proxies"][0]["path"], lrv.to_string_lossy().as_ref(), "{r}");
    let m = s.project.item(item).unwrap().as_media().unwrap();
    assert_eq!(m.proxy, Some(filmcraft_project::MediaRef::File { path: lrv.to_string_lossy().into_owned() }));
    // one undo step takes the item and its proxy away
    assert_eq!(s.history.undo.len(), before + 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.item(item).is_none());
    s.execute("edit.redo", json!({})).unwrap();
    // as 360° media, the analyses read the small copy; a sharp still the recording itself
    s.execute("media.vrProperties", json!({"items": [item.0], "projection": "dualFisheye"})).unwrap();
    let small = crate::vr360::analysis_view(&s, item).unwrap().info().video.clone().unwrap();
    let full = crate::vr360::panorama_view(&s, item, true).unwrap().info().video.clone().unwrap();
    assert!(small.width * 2 < full.width, "{} vs {}", small.width, full.width);
    let f = s.execute("media.frame", json!({"item": item.0, "maxSide": 16})).unwrap();
    assert_eq!(f["width"], 16);
    let f = s.execute("media.frame", json!({"item": item.0, "maxSide": full.width})).unwrap();
    assert_eq!(f["width"], full.width, "{f}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_camera_copy_that_does_not_fit_is_left_alone() {
    // far too short: not attached, and the import still works
    let (root, vid, _) = camera_pair("camera-proxy-short", 8);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [vid.to_string_lossy()]})).unwrap();
    assert!(r.get("proxies").is_none(), "{r}");
    let item = filmcraft_project::ItemId(r["items"][0].as_u64().unwrap());
    assert!(s.project.item(item).unwrap().as_media().unwrap().proxy.is_none());
    // a proxy of another shape is not read for the panorama (its lenses would be elsewhere)
    let wide = root.join("wide.mp4");
    make_movie(&wide, DemoScene::Plasma, 96, 32, 24);
    s.execute("media.attachProxies", json!({"item": item.0, "path": wide.to_string_lossy()})).unwrap();
    s.execute("media.vrProperties", json!({"items": [item.0], "projection": "dualFisheye"})).unwrap();
    let a = crate::vr360::analysis_view(&s, item).unwrap().info().video.clone().unwrap();
    let full = crate::vr360::panorama_view(&s, item, true).unwrap().info().video.clone().unwrap();
    assert_eq!(a.width, full.width);
    // names that are not a recording and its copy
    for (main, other) in [("clip.mp4", "LRV_20260912_214043_01_087.lrv"), ("VID_20260912_214043_00_087.mov", "LRV_20260912_214043_01_087.lrv")] {
        let d = tmp_dir("camera-proxy-names");
        std::fs::write(d.join(main), b"x").unwrap();
        std::fs::write(d.join(other), b"x").unwrap();
        assert!(crate::insta360::camera_proxy(&s, &d.join(main).to_string_lossy()).is_none(), "{main}");
        let _ = std::fs::remove_dir_all(&d);
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A project can overstate a clip's duration; the generated proxy is as long as the opened source and still attaches,
/// and the progress total counts the frames actually written.
#[test]
fn generated_proxy_attaches_when_the_stored_duration_is_too_long() {
    let root = tmp_dir("proxy-overstated");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let real = s.project.item(items[0]).unwrap().as_media().unwrap().info.duration;
    std::sync::Arc::make_mut(&mut s.project).item_mut(items[0]).unwrap().as_media_mut().unwrap().info.duration = real + real;
    let r = s.execute("media.createProxies", json!({"items": [items[0].0], "preset": "prores_proxy_half", "wait": true})).unwrap();
    let id = r["job"]["job"].as_u64().or_else(|| r["job"].as_u64()).unwrap_or_else(|| panic!("{r}"));
    let job = s.jobs.iter().find(|j| j.id == id).unwrap();
    let (total, done) = (job.progress.total.load(std::sync::atomic::Ordering::Relaxed), job.progress.done.load(std::sync::atomic::Ordering::Relaxed));
    assert!(total <= done + 1, "total {total} counts frames beyond the {done} written");
    let proxy = &s.project.item(items[0]).unwrap().as_media().unwrap().proxy;
    assert!(matches!(proxy, Some(filmcraft_project::MediaRef::File { .. })), "proxy not attached: {proxy:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// An output made from a file the item no longer is (relinked or refreshed while the job ran) is not applied.
#[test]
fn an_item_changed_since_the_job_started_is_not_the_same_source() {
    let root = tmp_dir("proxy-changed");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let clip = s.project.item(items[0]).unwrap().as_media().unwrap().clone();
    let started = vec![(items[0], a.to_string_lossy().into_owned(), clip.info.duration)];
    assert!(crate::proxies::unchanged_since_start(&s.project, items[0], &started));
    std::sync::Arc::make_mut(&mut s.project).item_mut(items[0]).unwrap().as_media_mut().unwrap().info.duration = clip.info.duration + clip.info.duration;
    assert!(!crate::proxies::unchanged_since_start(&s.project, items[0], &started));
    let _ = std::fs::remove_dir_all(&root);
}

/// A job that finishes after another project was installed must not apply its outputs: its item ids
/// may name unrelated items there.
#[test]
fn a_finished_job_of_a_replaced_project_applies_nothing() {
    let root = tmp_dir("proxy-epoch");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::OceanSunset, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let before = s.project.item(items[0]).unwrap().as_media().unwrap().media.clone();
    let out = root.join("copy.mov");
    make_movie(&out, DemoScene::Aurora, W, H, 12);
    let pending = |epoch| crate::proxies::PendingJob {
        job: u64::MAX,
        on_done: crate::proxies::OnDone::ReplaceMedia,
        outputs: std::sync::Arc::new(std::sync::Mutex::new(vec![(items[0], out.to_string_lossy().into_owned())])),
        source_durations: Default::default(),
        started_from: Vec::new(),
        epoch,
    };
    s.media_jobs.push(pending(s.document_epoch.wrapping_sub(1)));
    crate::proxies::poll(&mut s);
    assert_eq!(s.project.item(items[0]).unwrap().as_media().unwrap().media, before, "a stale job changed the project");
    // the same job of the current project does apply
    s.media_jobs.push(pending(s.document_epoch));
    crate::proxies::poll(&mut s);
    assert_ne!(s.project.item(items[0]).unwrap().as_media().unwrap().media, before);
}

/// What Create Proxies makes of `item` at half size: the proxy's frame size, its sound (channels
/// and sample rate) if it has any, and the picture of its middle frame.
fn proxy_made(s: &mut Session, item: filmcraft_project::ItemId) -> ((u32, u32), Option<(u32, u32)>, Vec<u8>) {
    let r = s.execute("media.createProxies", json!({"items": [item.0], "preset": "prores_proxy_half", "wait": true})).unwrap();
    let out = r["outputs"][0]["path"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    let proxy = crate::media_pool::MediaPool::default().open_file(&out, s.services.as_ref()).unwrap();
    let info = proxy.info();
    let v = info.video.as_ref().unwrap_or_else(|| panic!("{out}: the proxy has no picture"));
    let frame = proxy.video_frame(filmcraft_media::FrameRequest { time: v.frame_rate.tick_of(6), scale: 1.0 }).unwrap();
    ((v.width, v.height), info.audio().map(|a| (a.channels, a.sample_rate)), frame.to_rgba8())
}

/// A project can store another description of a file than the file it reads (a file replaced
/// while its project was closed). A proxy is made from the file it encodes, as the proxy of a
/// project that describes the file truly is: at its size, with its pictures unstretched and with
/// its sound. A pixel aspect set in Interpret Footage still decides the frame the pictures are made
/// in, so they are as unstretched as without it. Ported from upstream FilmCraft b6a140174 (#6146).
#[test]
fn a_proxy_is_made_from_its_file_whatever_the_project_stores_of_it() {
    let root = tmp_dir("proxy-stored-info");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let truly = proxy_made(&mut s, item);
    assert_eq!(truly.0, (W / 2, H / 2), "the premise: a proxy at half size");
    assert!(truly.1.is_some(), "the premise: a proxy of a truly described file keeps its sound");
    let file = s.project.item(item).unwrap().as_media().unwrap().clone();
    // what a project can store of a file that another has replaced since
    let stored: [(&str, fn(&mut filmcraft_project::MediaClip)); 3] = [
        ("another size, pixel aspect and sound", |m| {
            let v = m.info.video.as_mut().unwrap();
            (v.width, v.height, v.par) = (2 * v.width, 2 * v.height, (4, 3));
            let a = &mut m.info.audio_streams[0];
            (a.channels, a.sample_rate) = (6, 44_100);
        }),
        ("no sound", |m| m.info.audio_streams.clear()),
        ("another pixel aspect, and one set in Interpret Footage", |m| {
            m.info.video.as_mut().unwrap().par = (3, 2);
            m.interpret.par = Some((4, 3));
        }),
    ];
    for (name, store) in stored {
        let mut p = (*s.project).clone();
        let m = p.item_mut(item).and_then(|i| i.as_media_mut()).unwrap();
        (m.info, m.interpret) = (file.info.clone(), file.interpret.clone());
        store(m);
        s.project = std::sync::Arc::new(p);
        let (size, sound, picture) = proxy_made(&mut s, item);
        assert_eq!((size, sound), (truly.0, truly.1), "{name}: the proxy's size and sound are its file's");
        let q = psnr(&picture, &truly.2);
        assert!(q > 40.0, "{name}: the proxy's pictures are its file's, unstretched: {q:.1} dB");
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// The proxy `item` has attached, if any.
fn proxy_of(s: &Session, item: filmcraft_project::ItemId) -> Option<filmcraft_project::MediaRef> {
    s.project.item(item).unwrap().as_media().unwrap().proxy.clone()
}

/// Whether `text` names `item` and says it has no video.
fn says_no_video(s: &Session, item: filmcraft_project::ItemId, text: &str) -> bool {
    text.contains(&s.project.item(item).unwrap().name) && text.contains("no video")
}

/// A project can describe a file as a movie after a sound file has replaced it. Here the sound
/// file's item stores the movie's description. Create Proxies makes a proxy of the file an item
/// opens, so it skips that item and says why, and the movie beside it gets its proxy. A proxy
/// attached by hand is still checked against what the project stores of its item: a sound file of
/// its stored length is refused as the proxy of either item. Ported from upstream FilmCraft
/// 395c7af6e (#6146).
#[test]
fn create_proxies_skips_an_item_whose_file_has_no_video_and_proxies_the_rest() {
    use filmcraft_project::{ItemId, MediaRef};
    let root = tmp_dir("proxy-file-without-video");
    let (movie_file, sound_file) = (root.join("a.mov"), root.join("b.wav"));
    make_movie(&movie_file, DemoScene::Aurora, W, H, 12);
    crate::media_test_util::write_wav(&sound_file, 1.0);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [movie_file.to_string_lossy(), sound_file.to_string_lossy()]})).unwrap();
    let [movie, sound] = [0, 1].map(|k| ItemId(r["items"][k].as_u64().unwrap_or_else(|| panic!("{r}"))));
    let described = s.project.item(movie).unwrap().as_media().unwrap().info.clone();
    std::sync::Arc::make_mut(&mut s.project).item_mut(sound).unwrap().as_media_mut().unwrap().info = described.clone();
    let r = s.execute("media.createProxies", json!({"items": [movie.0, sound.0], "preset": "prores_proxy_half", "wait": true})).unwrap();
    let outputs = r["outputs"].as_array().unwrap_or_else(|| panic!("{r}"));
    let made = outputs.iter().find(|o| o["item"] == json!(movie.0)).and_then(|o| o["path"].as_str()).unwrap_or_else(|| panic!("{r}"));
    assert_eq!(proxy_of(&s, movie), Some(MediaRef::File { path: made.to_string() }), "the movie gets its proxy: {r}");
    assert_eq!(proxy_of(&s, sound), None, "the sound file gets none: {r}");
    assert!(outputs.iter().all(|o| o["item"] != json!(sound.0)), "no proxy of the sound file is made: {r}");
    let skipped = r["skipped"].as_array().unwrap_or_else(|| panic!("{r}"));
    let said = skipped.iter().any(|k| k["item"] == json!(sound.0) && k["reason"].as_str().is_some_and(|why| says_no_video(&s, sound, why)));
    assert!(said, "the sound file's item is skipped, and the reason says it has no video: {r}");
    let same_length = root.join("same length.wav");
    crate::media_test_util::write_wav(&same_length, described.duration.seconds() as f32);
    for item in [movie, sound] {
        let attached = proxy_of(&s, item);
        let e = s.execute("media.attachProxies", json!({"item": item.0, "path": same_length.to_string_lossy()})).unwrap_err().to_string();
        assert!(e.contains("no video"), "{e}");
        assert_eq!(proxy_of(&s, item), attached, "the item keeps its proxy");
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// Ingest's Transcode writes a movie file for each item it takes, so it takes an item by the file
/// it opens: a sound file the project describes as a movie gets no transcode, and no sound is
/// written under a movie file's name. Ported from upstream FilmCraft 28b1a8006 (#6146).
#[test]
fn ingest_transcode_takes_no_item_whose_file_has_no_video() {
    use filmcraft_project::ItemId;
    let root = tmp_dir("ingest-transcode-without-video");
    let (movie_file, sound_file) = (root.join("a.mov"), root.join("b.wav"));
    make_movie(&movie_file, DemoScene::Aurora, W, H, 12);
    crate::media_test_util::write_wav(&sound_file, 1.0);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [movie_file.to_string_lossy(), sound_file.to_string_lossy()]})).unwrap();
    let [movie, sound] = [0, 1].map(|k| ItemId(r["items"][k].as_u64().unwrap_or_else(|| panic!("{r}"))));
    let described = s.project.item(movie).unwrap().as_media().unwrap().info.clone();
    std::sync::Arc::make_mut(&mut s.project).item_mut(sound).unwrap().as_media_mut().unwrap().info = described;
    let dest = root.join("Ingested");
    s.execute("project.ingestSettings", json!({"enabled": true, "action": "transcode", "destination": dest.to_string_lossy(), "preset": "prores_proxy_half"}))
        .unwrap();
    let r = crate::proxies::ingest(&mut s, &[sound], false).unwrap();
    assert_eq!(r["job"], json!(null), "no transcode is started of the sound file: {r}");
    let written = std::fs::read_dir(&dest).map_or(0, |d| d.count());
    assert_eq!(written, 0, "nothing is written for it");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// An `item` / `items` that is given but is not an item id is refused: it never detaches the
/// proxies of the Project panel's selection. Ported from upstream FilmCraft 1042c981c (#6492).
#[test]
fn detach_proxies_refuses_an_unreadable_item_instead_of_using_the_selection() {
    let root = tmp_dir("proxy-detach-unreadable");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let other = root.join("other.mp4");
    make_movie(&other, DemoScene::Plasma, W / 4, H / 4, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    s.execute("media.attachProxies", json!({"item": item.0, "path": other.to_string_lossy()})).unwrap();
    s.state.project_selection = vec![item];
    for bad in [json!({"item": [item.0]}), json!({"items": item.0.to_string()}), json!({"items": []}), json!({"item": item.0, "items": [item.0]})] {
        let e = s.execute("media.detachProxies", bad.clone()).unwrap_err().to_string();
        assert!(e.contains("`item"), "{bad}: the error names the key: {e}");
        assert!(proxy_of(&s, item).is_some(), "{bad} detached the selection's proxy");
    }
    // with no target, the selection's proxy is detached, as before
    s.execute("media.detachProxies", json!({})).unwrap();
    assert_eq!(proxy_of(&s, item), None);
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}
