//! M5.11: every video effect is listed with its folder and badges, applies by id or name through
//! `effects.apply` (undoable), takes parameters through `effects.setParam`, and renders.

use filmcraft_project::{EffectKind, effect_defs};
use serde_json::{Value, json};

use crate::Session;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

#[test]
fn transition_preview_is_read_only_and_matches_apply_and_undo() {
    use crate::commands::preview_transition;
    use filmcraft_project::TrackKind;
    for (kind, effect) in [(TrackKind::Video, "cross_dissolve"), (TrackKind::Audio, "constant_power")] {
        let mut s = demo();
        let clips: Vec<_> = s.active_sequence().unwrap().tracks(kind)[0].items.iter().map(|c| c.id).collect();
        for clip in clips {
            for edge in ["in", "out"] {
                let params = json!({"effect": effect, "clip": clip.0, "edge": edge, "frames": 7});
                let before = s.project.to_json();
                let revision = s.revision;
                let (track, planned) = preview_transition(&s, &params, kind).unwrap();
                assert_eq!(s.project.to_json(), before);
                assert_eq!(s.revision, revision);
                let result = s.execute("effects.apply", params).unwrap();
                let applied =
                    s.active_sequence().unwrap().track(track).unwrap().transitions.iter().find(|t| Some(t.id.0) == result["transition"].as_u64()).unwrap();
                assert_eq!((applied.start, applied.duration, applied.from, applied.to), (planned.start, planned.duration, planned.from, planned.to));
                s.execute("edit.undo", json!({})).unwrap();
                assert_eq!(s.project.to_json(), before);
                s.execute("edit.redo", json!({})).unwrap();
                s.execute("edit.undo", json!({})).unwrap();
            }
        }
        assert!(preview_transition(&s, &json!({"effect": effect, "clip": u64::MAX}), kind).is_err());
        let track = s.active_sequence().unwrap().tracks(kind)[0].id;
        std::sync::Arc::make_mut(&mut s.project).sequence_mut(s.state.active_sequence.unwrap()).unwrap().track_mut(track).unwrap().locked = true;
        assert!(preview_transition(&s, &json!({"effect": effect, "clip": s.active_sequence().unwrap().track(track).unwrap().items[0].id.0}), kind).is_err());
    }
}

fn first_v1_clip(s: &Session) -> u64 {
    s.active_sequence().unwrap().video_tracks[0].items[0].id.0
}

/// A switch or a choice has no stopwatch: Toggle Animation and Add Keyframe refuse to put keys on
/// it, by either command, while keys an older file holds can still be removed (upstream FilmCraft
/// 7b9453faa, engine part; there Fill Alpha, here Gaussian Blur's Repeat Edge Pixels).
#[test]
fn switches_take_no_keyframes_but_existing_ones_can_be_removed() {
    use filmcraft_project::{ClipId, ParamValue};
    let mut s = demo();
    let clip = first_v1_clip(&s);
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "gaussian_blur"})).unwrap();
    let idx = r["applied"][0]["index"].as_u64().unwrap() as usize;
    let keys = |s: &Session| s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects[idx].params["repeat_edge"].keyframes.len();
    for cmd in ["effects.toggleAnimation", "effects.addKeyframe"] {
        let err = s.execute(cmd, json!({"clip": clip, "effect": idx, "param": "repeat_edge"})).unwrap_err();
        assert!(err.to_string().contains("cannot be animated"), "{cmd}: {err}");
        assert_eq!(keys(&s), 0, "{cmd}");
    }
    // a choice is refused the same way
    assert!(s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": "opacity", "param": "blend"})).is_err());
    // an animatable parameter still toggles
    s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": idx, "param": "blurriness"})).unwrap();
    // a key from an older file: Toggle Animation removes it, and so does Delete Keyframe
    let plant = |s: &mut Session| {
        s.edit_sequence("Old keys", |q, _, _| {
            let (_, it) = q.find_item_mut(ClipId(clip)).unwrap();
            it.effects[idx].params.get_mut("repeat_edge").unwrap().put_keyframe(filmcraft_time::Tick(0), ParamValue::Bool(false));
            Ok(())
        })
        .unwrap();
    };
    plant(&mut s);
    assert_eq!(keys(&s), 1);
    s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": idx, "param": "repeat_edge"})).unwrap();
    assert_eq!(keys(&s), 0);
    plant(&mut s);
    s.execute("effects.deleteKeyframe", json!({"clip": clip, "effect": idx, "param": "repeat_edge", "mediaTime": 0})).unwrap();
    assert_eq!(keys(&s), 0);
}

