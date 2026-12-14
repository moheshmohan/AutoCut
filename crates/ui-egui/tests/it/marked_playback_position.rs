use egui_kittest::Harness;
use filmcraft_engine::Session;
use filmcraft_time::Tick;
use filmcraft_ui_egui::{FilmcraftApp, menus};
use serde_json::json;

#[test]
fn program_range_playback_rests_on_inclusive_out_frame() {
    let mut session = Session::default();
    session.execute("file.openDemoProject", json!({})).unwrap();
    let rate = session.sequence_rate();
    let out = rate.tick_of(24);
    let fd = rate.frame_duration();
    session.execute("markers.markIn", json!({"time": 0})).unwrap();
    session.execute("markers.markOut", json!({"time": out.0})).unwrap();

    let mut harness = Harness::builder().with_size(egui::vec2(1280.0, 800.0)).with_step_dt(0.25).build_eframe(move |_cc| FilmcraftApp::new(session));
    harness.step();
    let ctx = harness.ctx.clone();

    for command in ["playback.inToOut", "playback.toOut"] {
        harness.state_mut().session.set_playhead(Tick::ZERO);
        menus::invoke(harness.state_mut(), &ctx, command, json!({"monitor": "program"})).unwrap();
        assert_eq!(harness.state().playback.stop_at, Some(out + fd));
        assert_eq!(harness.state().playback.rest_at, Some(out));
        for _ in 0..40 {
            harness.step();
            if !harness.state().playback.playing {
                break;
            }
        }
        assert!(!harness.state().playback.playing, "{command} did not stop");
        assert_eq!(harness.state().session.playhead(), out, "{command} must rest on Out");
        assert_eq!(harness.state().playback.rest_at, None);
    }

    // Ordinary end-of-sequence playback still rests on the last visible frame.
    let duration = harness.state().session.active_sequence().unwrap().duration();
    harness.state_mut().session.set_playhead(duration - rate.tick_of(6));
    menus::invoke(harness.state_mut(), &ctx, "playback.forward", json!({"monitor": "program"})).unwrap();
    for _ in 0..40 {
        harness.step();
        if !harness.state().playback.playing {
            break;
        }
    }
    assert!(!harness.state().playback.playing);
    assert_eq!(harness.state().session.playhead(), duration - fd);

    // The deliberately extended preroll/postroll command is not snapped to Out.
    menus::invoke(harness.state_mut(), &ctx, "playback.inToOutPreroll", json!({"monitor": "program"})).unwrap();
    let post = Tick::from_seconds_f64(harness.state().session.prefs.playback.postroll_seconds);
    assert!(post > Tick::ZERO);
    assert_eq!(harness.state().playback.stop_at, Some(out + fd + post));
    assert_eq!(harness.state().playback.rest_at, None);
    harness.state_mut().stop();
}

/// A demo project with the playhead on frame 24 and playback running.
fn playing() -> Harness<'static, FilmcraftApp> {
    let mut session = Session::default();
    session.execute("file.openDemoProject", json!({})).unwrap();
    let rate = session.sequence_rate();
    session.set_playhead(rate.tick_of(24));
    let mut harness = Harness::builder().with_size(egui::vec2(1280.0, 800.0)).with_step_dt(1.0 / 60.0).build_eframe(move |_cc| FilmcraftApp::new(session));
    harness.step();
    harness.state_mut().play(1.0);
    harness.step();
    assert!(harness.state().playback.playing, "playback is running before the key");
    harness
}

/// Upstream #4655: Step 1 Frame and Go to Edit Point stop playback where they land. The engine
/// moved the playhead, but the playback clock stayed on and recomputed the playhead from its
/// running anchor on the next pass, overwriting the step.
#[test]
fn stepping_the_playhead_stops_playback() {
    for (command, frames) in [("playhead.stepForward", 1), ("playhead.stepBack", -1)] {
        let mut harness = playing();
        let ctx = harness.ctx.clone();
        let rate = harness.state().session.sequence_rate();
        let want = rate.tick_of(rate.frame_at(harness.state().session.playhead()) + frames);
        menus::invoke(harness.state_mut(), &ctx, command, json!({})).expect(command);
        assert!(!harness.state().playback.playing, "{command} stops playback");
        assert_eq!(harness.state().session.playhead(), want, "{command} lands on its frame");
        // The bug: a running clock overwrote the step on the next pass.
        harness.step();
        assert_eq!(harness.state().session.playhead(), want, "{command} keeps its frame on the next pass");
    }
    // Settings ▸ Playback ▸ Step forward/back many.
    for (command, direction) in [("playhead.stepForward5", 1), ("playhead.stepBack5", -1)] {
        let mut harness = playing();
        let ctx = harness.ctx.clone();
        let rate = harness.state().session.sequence_rate();
        let n = i64::from(harness.state().session.prefs.playback.step_many_frames) * direction;
        let want = rate.tick_of(rate.frame_at(harness.state().session.playhead()) + n);
        menus::invoke(harness.state_mut(), &ctx, command, json!({})).expect(command);
        assert!(!harness.state().playback.playing, "{command} stops playback");
        assert_eq!(harness.state().session.playhead(), want, "{command} lands on its frame");
        harness.step();
        assert_eq!(harness.state().session.playhead(), want, "{command} keeps its frame on the next pass");
    }
    // Go to Edit Point: the demo's next edit is ahead of frame 24, its previous one behind it.
    for (command, forward) in [("playhead.nextEdit", true), ("playhead.prevEdit", false)] {
        let mut harness = playing();
        let ctx = harness.ctx.clone();
        let start = harness.state().session.playhead();
        menus::invoke(harness.state_mut(), &ctx, command, json!({})).expect(command);
        assert!(!harness.state().playback.playing, "{command} stops playback");
        let landed = harness.state().session.playhead();
        assert!(if forward { landed > start } else { landed < start }, "{command} moved the playhead: {landed:?}");
        harness.step();
        assert_eq!(harness.state().session.playhead(), landed, "{command} keeps its frame on the next pass");
    }
}

/// A step while stopped is unchanged: there is no transport to stop.
#[test]
fn stepping_while_stopped_leaves_the_transport_alone() {
    let mut session = Session::default();
    session.execute("file.openDemoProject", json!({})).unwrap();
    let rate = session.sequence_rate();
    session.set_playhead(rate.tick_of(24));
    let mut harness = Harness::builder().with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |_cc| FilmcraftApp::new(session));
    harness.step();
    let ctx = harness.ctx.clone();
    menus::invoke(harness.state_mut(), &ctx, "playhead.stepForward", json!({})).unwrap();
    assert!(!harness.state().playback.playing);
    assert_eq!(harness.state().session.playhead(), rate.tick_of(25));
}
