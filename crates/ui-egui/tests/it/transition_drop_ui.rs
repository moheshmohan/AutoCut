//! Transition drag feedback: actual span and edge, no edit until release, one undo step.
use egui::{Event, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use filmcraft_engine::{Session, commands::preview_transition};
use filmcraft_project::TrackKind;
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::json;

use crate::support::step_repaint;

fn pointer(h: &mut Harness<'static, FilmcraftApp>, pos: Pos2, pressed: Option<bool>) {
    h.input_mut().events.push(Event::PointerMoved(pos));
    if pressed == Some(true) {
        step_repaint(h);
    }
    if let Some(pressed) = pressed {
        h.input_mut().events.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    }
    step_repaint(h);
}

fn rect(h: &Harness<'static, FilmcraftApp>, id: &str) -> Rect {
    let [x, y, w, height] = h.state().auto.elements.iter().find(|e| e.id == id).unwrap_or_else(|| panic!("missing {id}")).rect;
    Rect::from_min_size(pos2(x, y), vec2(w, height))
}

fn harness(effect: &str) -> Harness<'static, FilmcraftApp> {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name":"Transition drops","fps":24})).unwrap();
    let rate = s.sequence_rate();
    // A short clip touching a longer clip: either edge must be distinguishable on screen.
    for (at, frames) in [(0, 48), (48, 6)] {
        s.execute("timeline.place", json!({"item":5,"time":rate.tick_of(at).0,"duration":rate.tick_of(frames).0})).unwrap();
    }
    let mut app = FilmcraftApp::new(s);
    app.set_workspace("Effects");
    app.ui.effects_search = effect.to_string();
    let mut builder = Harness::builder().with_size(vec2(1600.0, 980.0)).with_max_steps(10_000);
    if std::env::var_os("FILMCRAFT_UI_SNAPSHOT_DIR").is_some() {
        builder = builder.wgpu();
    }
    let mut h = builder.build_eframe(move |_cc| app);
    for _ in 0..4 {
        step_repaint(&mut h);
    }
    // Opening the new sequence restores its own view; set the test zoom after that initial fit.
    h.state_mut().ui.timeline.pps = 60.0;
    h.state_mut().ui.timeline.target_pps = 60.0;
    h.state_mut().ui.timeline.fit_pending = false;
    step_repaint(&mut h);
    h
}