/// The hidden `reference_sign` flag is not a parameter (upstream FilmCraft 7ba012788, dc8d20b7e).
/// `effects.setParam` and the keyframe commands refuse it on a new VR Projection or 3D Rotate, and
/// Reset keeps an instance saved before the change without it, so its keyframed Pan, or X and Y
/// Rotation, turn the old way after the reset as before.
#[test]
fn reset_and_set_param_leave_the_reference_sign_alone() {
    for (effect, signed) in [("vr_projection", &["pan"][..]), ("rotate_3d", &["rot_x", "rot_y"][..]), ("lens_distortion", &["curvature"][..])] {
        reset_and_set_param_leave_the_reference_sign_alone_on(effect, signed);
    }
}

fn reset_and_set_param_leave_the_reference_sign_alone_on(effect: &str, signed: &[&str]) {
    use filmcraft_project::{ClipId, ParamValue};
    let mut s = demo();
    let clip = first_v1_clip(&s);
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": effect})).unwrap();
    let idx = r["applied"][0]["index"].as_u64().unwrap() as usize;
    for (cmd, extra) in [
        ("effects.setParam", json!({"value": false})),
        ("effects.setParam", json!({"value": false, "keyframe": true})),
        ("effects.toggleAnimation", json!({})),
        ("effects.addKeyframe", json!({})),
    ] {
        let mut p = json!({"clip": clip, "effect": idx, "param": "reference_sign"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        assert!(s.execute(cmd, p).is_err(), "{effect}: {cmd} reached the hidden flag");
    }
    let flag = |s: &Session| s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects[idx].params.get("reference_sign").cloned();
    let kept = flag(&s).unwrap();
    assert_eq!((kept.value, kept.keyframes.len()), (ParamValue::Bool(true), 0), "{effect}");
    // an instance saved before the change: no flag, its signed parameters keyframed
    let keys = s
        .edit_sequence("Old instance", |q, _, _| {
            let (_, it) = q.find_item_mut(ClipId(clip)).unwrap();
            let start = it.source_in;
            let e = &mut it.effects[idx];
            e.params.remove("reference_sign");
            for id in signed {
                e.params.get_mut(*id).unwrap().keyframes = vec![
                    filmcraft_project::Keyframe::new(start, ParamValue::Float(0.0)),
                    filmcraft_project::Keyframe::new(start + filmcraft_time::Tick::from_seconds_f64(1.0), ParamValue::Float(30.0)),
                ];
            }
            Ok(e.params[signed[0]].keyframes.iter().map(|k| k.time).collect::<Vec<_>>())
        })
        .unwrap();
    s.execute("effects.reset", json!({"clip": clip, "index": idx})).unwrap();
    assert!(flag(&s).is_none(), "{effect}: Reset gave the saved instance the new direction");
    let it = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.clone();
    for id in signed {
        let kept: Vec<_> = it.effects[idx].params[*id].keyframes.iter().map(|k| k.time).collect();
        assert!(keys.iter().all(|t| kept.contains(t)), "{effect}.{id}: {keys:?} not in {kept:?}");
    }
    // and a new instance keeps its flag through Reset
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": effect})).unwrap();
    let fresh = r["applied"][0]["index"].as_u64().unwrap() as usize;
    s.execute("effects.reset", json!({"clip": clip, "index": fresh})).unwrap();
    let it = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.clone();
    assert_eq!(it.effects[fresh].params.get("reference_sign").map(|p| &p.value), Some(&ParamValue::Bool(true)), "{effect}");
}

/// Fill Alpha and Fill Color belong to the reference model (upstream FilmCraft 25d28ee74, #6510). An
/// instance saved before it (no flag, no Fill fields) refuses them in `effects.setParam` and
/// `effects.toggleAnimation` with a message saying so, and Reset does not add them; a new instance
/// takes both.
#[test]
fn lens_distortion_fill_controls_are_for_new_instances_only() {
    use filmcraft_project::{ClipId, ParamValue};
    let mut s = demo();
    let clip = first_v1_clip(&s);
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "lens_distortion"})).unwrap();
    let idx = r["applied"][0]["index"].as_u64().unwrap() as usize;
    s.execute("effects.setParam", json!({"clip": clip, "effect": idx, "param": "fill_alpha", "value": false})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": idx, "param": "fill_color", "value": [0.0, 0.0, 1.0, 1.0]})).unwrap();
    let params = |s: &Session| s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects[idx].params.clone();
    assert_eq!(params(&s)["fill_alpha"].value, ParamValue::Bool(false));
    s.edit_sequence("Old Lens Distortion", |q, _, _| {
        let (_, it) = q.find_item_mut(ClipId(clip)).unwrap();
        for k in ["reference_sign", "fill_alpha", "fill_color"] {
            it.effects[idx].params.remove(k);
        }
        Ok(())
    })
    .unwrap();
    for (param, value) in [("fill_alpha", json!(false)), ("fill_color", json!([0.0, 0.0, 1.0, 1.0]))] {
        let err = s.execute("effects.setParam", json!({"clip": clip, "effect": idx, "param": param, "value": value})).unwrap_err();
        assert!(err.to_string().contains("new Lens Distortion instances only"), "{err}");
    }
    let err = s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": idx, "param": "fill_color"})).unwrap_err();
    assert!(err.to_string().contains("new Lens Distortion instances only"), "{err}");
    s.execute("effects.reset", json!({"clip": clip, "index": idx})).unwrap();
    let after = params(&s);
    assert!(after.contains_key("curvature") && !after.contains_key("fill_alpha") && !after.contains_key("fill_color"), "{:?}", after.keys());
}

