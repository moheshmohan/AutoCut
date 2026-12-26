use serde_json::json;

use crate::Session;
use filmcraft_project::ClipId;
use filmcraft_time::{TICKS_PER_SECOND, Tick};

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

#[test]
fn captions_import_edit_export_and_burn_in() {
    let dir = std::env::temp_dir().join(format!("fc-cap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let srt = dir.join("talk.srt");
    std::fs::write(
        &srt,
        "\u{feff}1\r\n00:00:00,500 --> 00:00:02,000\r\nHello there\r\n\r\n2\r\n00:00:02,500 --> 00:00:04,000\r\nSecond line\r\nwith two rows\r\n",
    )
    .unwrap();
    let mut s = demo();
    let r = s.execute("file.import", json!({"paths": [srt.to_string_lossy()]})).unwrap();
    assert_eq!(r["documents"][0]["captions"], 2, "{r}");
    let q = s.active_sequence().unwrap();
    let rate = q.settings.frame_rate;
    let tr = q.caption_tracks[0].clone();
    assert_eq!(tr.name, "talk");
    assert_eq!(tr.captions[0].start, rate.snap_nearest(Tick(TICKS_PER_SECOND / 2)), "snapped to frames");
    let first = tr.captions[0].id;
    let second = tr.captions[1].id;

    // edit text, split, merge, trim, move, add at playhead, delete — each one undoable
    s.execute("captions.setText", json!({"caption": first.0, "text": "Hi!", "speaker": "Ann"})).unwrap();
    let split_at = rate.tick_of(rate.frame_at(tr.captions[1].start) + 10);
    let r = s.execute("captions.split", json!({"caption": second.0, "time": split_at.0})).unwrap();
    let right = ClipId(r["captions"][0].as_u64().unwrap());
    assert_eq!(s.active_sequence().unwrap().caption_tracks[0].captions.len(), 3);
    s.execute("captions.merge", json!({"captions": [second.0, right.0]})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks[0].captions.len(), 2);
    s.execute("captions.trim", json!({"caption": second.0, "edge": "out", "deltaFrames": 12})).unwrap();
    s.execute("captions.move", json!({"captions": [second.0], "deltaFrames": 24})).unwrap();
    s.execute("playhead.set", json!({"seconds": 8.0})).unwrap();
    let r = s.execute("captions.add", json!({"text": "Added"})).unwrap();
    let added = ClipId(r["caption"].as_u64().unwrap());
    assert_eq!(s.state.caption_selection, vec![added]);
    s.execute("edit.clear", json!({})).unwrap();
    assert!(s.active_sequence().unwrap().find_caption(added).is_none(), "Clear deletes selected captions");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.active_sequence().unwrap().find_caption(added).is_some());
    let list = s.execute("captions.list", json!({})).unwrap();
    assert_eq!(list["tracks"][0]["captions"][0]["text"], "Hi!");
    assert_eq!(list["tracks"][0]["captions"][0]["speaker"], "Ann");
    s.active_sequence().unwrap().check().unwrap();

    // export in four formats and read back: same texts
    for ext in ["srt", "vtt", "scc", "ass"] {
        let path = dir.join(format!("out.{ext}")).to_string_lossy().to_string();
        let r = s.execute("captions.export", json!({"path": path})).unwrap();
        assert_eq!(r["captions"], 3, "{ext}: {r}");
        let back = filmcraft_captions::parse(&std::fs::read(&path).unwrap(), filmcraft_captions::Format::from_name(ext).unwrap()).unwrap();
        let texts: Vec<String> = back.cues.iter().map(|c| filmcraft_project::plain_text(&c.text)).collect();
        assert_eq!(texts.len(), 3, "{ext}");
        assert_eq!(texts[0], "Hi!", "{ext}");
    }

    // the program renders captions; hiding the track removes them
    s.execute("playhead.set", json!({"seconds": 1.0})).unwrap();
    let with = s.render_program(0.25).unwrap();
    s.execute("captions.hideAll", json!({})).unwrap();
    let without = s.render_program(0.25).unwrap();
    let diff = with.px.iter().zip(&without.px).filter(|(a, b)| (*a - *b).abs() > 0.05).count();
    assert!(diff > 200, "captions change the picture ({diff} samples)");
    let half = with.w * 4 * (with.h / 2);
    let top_diff = with.px[..half].iter().zip(&without.px[..half]).filter(|(a, b)| (*a - *b).abs() > 0.05).count();
    assert_eq!(top_diff, 0, "bottom-anchored captions stay in the lower half");
    s.execute("captions.showAll", json!({})).unwrap();
    let plan = filmcraft_render::plan::plan_frame(
        &s.project,
        s.state.active_sequence.unwrap(),
        s.playhead(),
        filmcraft_render::RenderOptions { scale: 0.25, captions: true, ..Default::default() },
        &s.media.provider(s.project.clone(), s.services.clone()),
    );
    let cpu = filmcraft_render::plan::execute_cpu(&plan);
    let pd = cpu.px.iter().zip(&with.px).filter(|(a, b)| (*a - *b).abs() > 0.02).count();
    assert!(pd < cpu.px.len() / 200, "the GPU plan matches the CPU render ({pd})");

    // save/open keeps caption tracks
    let proj = dir.join("cap.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": proj})).unwrap();
    let before = s.active_sequence().unwrap().caption_tracks.clone();
    s.execute("file.open", json!({"path": proj})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks, before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn caption_track_follows_sync_locked_insert() {
    let mut s = demo();
    s.execute("captions.newTrack", json!({"format": "CEA-608"})).unwrap();
    s.execute("playhead.set", json!({"seconds": 4.0})).unwrap();
    s.execute("captions.add", json!({"text": "later"})).unwrap();
    let start = s.active_sequence().unwrap().caption_tracks[0].captions[0].start;
    let item = s.project.items.values().find(|i| i.as_media().is_some_and(|m| m.info.has_video())).unwrap().id;
    s.execute("source.open", json!({"item": item.0})).unwrap();
    s.execute("playhead.set", json!({"seconds": 0.0})).unwrap();
    s.execute("source.insert", json!({})).unwrap();
    let after = s.active_sequence().unwrap().caption_tracks[0].captions[0].start;
    assert!(after > start, "caption moved right with the insert");
    s.active_sequence().unwrap().check().unwrap();
}

#[test]
fn caption_commands_need_tracks_and_navigate() {
    let mut s = demo();
    assert!(s.execute("captions.split", json!({})).is_err(), "disabled without captions");
    for (sec, text) in [(1.0, "one"), (3.0, "two"), (6.0, "three")] {
        s.execute("playhead.set", json!({"seconds": sec})).unwrap();
        s.execute("captions.add", json!({"text": text, "durationSeconds": 1.0})).unwrap();
    }
    s.execute("playhead.set", json!({"seconds": 0.0})).unwrap();
    s.execute("captions.next", json!({})).unwrap();
    s.execute("captions.next", json!({})).unwrap();
    let id = s.state.caption_selection[0];
    assert_eq!(s.active_sequence().unwrap().find_caption(id).unwrap().1.text, "two");
    s.execute("captions.previous", json!({})).unwrap();
    let id = s.state.caption_selection[0];
    assert_eq!(s.active_sequence().unwrap().find_caption(id).unwrap().1.text, "one");
    s.execute("captions.setStyle", json!({"color": "#ffff00", "anchor": "top", "size": 40})).unwrap();
    let st = &s.active_sequence().unwrap().caption_tracks[0].style;
    assert_eq!(st.color, [255, 255, 0, 255]);
    assert!(s.execute("captions.setStyle", json!({"anchor": "sideways"})).is_err());
    s.execute("captions.setTimes", json!({"caption": id.0, "startSeconds": 0.5, "endSeconds": 2.5})).unwrap();
    assert!(s.execute("captions.setTimes", json!({"caption": id.0, "endSeconds": 3.5})).is_err(), "would overlap `two`");
    s.execute("captions.deleteTrack", json!({"track": "C1"})).unwrap();
    assert!(s.active_sequence().unwrap().caption_tracks.is_empty());
}

#[test]
fn caption_list_track_filter_never_falls_back_to_every_track() {
    let mut s = demo();
    s.execute("captions.newTrack", json!({})).unwrap();
    s.execute("captions.newTrack", json!({})).unwrap();
    let all = s.execute("captions.list", json!({})).unwrap();
    let ids: Vec<u64> = all["tracks"].as_array().unwrap().iter().map(|t| t["id"].as_u64().unwrap()).collect();
    assert_eq!(ids.len(), 2, "{all}");
    for (i, id) in ids.iter().enumerate() {
        for sel in [json!(id), json!(format!("C{}", i + 1))] {
            let r = s.execute("captions.list", json!({"track": sel})).unwrap();
            let got: Vec<u64> = r["tracks"].as_array().unwrap().iter().map(|t| t["id"].as_u64().unwrap()).collect();
            assert_eq!(got, vec![*id], "{sel}");
        }
    }
    let missing = ids.iter().max().unwrap() + 999;
    for sel in [json!(missing), json!("C3"), json!("C0"), json!("nope")] {
        assert!(s.execute("captions.list", json!({"track": sel})).is_err(), "{sel} names no caption track");
    }
}

#[test]
fn ass_import_sets_the_track_style_and_round_trips() {
    let dir = std::env::temp_dir().join(format!("fc-cap-ass-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ass = dir.join("anime.ass");
    std::fs::write(
        &ass,
        "\u{feff}[Script Info]\r\nScriptType: v4.00+\r\nPlayResX: 1920\r\nPlayResY: 1080\r\n\r\n[V4+ Styles]\r\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\r\nStyle: Default,Noto Sans,64,&H0000FFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,3,0,2,40,40,60,1\r\n\r\n[Events]\r\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\nDialogue: 0,0:00:00.50,0:00:02.00,Default,Ann,0,0,0,,Hello {\\i1}there{\\i0}\\Nfriend\r\nDialogue: 0,0:00:02.50,0:00:04.00,Default,,0,0,0,,{\\an8}On top\r\n",
    )
    .unwrap();
    // File ▸ Import detects it, like the other caption formats
    let mut s = demo();
    let undo_before = s.history.undo.len();
    let r = s.execute("file.import", json!({"paths": [ass.to_string_lossy()]})).unwrap();
    assert_eq!(r["documents"][0]["captions"], 2, "{r}");
    let tr = s.active_sequence().unwrap().caption_tracks[0].clone();
    assert_eq!(tr.name, "anime");
    assert_eq!((tr.style.font.as_str(), tr.style.size, tr.style.color, tr.style.background), ("Noto Sans", 64.0, [255, 255, 0, 255], false));
    assert_eq!(tr.captions[0].text, "Hello <i>there</i>\nfriend");
    assert_eq!(tr.captions[0].speaker.as_deref(), Some("Ann"));
    assert_eq!(tr.captions[1].settings, "line:5.56% align:center");
    // one undo step takes it back
    assert_eq!(s.history.undo.len(), undo_before + 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.active_sequence().unwrap().caption_tracks.is_empty());
    // captions.import too, then export as ASS and read it back
    s.execute("captions.import", json!({"path": ass.to_string_lossy()})).unwrap();
    let out = dir.join("out.ass").to_string_lossy().to_string();
    let r = s.execute("captions.export", json!({"path": out})).unwrap();
    assert_eq!(r["captions"], 2, "{r}");
    let back = filmcraft_captions::parse(&std::fs::read(&out).unwrap(), filmcraft_captions::Format::Ass).unwrap();
    assert_eq!(back.cues[0].text, "Hello <i>there</i>\nfriend");
    assert_eq!(back.cues[1].settings, "line:5.56% align:center");
    assert_eq!(back.style.map(|st| (st.font, st.size)), Some(("Noto Sans".to_string(), 64.0)));
    // a file that is not a script is refused with an error, never a panic
    let bad = dir.join("bad.ass");
    std::fs::write(&bad, "this is not a script").unwrap();
    assert!(s.execute("captions.import", json!({"path": bad.to_string_lossy()})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

fn caption_spans(s: &Session) -> Vec<(f64, f64, String)> {
    let secs = |t: Tick| (t.seconds() * 10.0).round() / 10.0; // the demo sequence snaps to 23.976 fps frames
    s.active_sequence().unwrap().caption_tracks[0].captions.iter().map(|c| (secs(c.start), secs(c.end()), c.text.clone())).collect()
}

#[test]
fn captions_duplicate_copies_and_overwrites() {
    let mut s = demo();
    for (sec, text) in [(1.0, "one"), (3.0, "two")] {
        s.execute("playhead.set", json!({"seconds": sec})).unwrap();
        s.execute("captions.add", json!({"text": text, "durationSeconds": 1.0})).unwrap();
    }
    let one = s.active_sequence().unwrap().caption_tracks[0].captions[0].id;
    // Option-drag: a copy 5 s later, the original stays; the copy is selected
    let r = s.execute("captions.duplicate", json!({"captions": [one.0], "delta": 5 * TICKS_PER_SECOND})).unwrap();
    assert_eq!(caption_spans(&s), vec![(1.0, 2.0, "one".into()), (3.0, 4.0, "two".into()), (6.0, 7.0, "one".into())]);
    assert_eq!(s.state.caption_selection.len(), 1);
    assert_eq!(r["captions"][0].as_u64(), Some(s.state.caption_selection[0].0));
    // a copy dropped half over `two` overwrites that half
    s.execute("captions.duplicate", json!({"captions": [one.0], "delta": TICKS_PER_SECOND * 3 / 2})).unwrap();
    assert_eq!(caption_spans(&s)[1..3], [(2.5, 3.5, "one".into()), (3.5, 4.0, "two".into())]);
    // never before zero; zero delta is nothing
    s.execute("captions.duplicate", json!({"captions": [one.0], "delta": -100 * TICKS_PER_SECOND})).unwrap();
    assert_eq!(caption_spans(&s)[0], (0.0, 1.0, "one".into()));
    assert!(s.execute("captions.duplicate", json!({"captions": [one.0], "delta": 0})).is_err());
    assert!(s.execute("captions.duplicate", json!({"captions": [one.0]})).is_err(), "needs a delta");
    assert!(s.execute("captions.duplicate", json!({"captions": [], "delta": TICKS_PER_SECOND})).is_err(), "needs a caption");
    let before = s.active_sequence().unwrap().caption_tracks[0].captions.len();
    s.execute("captions.duplicate", json!({"captions": [one.0, one.0], "delta": 20 * TICKS_PER_SECOND})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks[0].captions.len(), before + 1, "a caption named twice is copied once");
    s.active_sequence().unwrap().check().unwrap();
}

#[test]
fn captions_copy_cut_and_paste() {
    let mut s = demo();
    // Copy / Paste with only captions selected copies captions, pasted at the playhead
    s.execute("playhead.set", json!({"seconds": 1.0})).unwrap();
    s.execute("captions.add", json!({"text": "hi", "durationSeconds": 1.0})).unwrap();
    assert!(s.state.selection.is_empty());
    assert_eq!(s.execute("edit.copy", json!({})).unwrap()["copied"], 1);
    s.execute("playhead.set", json!({"seconds": 10.0})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(caption_spans(&s), vec![(1.0, 2.0, "hi".into()), (10.0, 11.0, "hi".into())]);
    assert!((s.playhead().seconds() - 11.0).abs() < 0.05, "the playhead moves past the paste");
    // Cut takes it away and Paste puts it back
    s.execute("edit.cut", json!({})).unwrap();
    assert_eq!(caption_spans(&s), vec![(1.0, 2.0, "hi".into())]);
    s.execute("playhead.set", json!({"seconds": 4.0})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(caption_spans(&s)[1], (4.0, 5.0, "hi".into()));
    // copying clips afterwards makes Paste place clips again, not captions
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    assert!(s.state.caption_clipboard.is_empty() && !s.state.clipboard.is_empty());
    // undo takes back a caption paste as one step
    let mut s = demo();
    s.execute("captions.add", json!({"text": "x", "durationSeconds": 1.0})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    s.execute("playhead.set", json!({"seconds": 5.0})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(caption_spans(&s).len(), 1);
}
/// The caption track language reaches TTML, and import can set it (#4025).
#[test]
fn caption_track_language_survives_import_and_ttml_export() {
    let dir = std::env::temp_dir().join(format!("fc-cap-lang-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let srt = dir.join("pt.srt");
    std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:02,000\nOlá\n").unwrap();
    let ttml = dir.join("out.ttml").to_string_lossy().to_string();
    let mut s = demo();
    let r = s.execute("captions.import", json!({"path": srt.to_string_lossy()})).unwrap();
    s.execute("captions.setTrack", json!({"track": "C1", "language": "pt-BR"})).unwrap();
    s.execute("captions.export", json!({"path": ttml, "track": "C1"})).unwrap();
    let xml = std::fs::read_to_string(&ttml).unwrap();
    assert!(xml.contains(r#"xml:lang="pt-BR""#), "{xml}");
    assert_eq!(r["language"], "en", "an SRT says nothing of its language: {r}");
    // import takes a language, and a TTML file brings its own
    let r = s.execute("captions.import", json!({"path": srt.to_string_lossy(), "language": "es-419"})).unwrap();
    assert_eq!(r["language"], "es-419");
    let r = s.execute("captions.import", json!({"path": ttml})).unwrap();
    assert_eq!(r["language"], "pt-BR");
    let list = s.execute("captions.list", json!({})).unwrap();
    let langs: Vec<&str> = list["tracks"].as_array().unwrap().iter().map(|t| t["language"].as_str().unwrap()).collect();
    assert_eq!(langs, ["pt-BR", "es-419", "pt-BR"], "new tracks go on top: {list}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// SCC and MCC exports count their time codes from the sequence's start timecode (its label, so
/// 01:00:00:00 at 25 fps is 01:00:00;00 or 01:00:00:00 at 29.97), and importing such a file into
/// the sequence puts the captions back where they were.
#[test]
fn scc_and_mcc_time_codes_count_from_the_sequence_start_timecode() {
    let dir = std::env::temp_dir().join(format!("fc-cap-tc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let srt = dir.join("tc.srt");
    std::fs::write(&srt, "1\n00:00:02,000 --> 00:00:04,000\nFirst\n\n2\n00:00:05,000 --> 00:00:06,000\nSecond\n").unwrap();
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "TC", "fps": 25, "width": 16, "height": 16, "video": 1, "audio": 0})).unwrap();
    s.execute("captions.import", json!({"path": srt.to_string_lossy()})).unwrap();
    let starts = |s: &Session| -> Vec<Tick> { s.active_sequence().unwrap().caption_tracks[0].captions.iter().map(|c| c.start).collect() };
    let original = starts(&s);
    let first_label = |path: &str| -> String {
        let text = std::fs::read_to_string(path).unwrap();
        text.lines().find_map(|l| l.split_once('\t')).unwrap().0.to_string()
    };
    for (start_timecode, hour) in [(90_000, "01:00:0"), (0, "00:00:0")] {
        s.edit_sequence("Start Time", |q, _, _| {
            q.start_timecode = start_timecode;
            Ok(())
        })
        .unwrap();
        for ext in ["scc", "mcc"] {
            for drop_frame in [true, false] {
                let path = dir.join(format!("tc-{start_timecode}-{drop_frame}.{ext}")).to_string_lossy().to_string();
                s.execute("captions.export", json!({"path": path, "track": "C1", "dropFrame": drop_frame})).unwrap();
                let label = first_label(&path);
                assert!(label.starts_with(hour), "{ext} drop-frame {drop_frame}: {label}");
                assert_eq!(label.contains(';'), drop_frame, "{label}");
                let r = s.execute("captions.import", json!({"path": path})).unwrap();
                assert_eq!(r["fromStartTimecode"], start_timecode > 0, "{r}");
                assert_eq!(starts(&s), original, "{ext} drop-frame {drop_frame} from {start_timecode}");
                s.execute("edit.undo", json!({})).unwrap();
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `captions.export {everyFrame: true}` writes an MCC packet on every 29.97 frame to the
/// sequence's end (SDI / frame-wrapped MXF), warns when the sequence is at another rate, and is
/// refused for other formats and non-boolean values.
#[test]
fn mcc_export_can_write_a_packet_on_every_frame() {
    let dir = std::env::temp_dir().join(format!("fc-cap-every-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let srt = dir.join("every.srt");
    std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:02,000\nOne\n\n2\n00:00:09,000 --> 00:00:10,000\nTwo\n").unwrap();
    let packets = |path: &str| std::fs::read_to_string(path).unwrap().lines().filter(|l| l.contains('\t')).count();
    let frames_of = |path: &str| -> Vec<i64> {
        let text = std::fs::read_to_string(path).unwrap();
        text.lines().filter_map(|l| l.split_once('\t')).map(|(tc, _)| filmcraft_captions::scc::parse_timecode(tc).unwrap()).collect()
    };
    for (fps, warned) in [(json!(29.97), false), (json!(25), true)] {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"name": "Every", "fps": fps, "width": 16, "height": 16, "video": 1, "audio": 0})).unwrap();
        s.execute("captions.import", json!({"path": srt.to_string_lossy()})).unwrap();
        let end = s.active_sequence().unwrap().duration();
        let path = dir.join(format!("every-{warned}.mcc")).to_string_lossy().to_string();
        let r = s.execute("captions.export", json!({"path": path, "everyFrame": true})).unwrap();
        assert_eq!(r["everyFrame"], true, "{r}");
        assert_eq!(r["warnings"].as_array().unwrap().len(), usize::from(warned), "{r}");
        let rate = filmcraft_captions::mcc::RATE;
        let frames = rate.frame_at(end) + i64::from(rate.tick_of(rate.frame_at(end)) < end);
        // one packet per 29.97 frame to the end, then the last caption's erase (at its out point)
        let written = frames_of(&path);
        assert_eq!(written[..frames as usize], (0..frames).collect::<Vec<_>>()[..], "one packet per 29.97 frame to {end:?}");
        assert!(written[frames as usize..].iter().all(|&f| f >= frames) && written.len() <= frames as usize + 2, "{written:?}");
        let back = filmcraft_captions::parse(&std::fs::read(&path).unwrap(), filmcraft_captions::Format::Mcc).unwrap();
        assert_eq!(back.cues.len(), 2);
        let sparse = dir.join(format!("sparse-{warned}.mcc")).to_string_lossy().to_string();
        let r = s.execute("captions.export", json!({"path": sparse})).unwrap();
        assert!(r.get("everyFrame").is_none(), "{r}");
        assert!(packets(&sparse) < packets(&path) / 2);
        for bad in [json!({"path": dir.join("x.srt").to_string_lossy(), "everyFrame": true}), json!({"path": path, "everyFrame": "yes"})] {
            assert!(s.execute("captions.export", bad.clone()).is_err(), "{bad}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// An Entire Sequence export of an empty sequence still renders a frame, so `everyFrame` on an
/// empty caption track writes that frame's packet (upstream FilmCraft 6c329362f; before, the MCC
/// had no packet at all).
#[test]
fn mcc_export_every_frame_of_an_empty_sequence_writes_one_frame() {
    let dir = std::env::temp_dir().join(format!("fc-cap-every-empty-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("empty.mcc").to_string_lossy().to_string();
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Empty", "fps": 29.97, "width": 16, "height": 16, "video": 1, "audio": 0})).unwrap();
    s.execute("captions.newTrack", json!({})).unwrap();
    s.execute("captions.export", json!({"path": path, "everyFrame": true})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    let range = filmcraft_export::export_range(&s.project, seq, &filmcraft_export::ExportSettings::default()).unwrap();
    let rate = filmcraft_captions::mcc::RATE;
    assert_eq!(rate.frame_at(range.end() - Tick(1)) + 1, 1, "an export of the empty sequence renders one frame: {range:?}");
    let packets = std::fs::read_to_string(&path).unwrap().lines().filter(|l| l.contains('\t')).count();
    assert_eq!(packets, 1, "one packet for the one frame an export renders");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A fresh, empty data directory for one test's caption style presets.
fn preset_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("fc-caption-style-presets-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn caption_track_styles_copy_paste_and_saved_presets_are_undoable_and_persisted() {
    let dir = preset_dir("persist");
    let mut s = demo();
    s.caption_style_presets.set_dir(&dir);
    let first = s.execute("captions.newTrack", json!({"name": "First"})).unwrap()["track"].as_u64().unwrap();
    let second = s.execute("captions.newTrack", json!({"name": "Second"})).unwrap()["track"].as_u64().unwrap();
    s.execute("playhead.set", json!({"seconds": 1.0})).unwrap();
    s.execute("captions.add", json!({"track": first, "text": "Keep my timing"})).unwrap();
    s.execute("playhead.set", json!({"seconds": 4.0})).unwrap();
    s.execute("captions.add", json!({"track": second, "text": "Also keep mine"})).unwrap();
    s.execute("captions.setStyle", json!({"track": first, "font": "Inter", "size": 42.0, "color": "#22aaff", "anchor": "top"})).unwrap();
    let first_style = s.active_sequence().unwrap().caption_tracks.iter().find(|t| t.id.0 == first).unwrap().style.clone();
    let second_captions = s.active_sequence().unwrap().caption_tracks.iter().find(|t| t.id.0 == second).unwrap().captions.clone();

    s.execute("captions.copyStyle", json!({"track": first})).unwrap();
    s.execute("captions.setStyle", json!({"track": second, "size": 24.0, "anchor": "bottom"})).unwrap();
    s.execute("captions.pasteStyle", json!({"track": second})).unwrap();
    let target = s.active_sequence().unwrap().caption_tracks.iter().find(|t| t.id.0 == second).unwrap();
    assert_eq!(target.style, first_style);
    assert_eq!(target.captions, second_captions, "style paste preserves caption text and timing");
    s.execute("edit.undo", json!({})).unwrap();
    let target = s.active_sequence().unwrap().caption_tracks.iter().find(|t| t.id.0 == second).unwrap();
    assert_eq!(target.style.size, 24.0, "pasting a style is one undo step");

    s.execute("captions.stylePreset.save", json!({"track": first, "name": "Broadcast Blue"})).unwrap();
    s.execute("captions.setStyle", json!({"track": first, "size": 18.0})).unwrap();
    s.execute("captions.stylePreset.apply", json!({"track": first, "name": "Broadcast Blue"})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks.iter().find(|t| t.id.0 == first).unwrap().style, first_style);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks.iter().find(|t| t.id.0 == first).unwrap().style.size, 18.0);
    let list = s.execute("captions.stylePreset.list", json!({})).unwrap();
    assert_eq!(list["presets"][0]["name"], "Broadcast Blue");

    let mut loaded = crate::captions::CaptionStyleLibrary::default();
    loaded.set_dir(&dir);
    assert_eq!(loaded.find("Broadcast Blue"), Some(first_style));
    assert!(loaded.delete("Broadcast Blue").unwrap());
    assert!(loaded.find("Broadcast Blue").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// AutoCut's own caption looks (word-by-word animated captions with keywords, emoji and a
/// platform safe zone, the horizontal shift) are part of a saved preset: applying it, or loading
/// it in a later session, gives the whole look back.
#[test]
fn caption_style_presets_keep_animated_captions_and_the_horizontal_shift() {
    let dir = preset_dir("autocut");
    let mut s = demo();
    s.caption_style_presets.set_dir(&dir);
    let track = s.execute("captions.newTrack", json!({"name": "Manglish"})).unwrap()["track"].as_u64().unwrap();
    s.execute(
        "captions.setAnimatedStyle",
        json!({"track": track, "preset": "karaoke", "options": {
            "wordsPerPage": 5, "keywords": ["chettan", "adipoli"], "emoji": {"adipoli": "🔥"}, "platform": "reels",
            "pop": 1.2, "position": "top", "panel": true
        }}),
    )
    .unwrap();
    s.execute("captions.setStyle", json!({"track": track, "xOffset": -0.1})).unwrap();
    let style = |s: &Session| s.active_sequence().unwrap().caption_tracks.iter().find(|t| t.id.0 == track).unwrap().style.clone();
    let look = style(&s);
    let animated = look.animated.clone().expect("animated captions");
    assert_eq!((animated.keywords.len(), animated.emoji.len(), animated.platform.is_some()), (2, 1, true));
    assert_eq!(look.x_offset, -0.1);
    s.execute("captions.stylePreset.save", json!({"track": track, "name": "Reel Karaoke"})).unwrap();
    s.execute("captions.setAnimatedStyle", json!({"track": track, "preset": "off"})).unwrap();
    s.execute("captions.setStyle", json!({"track": track, "xOffset": 0.0, "size": 30.0})).unwrap();
    assert_ne!(style(&s), look);
    s.execute("captions.stylePreset.apply", json!({"track": track, "name": "Reel Karaoke"})).unwrap();
    assert_eq!(style(&s), look, "the preset brings back the whole animated look");
    let mut loaded = crate::captions::CaptionStyleLibrary::default();
    loaded.set_dir(&dir);
    assert_eq!(loaded.find("Reel Karaoke"), Some(look), "and so does the saved file");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn caption_style_preset_commands_reject_hostile_parameters_without_mutation() {
    let mut s = demo();
    s.execute("captions.newTrack", json!({"name": "Hostile test"})).unwrap();
    let original_style = s.active_sequence().unwrap().caption_tracks[0].style.clone();
    for name in [String::new(), "x".repeat(101), "line\nbreak".to_string()] {
        assert!(s.execute("captions.stylePreset.save", json!({"track": "C1", "name": name})).is_err());
    }
    assert!(s.execute("captions.stylePreset.save", json!({"track": "C1"})).is_err(), "no name");
    assert!(s.execute("captions.stylePreset.save", json!({"track": 999_999, "name": "Nowhere"})).is_err(), "no such track");
    assert!(s.execute("captions.stylePreset.apply", json!({"track": "C1", "name": "missing"})).is_err());
    assert!(s.execute("captions.stylePreset.delete", json!({"name": "missing"})).is_err());
    assert!(s.execute("captions.pasteStyle", json!({"track": "C1"})).is_err());
    assert!(s.caption_style_presets.all().is_empty());
    assert_eq!(s.active_sequence().unwrap().caption_tracks[0].style, original_style);
}

/// `toggle` takes a selected caption out of the selection and puts another in, leaving the other
/// captions and the clip selection as they are (the Timeline's Cmd-click; upstream bc98468ff).
#[test]
fn select_toggle_removes_a_selected_caption_and_keeps_the_rest() {
    let mut s = demo();
    s.execute("captions.newTrack", json!({"format": "Subtitle"})).unwrap();
    let add = |s: &mut Session, at: f64| {
        s.execute("captions.add", json!({"track": "C1", "text": "Hi", "time": Tick::from_seconds_f64(at).0, "durationSeconds": 1.0})).unwrap()["caption"]
            .as_u64()
            .unwrap()
    };
    let (a, b) = (add(&mut s, 1.0), add(&mut s, 3.0));
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    s.execute("captions.select", json!({"captions": [a, b], "add": true})).unwrap();
    s.execute("captions.select", json!({"captions": [a], "add": true, "toggle": true})).unwrap();
    assert_eq!(s.state.caption_selection, vec![ClipId(b)], "the toggled caption left the selection");
    assert!(s.state.selection.contains(&clip), "the clip stays selected");
    s.execute("captions.select", json!({"captions": [a], "add": true, "toggle": true})).unwrap();
    assert_eq!(s.state.caption_selection, vec![ClipId(b), ClipId(a)], "and toggles back in");
}

/// The frame each MCC packet is labelled with (its time code read at MCC's 29.97 fps).
fn mcc_label_frames(bytes: &[u8]) -> Vec<i64> {
    let text = String::from_utf8_lossy(bytes);
    text.lines().filter_map(|l| l.split_once('\t')).map(|(tc, _)| filmcraft_captions::scc::parse_timecode(tc).unwrap()).collect()
}

/// The frames an export of `range` writes at MCC's 29.97 fps.
fn mcc_frames(range: filmcraft_time::TimeRange) -> usize {
    let (f0, f1) = filmcraft_export::frame_span(filmcraft_captions::mcc::RATE, filmcraft_captions::mcc::RATE, range);
    usize::try_from(f1 - f0).unwrap()
}

/// A 29.97 fps drop-frame sequence starting at 01:00:00;00 (a master), with captions at `at`
/// seconds when given.
fn master(at: &[f64]) -> Session {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Master", "fps": 29.97, "width": 16, "height": 16, "video": 1, "audio": 0})).unwrap();
    s.edit_sequence("Timing", |q, _, _| {
        q.settings.drop_frame = true;
        q.start_timecode = 107_892; // 01:00:00;00
        Ok(())
    })
    .unwrap();
    for (i, t) in at.iter().enumerate() {
        s.execute("captions.add", json!({"text": format!("Caption {i}"), "seconds": t, "durationSeconds": 1.0})).unwrap();
    }
    s
}

/// `file.exportMedia` of frames `[in_frame, out_frame)` (29.97) as WAV with a `captionSidecar`
/// (and `extra`); the sidecar's bytes, or the error.
fn sidecar(s: &mut Session, dir: &std::path::Path, name: &str, (in_frame, out_frame): (i64, i64), extra: serde_json::Value) -> crate::Result<Vec<u8>> {
    let rate = filmcraft_captions::mcc::RATE;
    let out = dir.join(format!("{name}.wav")).to_string_lossy().to_string();
    let mut p =
        json!({"format": "wav", "path": out, "wait": true, "range": "custom", "startTime": rate.tick_of(in_frame).0, "endTime": rate.tick_of(out_frame).0});
    p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    s.execute("file.exportMedia", p)?;
    let ext = extra["captionSidecar"].as_str().unwrap_or("mcc");
    Ok(std::fs::read(dir.join(format!("{name}.{ext}"))).unwrap_or_default())
}

/// An export's MCC sidecar with `captionSidecarEveryFrame` has a packet on every frame it exports
/// (upstream FilmCraft d7e1c1605, 51f263519), and the option is refused for a sidecar that is not
/// MCC, an export that is not 29.97 fps, no sidecar at all and a value that is not true or false.
#[test]
fn mcc_sidecar_has_a_packet_on_every_exported_frame_on_request() {
    let dir = crate::media_test_util::tmp_dir("mcc-sidecar");
    let mut s = master(&[1.0]);
    let range = (15, 90);
    let sparse = sidecar(&mut s, &dir, "sparse", range, json!({"captionSidecar": "mcc"})).unwrap();
    let padded = sidecar(&mut s, &dir, "padded", range, json!({"captionSidecar": "mcc", "captionSidecarEveryFrame": true})).unwrap();
    let rate = filmcraft_captions::mcc::RATE;
    let frames = mcc_frames(filmcraft_time::TimeRange::new(rate.tick_of(range.0), rate.tick_of(range.1 - range.0)));
    assert!(mcc_label_frames(&sparse).len() < frames, "{} packets, {frames} frames", mcc_label_frames(&sparse).len());
    let labels = mcc_label_frames(&padded);
    assert!(labels.len() >= frames, "{} packets for {frames} frames", labels.len());
    let exported: Vec<i64> = (107_892 + range.0..107_892 + range.1).collect();
    assert_eq!(labels[..frames], exported[..], "a packet on every exported frame, each with its master time code");
    let read = |b: &[u8]| filmcraft_captions::parse(b, filmcraft_captions::Format::Mcc).unwrap().cues.len();
    assert_eq!((read(&sparse), read(&padded)), (1, 1), "the caption reads back from both");
    for (name, extra, says) in [
        ("srt", json!({"captionSidecar": "srt", "captionSidecarEveryFrame": true}), "for MCC"),
        ("pal", json!({"captionSidecar": "mcc", "captionSidecarEveryFrame": true, "fps": 25}), "needs 29.97 fps video"),
        ("none", json!({"captionSidecarEveryFrame": true}), "set captionSidecar to mcc"),
        ("odd", json!({"captionSidecar": "mcc", "captionSidecarEveryFrame": "yes"}), "true or false"),
    ] {
        let err = sidecar(&mut s, &dir, name, range, extra).unwrap_err().to_string();
        assert!(err.contains(says), "{name}: {err}");
        assert!(!dir.join(format!("{name}.wav")).exists(), "{name}: refused before anything is written");
    }
}

/// A ranged every-frame MCC sidecar of a master starting at 01:00:00;00: the packets carry the
/// master's time codes and cover exactly the exported frames, one label after the other, and the
/// caption keeps the time codes the sparse sidecar gives it (upstream FilmCraft f29b15245).
#[test]
fn every_frame_mcc_sidecar_of_a_range_pads_the_exported_frames_with_master_time_codes() {
    let dir = crate::media_test_util::tmp_dir("mcc-sidecar");
    let mut s = master(&[12.0]);
    let (in_frame, out_frame) = (300, 600); // 01:00:10;00 up to 01:00:20;00
    let sparse = sidecar(&mut s, &dir, "sparse", (in_frame, out_frame), json!({"captionSidecar": "mcc"})).unwrap();
    let padded = sidecar(&mut s, &dir, "padded", (in_frame, out_frame), json!({"captionSidecar": "mcc", "captionSidecarEveryFrame": true})).unwrap();
    let frames = mcc_label_frames(&padded);
    let exported: Vec<i64> = (107_892 + in_frame..107_892 + out_frame).collect();
    assert_eq!(frames.first(), exported.first(), "the first packet is the first exported frame's (01:00:10;00)");
    assert!(frames.len() >= exported.len(), "{} packets for {} frames", frames.len(), exported.len());
    assert_eq!(frames[..exported.len()], exported[..], "a packet on every exported frame, each labelled one frame after the last");
    assert!(frames[exported.len()..].iter().all(|f| *f >= 107_892 + out_frame), "only end-of-caption packets after the last frame");
    let read = |b: &[u8]| {
        filmcraft_captions::parse(b, filmcraft_captions::Format::Mcc).unwrap().cues.iter().map(|c| (c.start, c.end, c.text.clone())).collect::<Vec<_>>()
    };
    let caption = read(&sparse);
    assert_eq!(caption.len(), 1, "{caption:?}");
    assert_eq!(read(&padded), caption, "padding keeps the caption's time codes");
}

/// An every-frame MCC sidecar is a continuous stream for a frame-wrapped MXF even with no
/// captions: with no caption track and with one empty track the export writes the same MCC, one
/// empty packet per exported frame labelled with its master time code (upstream FilmCraft
/// 51f263519). A sparse sidecar of no captions is not written, as before.
#[test]
fn every_frame_mcc_sidecar_is_written_with_no_caption_track_or_an_empty_one() {
    let dir = crate::media_test_util::tmp_dir("mcc-sidecar");
    let (in_frame, out_frame) = (300, 600);
    let export = |empty_track: bool| {
        let mut s = master(&[]);
        if empty_track {
            s.execute("captions.newTrack", json!({})).unwrap();
        }
        let name = if empty_track { "empty" } else { "none" };
        let bytes = sidecar(&mut s, &dir, name, (in_frame, out_frame), json!({"captionSidecar": "mcc", "captionSidecarEveryFrame": true})).unwrap();
        assert!(!bytes.is_empty(), "{name}: the MCC is written");
        if !empty_track {
            sidecar(&mut s, &dir, "sparse-none", (in_frame, out_frame), json!({"captionSidecar": "mcc"})).unwrap();
            assert!(!dir.join("sparse-none.mcc").exists(), "no captions, no sparse sidecar");
        }
        bytes
    };
    let (none, empty) = (export(false), export(true));
    let exported: Vec<i64> = (107_892 + in_frame..107_892 + out_frame).collect();
    for (name, bytes) in [("no track", &none), ("an empty track", &empty)] {
        assert_eq!(mcc_label_frames(bytes), exported, "{name}: one packet per exported frame, master time codes");
        assert!(filmcraft_captions::parse(bytes, filmcraft_captions::Format::Mcc).unwrap().cues.is_empty(), "{name}: no captions");
    }
    assert_eq!(mcc_label_frames(&none), mcc_label_frames(&empty), "an empty track makes no difference");
}

/// A caption at the In point of a ranged every-frame MCC sidecar: the file has no frames before
/// the range to load it in, so it is painted on from about its start frame rather than shown once
/// a load of two characters a frame is done (upstream FilmCraft e667d21e8).
#[test]
fn every_frame_mcc_sidecar_shows_a_caption_at_the_in_point_from_its_start() {
    let dir = crate::media_test_util::tmp_dir("mcc-sidecar");
    let (in_frame, out_frame) = (300, 600);
    let mut s = master(&[]);
    s.execute("playhead.set", json!({"frame": in_frame})).unwrap();
    s.execute("captions.add", json!({"text": "A caption at the In point, long enough to load", "durationSeconds": 3.0})).unwrap();
    let rate = filmcraft_captions::mcc::RATE;
    let master_in = 107_892 + in_frame;
    // how long a load takes: a sparse export of the whole sequence loads the caption before it
    let whole = dir.join("whole.mcc").to_string_lossy().to_string();
    s.execute("captions.export", json!({"path": whole})).unwrap();
    let load = master_in - mcc_label_frames(&std::fs::read(&whole).unwrap())[0];
    assert!(load > 8, "a long caption takes a while to load: {load} frames");
    let padded = sidecar(&mut s, &dir, "padded", (in_frame, out_frame), json!({"captionSidecar": "mcc", "captionSidecarEveryFrame": true})).unwrap();
    assert_eq!(mcc_label_frames(&padded)[0], master_in, "no packet before the range");
    let cues = filmcraft_captions::parse(&padded, filmcraft_captions::Format::Mcc).unwrap().cues;
    assert_eq!(cues.len(), 1, "{cues:?}");
    let late = rate.frame_at(cues[0].start) - master_in;
    assert!((0..load / 4).contains(&late), "shown {late} frames after the In point; a load takes {load}");
}

/// The export Settings carry the every-frame choice like any other setting, and a project or
/// preset saved before it reads as off.
#[test]
fn caption_sidecar_every_frame_is_a_setting() {
    let s: filmcraft_export::ExportSettings = serde_json::from_value(json!({"captionSidecar": "mcc", "captionSidecarEveryFrame": true})).unwrap();
    assert!(s.caption_sidecar_every_frame);
    let old: filmcraft_export::ExportSettings = serde_json::from_value(json!({"captionSidecar": "mcc"})).unwrap();
    assert!(!old.caption_sidecar_every_frame);
}

/// A caption file whose format has no code for the text says so: in `captions.export`'s reply, and
/// in an export's for the sidecar written beside it, in the reply and for whoever follows the job.
#[test]
fn a_caption_file_names_the_text_it_cannot_hold() {
    let dir = std::env::temp_dir().join(format!("fc-cap-lost-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = |name: &str| dir.join(name).to_string_lossy().to_string();
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Lost", "fps": 25, "width": 16, "height": 16, "video": 1, "audio": 1})).unwrap();
    s.execute("captions.add", json!({"seconds": 0.0, "durationSeconds": 1.0, "text": "നന്ദി"})).unwrap();
    for (name, lost) in [("a.scc", true), ("a.mcc", true), ("a.stl", true), ("a.srt", false), ("a.vtt", false)] {
        let r = s.execute("captions.export", json!({"path": path(name)})).unwrap();
        let w = r["warnings"].as_array().unwrap_or_else(|| panic!("{name}: {r}"));
        assert_eq!(w.iter().any(|w| w.as_str().is_some_and(|w| w.contains("U+0D28"))), lost, "{name}: {r}");
    }
    let mut export = |sidecar: &str| {
        let p = json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": path(&format!("{sidecar}.wav")), "captionSidecar": sidecar, "wait": true});
        let r = s.execute("file.exportMedia", p).unwrap();
        let jobs = s.execute("jobs.list", json!({})).unwrap();
        let job = jobs.as_array().unwrap().iter().find(|j| j["id"] == r["job"]).cloned().unwrap();
        assert_eq!(r["captionWarnings"], job["captionWarnings"]);
        r["captionWarnings"].clone()
    };
    assert!(export("scc")[0].as_str().is_some_and(|w| w.contains("CEA-608 has no")));
    assert!(export("srt").is_null(), "nothing lost, nothing said");
    let _ = std::fs::remove_dir_all(&dir);
}