#[test]
fn transition_drag_previews_both_edges_of_short_clips_and_commits_that_span() {
    for (kind, effect, name) in [(TrackKind::Video, "cross_dissolve", "Cross Dissolve"), (TrackKind::Audio, "constant_power", "Constant Power")] {
        let mut h = harness(name);
        let clip = h.state().session.active_sequence().unwrap().tracks(kind)[0].items[1].id;
        let clip_rect = rect(&h, &format!("timeline.clip.{}", clip.0));
        let from = rect(&h, &format!("effects.item.{effect}")).center();
        let before = h.state().session.project.to_json();
        pointer(&mut h, from, Some(true));
        pointer(&mut h, from + vec2(0.0, 10.0), None);
        for (edge, fraction) in [("in", 0.2), ("out", 0.8)] {
            let to = pos2(clip_rect.left() + clip_rect.width() * fraction, clip_rect.center().y);
            pointer(&mut h, to, None);
            let preview = h.state().auto.elements.iter().find(|e| e.id == "timeline.transitionDropPreview").expect("transition preview while dragging");
            assert_eq!(preview.label, edge);
            assert_eq!(h.state().session.project.to_json(), before, "hover must not edit");
            let (_, planned) = preview_transition(&h.state().session, &json!({"effect":effect,"clip":clip.0,"edge":edge}), kind).unwrap();
            let rate = h.state().session.sequence_rate();
            let short = &h.state().session.active_sequence().unwrap().tracks(kind)[0].items[1];
            let px_per_tick = clip_rect.width() / short.duration.0 as f32;
            let expected_left = clip_rect.left() + (planned.start - short.start).0 as f32 * px_per_tick;
            let content = rect(&h, "timeline.tracks");
            let expected_right = (expected_left + planned.duration.0 as f32 * px_per_tick).min(content.right());
            let expected_left = expected_left.max(content.left());
            assert!((preview.rect[0] - expected_left).abs() < 1.0);
            assert!(
                (preview.rect[2] - (expected_right - expected_left)).abs() < 1.0,
                "{kind:?} {edge}: preview {:?}, clip {clip_rect:?}, planned {planned:?}, pps {}",
                preview.rect,
                h.state().ui.timeline.pps
            );
            // This fixture has a six-frame clip at 24 fps: a centered fade uses three
            // frames on either side, while an end fade fits the six frames of that clip.
            assert_eq!(planned.duration, rate.tick_of(if edge == "in" { 12 } else { 6 }));
            if let Some(dir) = std::env::var_os("FILMCRAFT_UI_SNAPSHOT_DIR") {
                let dir = std::path::PathBuf::from(dir);
                std::fs::create_dir_all(&dir).unwrap();
                h.render().unwrap().save(dir.join(format!("transition-{effect}-{edge}.png"))).unwrap();
            }
        }
        let to = pos2(clip_rect.left() + clip_rect.width() * 0.8, clip_rect.center().y);
        let (_, planned) = preview_transition(&h.state().session, &json!({"effect":effect,"clip":clip.0,"edge":"out"}), kind).unwrap();
        pointer(&mut h, to, Some(false));
        let applied = h.state().session.active_sequence().unwrap().tracks(kind)[0].transitions.last().unwrap();
        assert_eq!((applied.start, applied.duration, applied.from, applied.to), (planned.start, planned.duration, planned.from, planned.to));
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(h.state().session.project.to_json(), before);
        step_repaint(&mut h);
        assert!(!h.state().auto.elements.iter().any(|e| e.id == "timeline.transitionDropPreview"));
    }
}

#[test]
fn incompatible_and_locked_tracks_do_not_offer_a_transition_preview() {
    for locked in [false, true] {
        let mut h = harness("Cross Dissolve");
        let kind = if locked { TrackKind::Video } else { TrackKind::Audio };
        let q = h.state().session.active_sequence().unwrap();
        let (track, clip) = (q.tracks(kind)[0].id, q.tracks(kind)[0].items[1].id);
        if locked {
            let s = &mut h.state_mut().session;
            std::sync::Arc::make_mut(&mut s.project).sequence_mut(s.state.active_sequence.unwrap()).unwrap().track_mut(track).unwrap().locked = true;
            step_repaint(&mut h);
        }
        let to = rect(&h, &format!("timeline.clip.{}", clip.0)).center();
        let from = rect(&h, "effects.item.cross_dissolve").center();
        let before = h.state().session.project.to_json();
        pointer(&mut h, from, Some(true));
        pointer(&mut h, from + vec2(0.0, 10.0), None);
        pointer(&mut h, to, None);
        assert!(!h.state().auto.elements.iter().any(|e| e.id == "timeline.transitionDropPreview"));
        pointer(&mut h, to, Some(false));
        assert_eq!(h.state().session.project.to_json(), before);
    }
}

/// Drags `effect` from the Effects panel onto applied transition `id` and drops it there. Returns
/// the preview shown while hovering, the transition's strip and the project before the drop.
fn drop_onto_transition(h: &mut Harness<'static, FilmcraftApp>, effect: &str, id: u64) -> (Option<[f32; 4]>, Rect, String) {
    let strip = rect(h, &format!("timeline.transition.{id}"));
    let from = rect(h, &format!("effects.item.{effect}")).center();
    let before = h.state().session.project.to_json();
    pointer(h, from, Some(true));
    pointer(h, from + vec2(0.0, 10.0), None);
    pointer(h, strip.center(), None);
    let preview = h.state().auto.elements.iter().find(|e| e.id == "timeline.transitionDropPreview").map(|e| e.rect);
    assert_eq!(h.state().session.project.to_json(), before, "hover must not edit");
    pointer(h, strip.center(), Some(false));
    step_repaint(h);
    (preview, strip, before)
}