/// A new Light Leaks starts with the washes' violet and cyan at 100 % and 60° (upstream FilmCraft
/// 2c64eb63e, #6370), and Reset keeps that; Reset of one saved before (no flag) restores the orange
/// and pink, 70 % and 30° it was made with, not the new look's values.
#[test]
fn light_leaks_reset_keeps_the_look_an_instance_was_made_with() {
    use filmcraft_project::{ClipId, ParamValue};
    let mut s = demo();
    let clip = first_v1_clip(&s);
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "light_leaks"})).unwrap();
    let idx = r["applied"][0]["index"].as_u64().unwrap() as usize;
    let fx = |s: &Session| s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects[idx].clone();
    let look = |s: &Session| ["c1", "c2", "intensity", "direction"].map(|k| fx(s).params[k].value.clone());
    let new_look = [ParamValue::Color([0.52, 0.45, 0.53, 1.0]), ParamValue::Color([0.28, 0.73, 0.8, 1.0]), ParamValue::Float(100.0), ParamValue::Float(60.0)];
    let old_look = [ParamValue::Color([1.0, 0.45, 0.1, 1.0]), ParamValue::Color([1.0, 0.15, 0.35, 1.0]), ParamValue::Float(70.0), ParamValue::Float(30.0)];
    assert_eq!(look(&s), new_look);
    s.execute("effects.setParam", json!({"clip": clip, "effect": idx, "param": "intensity", "value": 40.0})).unwrap();
    s.execute("effects.reset", json!({"clip": clip, "index": idx})).unwrap();
    assert!(fx(&s).uses_light_leak_washes());
    assert_eq!(look(&s), new_look);
    s.edit_sequence("Old Light Leaks", |q, _, _| {
        let (_, it) = q.find_item_mut(ClipId(clip)).unwrap();
        it.effects[idx].params.remove(filmcraft_project::effect::REFERENCE_LIGHT_LEAKS);
        Ok(())
    })
    .unwrap();
    s.execute("effects.reset", json!({"clip": clip, "index": idx})).unwrap();
    assert!(!fx(&s).uses_light_leak_washes(), "Reset gave the saved instance the new look");
    assert_eq!(look(&s), old_look);
}

/// VR Color Gradients' Point Count takes its zero-based index or its option name and replies with
/// the index (upstream FilmCraft 65549bbc9, #6336).
#[test]
fn vr_point_count_accepts_a_zero_based_index_or_display_name() {
    let mut s = demo();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[1].id;
    s.execute("effects.apply", json!({"clips":[clip.0],"effect":"vr_color_gradients"})).unwrap();
    for (value, index, count) in [(json!(3), 3, 4), (json!("3"), 2, 3), (json!(0), 0, 1), (json!("8"), 7, 8)] {
        let reply = s.execute("effects.setParam", json!({"clip":clip.0,"effect":"vr_color_gradients","param":"point_count","value":value})).unwrap();
        assert_eq!(reply["value"], index);
        let item = s.active_sequence().unwrap().find_item(clip).unwrap().1;
        let effect = item.effects.iter().find(|e| e.effect == "vr_color_gradients").unwrap();
        assert_eq!(effect.vr_gradient_point_count(), count);
    }
    // a name that is no option is refused; an index past the options never draws more than eight
    assert!(s.execute("effects.setParam", json!({"clip":clip.0,"effect":"vr_color_gradients","param":"point_count","value":"9"})).is_err());
    let _ = s.execute("effects.setParam", json!({"clip":clip.0,"effect":"vr_color_gradients","param":"point_count","value":99}));
    let item = s.active_sequence().unwrap().find_item(clip).unwrap().1;
    assert!(item.effects.iter().find(|e| e.effect == "vr_color_gradients").unwrap().vr_gradient_point_count() <= 8);
}

/// A parameter an older instance lacks starts animating from the value it renders with
/// (`missing_value`), not the newer default (upstream FilmCraft a9e78f043, #6374): a Camera Blur
/// saved before its default became 25 keys 0, by the stopwatch and by a tween alike, and a picture
/// keyed that way looks the same as before.
#[test]
fn toggle_animation_starts_a_missing_parameter_from_its_rendered_value() {
    use filmcraft_project::ClipId;
    for how in ["toggle", "tween"] {
        let mut s = demo();
        let clip = first_v1_clip(&s);
        s.execute("effects.apply", json!({"clips": [clip], "effect": "camera_blur"})).unwrap();
        s.edit_sequence("Old Camera Blur", |q, _, _| {
            let (_, it) = q.find_item_mut(ClipId(clip)).unwrap();
            it.effects.iter_mut().find(|e| e.effect == "camera_blur").unwrap().params.remove("percent");
            Ok(())
        })
        .unwrap();
        match how {
            "toggle" => s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": "camera_blur", "param": "percent"})).unwrap(),
            _ => s
                .execute(
                    "keyframes.choreograph",
                    json!({"target": {"clip": clip, "effect": "camera_blur"}, "tweens": [{"prop": "percent", "to": 50, "duration": 1}]}),
                )
                .unwrap(),
        };
        let it = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.clone();
        let prm = it.effect("camera_blur").unwrap().param("percent").unwrap().clone();
        assert!(prm.is_animated(), "{how}: the parameter is animated");
        assert_eq!(prm.keyframes[0].value.as_f64(), Some(0.0), "{how}: keyed at the rendered 0, not the new default: {:?}", prm.keyframes);
    }
}