/// #6302 (upstream 5a410c7ca): an Effects-panel transition dropped on an applied one replaces it on
/// the span it had, with its own defaults and Reverse off, in one undo step; the hover previews
/// that span.
#[test]
fn dropping_on_a_transition_keeps_its_span_and_undo_restores_its_settings() {
    let mut h = harness("Glitch");
    let clip = h.state().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    h.state_mut()
        .session
        .execute("sequence.applyVideoTransition", json!({"clip":clip.0,"edge":"out","effect":"glass","frames":6,"reverse":true,"params":{"seed":19}}))
        .unwrap();
    step_repaint(&mut h);
    let id = h.state().session.active_sequence().unwrap().video_tracks[0].transitions[0].id;
    for align in ["center", "start", "end"] {
        // an alignment the clips' handles cannot take leaves the span as it was: the drop keeps either
        let _ = h.state_mut().session.execute("sequence.setTransition", json!({"transition": id.0, "align": align}));
        step_repaint(&mut h);
        let old = h.state().session.active_sequence().unwrap().video_tracks[0].transitions[0].clone();
        let (preview, strip, before) = drop_onto_transition(&mut h, "glitch", id.0);
        let [left, _, width, _] = preview.expect("a preview over the applied transition");
        assert!((left - strip.left()).abs() < 1.0 && (width - strip.width()).abs() < 1.0, "{align}: preview {preview:?}, strip {strip:?}");
        let q = h.state().session.active_sequence().unwrap().clone();
        let [new] = q.video_tracks[0].transitions.as_slice() else { panic!("expected one replacement") };
        assert_eq!((new.start, new.duration, new.from, new.to), (old.start, old.duration, old.from, old.to), "{align}: the span is kept");
        assert_eq!(new.effect, filmcraft_project::find_effect("glitch").unwrap().instance(), "{align}: Glitch with its defaults");
        assert!(!new.reverse);
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(h.state().session.project.to_json(), before, "{align}: one undo step");
        step_repaint(&mut h);
    }
}

/// A video transition offers nothing over an audio transition, and nothing over one on a locked
/// track; dropping it there changes nothing.
#[test]
fn transition_replacement_respects_track_kind_and_lock() {
    let mut h = harness("Glitch");
    let q = h.state().session.active_sequence().unwrap().clone();
    let (video, audio) = (q.video_tracks[0].items[0].id, q.audio_tracks[0].items[0].id);
    h.state_mut().session.execute("sequence.applyAudioTransition", json!({"clip":audio.0,"edge":"out","effect":"constant_power","frames":6})).unwrap();
    h.state_mut().session.execute("sequence.applyVideoTransition", json!({"clip":video.0,"edge":"out","effect":"cross_dissolve","frames":6})).unwrap();
    step_repaint(&mut h);
    let q = h.state().session.active_sequence().unwrap().clone();
    let (a, v) = (q.audio_tracks[0].transitions[0].id, q.video_tracks[0].transitions[0].id);
    let (preview, _, before) = drop_onto_transition(&mut h, "glitch", a.0);
    assert!(preview.is_none(), "no preview over an audio transition");
    assert_eq!(h.state().session.project.to_json(), before);

    h.state_mut().session.execute("timeline.setTrack", json!({"track":"V1","locked":true})).unwrap();
    step_repaint(&mut h);
    let (preview, _, before) = drop_onto_transition(&mut h, "glitch", v.0);
    assert!(preview.is_none(), "no preview on a locked track");
    assert_eq!(h.state().session.project.to_json(), before);
}