fn video_effects() -> Vec<&'static filmcraft_project::EffectDef> {
    effect_defs().iter().filter(|d| d.kind == EffectKind::Video && !d.intrinsic && !filmcraft_project::graphic::is_layer_id(d.id)).collect()
}

#[test]
fn effects_list_reports_folders_and_badges() {
    let mut s = demo();
    let list = s.execute("effects.list", json!({})).unwrap();
    let arr = list.as_array().unwrap();
    let find = |id: &str| arr.iter().find(|e| e["id"] == id).cloned().unwrap_or_else(|| panic!("{id} not listed"));
    let wsz = find("warp_stabilizer");
    assert_eq!(wsz["folder"], "Distort");
    assert_eq!(wsz["category"], json!(["Video Effects", "Distort"]));
    assert_eq!(find("vr_rotate_sphere")["folder"], "Immersive Video");
    assert_eq!(find("crop")["category"], json!(["Legacy", "Video Effects"]));
    assert_eq!(find("luma_key")["badges"], json!({"accelerated": true, "float32": true, "yuv": true}));
    assert_eq!(find("lens_flare")["folder"], "Lights & Glows");
    // Fill (#6429), FilmCraft's own beside Premiere's Generate effects
    assert_eq!(find("fill")["folder"], "Generate");
    let n = arr
        .iter()
        .filter(|e| {
            e["kind"] == "Video"
                && e["category"][0] == "Video Effects"
                && e["folder"] != "Obsolete"
                && e["folder"] != "Creator"
                && e["folder"] != Value::Null
                && !e["id"].as_str().is_some_and(|id| filmcraft_project::effect::FILMCRAFT_OWN.contains(&id))
        })
        .count();
    assert_eq!(n, 93, "Premiere 26's current Video Effects");
    // FilmCraft's own Creator folder beside them
    assert_eq!(arr.iter().filter(|e| e["folder"] == "Creator" && e["kind"] == "Video").count(), filmcraft_project::effect::CREATOR_EFFECTS.len());
    assert_eq!(find("cr_vhs")["badges"]["accelerated"], json!(true));
}

#[test]
fn every_video_effect_applies_by_id_and_name_and_renders() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    for d in video_effects() {
        s.execute("effects.apply", json!({"clips": [clip], "effect": d.id})).unwrap_or_else(|e| panic!("{}: {e}", d.id));
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
        let inst = it.effects.iter().find(|e| e.effect == d.id).unwrap_or_else(|| panic!("{} not on the clip", d.id));
        // auto points were resolved against the frame
        for (k, p) in &inst.params {
            if let Some(v) = p.value.as_vec2() {
                assert!(v.x.is_finite() && v.y.is_finite(), "{}.{k} unresolved", d.id);
            }
        }
        if !matches!(d.id, "warp_stabilizer" | "auto_reframe" | "echo") {
            let img = s.render_program(0.125).unwrap();
            assert!(img.px.iter().all(|v| v.is_finite()), "{} rendered non-finite pixels", d.id);
        }
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.effects.iter().all(|e| e.effect != d.id), "{} undo", d.id);
        // by display name (MCP / CLI agents use either)
        s.execute("effects.apply", json!({"clips": [clip], "effect": d.name})).unwrap_or_else(|e| panic!("{} by name: {e}", d.name));
        s.execute("edit.undo", json!({})).unwrap();
    }
}

/// #1545: `effects.apply` reports each instance it added (clip, index, effect id), like
/// `timeline.place` reports its clips, so agents need no `sequence_inspect` round trip.
#[test]
fn effects_apply_reports_where_each_instance_landed() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "gaussian_blur"})).unwrap();
    let applied = r["applied"].as_array().unwrap();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0]["clip"].as_u64(), Some(clip));
    assert_eq!(applied[0]["effect"], "gaussian_blur");
    let idx = applied[0]["index"].as_u64().unwrap() as usize;
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
    assert_eq!(it.effects.get(idx).map(|e| e.effect.as_str()), Some("gaussian_blur"), "index addresses the new instance");
    // the index is usable straight away
    s.execute("effects.remove", json!({"clip": clip, "index": idx})).unwrap();
    assert!(s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.effects.iter().all(|e| e.effect != "gaussian_blur"));

    // several clips: one entry per instance, each with its own clip id
    let clips: Vec<u64> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|c| c.id.0).collect();
    assert!(clips.len() >= 2, "demo project has several V1 clips");
    let r = s.execute("effects.apply", json!({"clips": clips, "effect": "invert"})).unwrap();
    let got: Vec<u64> = r["applied"].as_array().unwrap().iter().map(|a| a["clip"].as_u64().unwrap()).collect();
    assert_eq!(got, clips);

    // audio effects report the (retargeted) audio clip, not the video clip that was passed
    let video = first_v1_clip(&s);
    let r = s.execute("effects.apply", json!({"clips": [video], "effect": "parametric_eq"})).unwrap();
    let a = &r["applied"].as_array().unwrap()[0];
    let target = a["clip"].as_u64().unwrap();
    let (track, item) = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(target)).unwrap();
    assert_eq!(s.active_sequence().unwrap().track(track).unwrap().kind, filmcraft_project::TrackKind::Audio);
    assert_eq!(item.effects.get(a["index"].as_u64().unwrap() as usize).map(|e| e.effect.as_str()), Some("parametric_eq"));
}

#[test]
fn new_effect_params_are_settable_and_keyframable() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "Turbulent Displace"})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": "turbulent_displace", "param": "amount", "value": 120.0})).unwrap();
    s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": "turbulent_displace", "param": "evolution"})).unwrap();
    s.execute("effects.apply", json!({"clips": [clip], "effect": "simple_text"})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": "simple_text", "param": "text", "value": "Hello"})).unwrap();
    s.execute("effects.apply", json!({"clips": [clip], "effect": "corner_pin"})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": "corner_pin", "param": "upper_left", "value": [100.0, 50.0]})).unwrap();
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
    let td = it.effect("turbulent_displace").unwrap();
    assert_eq!(td.param("amount").unwrap().value.as_f64(), Some(120.0));
    assert!(td.param("evolution").unwrap().is_animated() || !td.param("evolution").unwrap().keyframes.is_empty());
    assert!(matches!(&it.effect("simple_text").unwrap().param("text").unwrap().value, filmcraft_project::ParamValue::Text(t) if t == "Hello"));
    let img = s.render_program(0.125).unwrap();
    assert!(img.px.iter().all(|v| v.is_finite()));
}

#[test]
fn ultra_key_setting_writes_aggressive_parameters() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "ultra_key"})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": "ultra_key", "param": "setting", "value": 2})).unwrap();
    let e = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.effect("ultra_key").unwrap();
    assert_eq!(e.param("tolerance").unwrap().value.as_f64(), Some(90.0));
    assert_eq!(e.param("pedestal").unwrap().value.as_f64(), Some(50.0));
    assert_eq!(e.param("choke").unwrap().value.as_f64(), Some(10.0));
    assert_eq!(e.param("contrast").unwrap().value.as_f64(), Some(10.0));
}

/// #2679: a value outside a parameter's range (the `min`/`max` `effects.list` publishes) is
/// refused with the range, not saved: gamma 1.1 meant as a factor turned the frame black.
#[test]
fn set_param_refuses_values_outside_the_range() {
    let mut s = demo();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    s.execute("effects.apply", json!({"clips": [clip], "effect": "levels"})).unwrap();
    s.execute("effects.apply", json!({"clips": [clip], "effect": "lumetri"})).unwrap();
    let before = s.project.to_json();
    let undo = s.history.undo.len();
    for (effect, param, value) in
        [("levels", "gamma", 1.1), ("lumetri", "saturation", 500.0), ("lumetri", "vibrance", -300.0), ("opacity", "opacity", 250.0), ("motion", "scale", -50.0)]
    {
        let e = s.execute("effects.setParam", json!({"clip": clip, "effect": effect, "param": param, "value": value})).unwrap_err().to_string();
        assert!(e.contains("must be between"), "{effect}.{param} = {value}: {e}");
    }
    assert_eq!(s.project.to_json(), before, "nothing was saved");
    assert_eq!(s.history.undo.len(), undo);
    // the ends of the range and values inside it still go in
    s.execute("effects.setParam", json!({"clip": clip, "effect": "levels", "param": "gamma", "value": 110})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": "opacity", "param": "opacity", "value": 100})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": "opacity", "param": "opacity", "value": 0})).unwrap();
}

/// #3455: a transition's requested duration can be longer than the clips around its cut can
/// hold (a crossfade next to a few-frames clip). The preview clamps it to what the cut
/// supports — the same invariant `edit::transitions::set_span` keeps when a transition is
/// resized: a centered crossfade spends half its length on each side of the cut, a fade to
/// or from nothing spends it all on its one side.
#[test]
fn transition_duration_is_clamped_to_what_the_cut_supports() {
    use crate::commands::preview_transition;
    use filmcraft_project::TrackKind;
    use filmcraft_time::Tick;

    let mut s = demo();
    let sid = s.state.active_sequence.unwrap();
    let frame = s.sequence_rate().tick_of(1);
    let track = s.active_sequence().unwrap().video_tracks[0].id;
    let clips: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|c| c.id).collect();
    assert!(clips.len() >= 2, "the demo project needs at least two V1 clips for this test");
    let (first_start, second_end) = {
        let items = &mut std::sync::Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().track_mut(track).unwrap().items;
        items[0].duration = frame.mul_ratio(3, 1);
        let cut = items[0].end();
        items[1].start = cut;
        (items[0].start, items[1].end())
    };

    // Crossfade at the cut between the 3-frame clip and its neighbour: the short side
    // caps a centered transition at 2 x 3 frames.
    let (_, planned) = preview_transition(&s, &json!({"effect": "cross_dissolve", "clip": clips[1].0, "edge": "in", "frames": 999}), TrackKind::Video).unwrap();
    assert_eq!(planned.duration, frame.mul_ratio(6, 1), "clamped to twice the short side of the cut");
    assert!(planned.start >= first_start && planned.start + planned.duration <= second_end, "the clamped transition stays inside the clips");

    // The same cut with a request that fits is untouched.
    let (_, planned) = preview_transition(&s, &json!({"effect": "cross_dissolve", "clip": clips[1].0, "edge": "in", "frames": 4}), TrackKind::Video).unwrap();
    assert_eq!(planned.duration, frame.mul_ratio(4, 1));

    // A fade to nothing on the last clip's out edge can be at most that clip's own length.
    let (last, last_duration) = {
        let items = &s.active_sequence().unwrap().track(track).unwrap().items;
        (items.last().unwrap().id, items.last().unwrap().duration)
    };
    let (_, planned) = preview_transition(&s, &json!({"effect": "cross_dissolve", "clip": last.0, "edge": "out", "frames": 9999}), TrackKind::Video).unwrap();
    assert_eq!(planned.duration, last_duration, "a one-sided fade is clamped to its clip");
    let items = s.active_sequence().unwrap().track(track).unwrap().items.clone();
    let last = items.last().unwrap();
    assert_eq!(planned.start + planned.duration, last.end());

    // A cut whose clips are shorter than a frame is refused instead of creating a
    // zero-length transition.
    let items = &mut std::sync::Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().track_mut(track).unwrap().items;
    items[1].duration = Tick(0);
    let err =
        preview_transition(&s, &json!({"effect": "cross_dissolve", "clip": clips[1].0, "edge": "in", "frames": 5}), TrackKind::Video).unwrap_err().to_string();
    assert!(err.contains("no room for a transition"), "{err}");
}
