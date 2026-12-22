//! Effects that act like the reference only on new instances (a hidden flag on each new instance,
//! none on one saved before), through FCP7 XML and FCPXML: the files hold the reference's
//! behaviour, saved instances come back looking the same, and what can't be kept is warned about.

mod support;

use filmcraft_interchange::{ExportOptions, Format, Report, export};
use filmcraft_project::{EffectInstance, ItemId, Keyframe, Param, ParamValue, Project, TrackKind};
use filmcraft_time::{FrameRate, Tick};
use support::*;

const RATE: FrameRate = FrameRate::FPS_25;

/// A sequence with one video clip (V1) and one audio clip (A1), 60 frames each.
fn project() -> (Project, ItemId) {
    let mut p = Project::new("P");
    let a = media(&mut p, "/m/a.mov", true, true, RATE);
    let s = sequence(&mut p, "Main", RATE, false);
    clip(&mut p, s, TrackKind::Video, 0, a, 0, 60, 0);
    clip(&mut p, s, TrackKind::Audio, 0, a, 0, 60, 0);
    (p, s)
}

/// A chain of `depth` sequences, each nested in the next, the innermost with one clip on `kind`
/// that has `fx`; the outermost.
fn nested(kind: TrackKind, fx: EffectInstance, depth: usize) -> (Project, ItemId) {
    let mut p = Project::new("P");
    let a = media(&mut p, "/m/a.mov", true, true, RATE);
    let mut inner = sequence(&mut p, "Inner", RATE, false);
    let c = clip(&mut p, inner, kind, 0, a, 0, 60, 0);
    p.sequence_mut(inner).unwrap().find_item_mut(c).unwrap().1.effects.push(fx);
    for i in 0..depth {
        let outer = sequence(&mut p, &format!("Level {i}"), RATE, false);
        clip(&mut p, outer, TrackKind::Video, 0, inner, 0, 60, 0);
        inner = outer;
    }
    (p, inner)
}

/// The report of exporting `s` to `format`.
fn export_report(p: &Project, s: ItemId, format: Format) -> Report {
    export(p, s, format, &ExportOptions::default()).expect("export").1
}

/// A new instance of `effect`, and one saved before its hidden flag `flag` existed.
fn new_and_saved(effect: &str, flag: &str) -> (EffectInstance, EffectInstance) {
    let new = filmcraft_project::find_effect(effect).unwrap().instance();
    assert!(new.param(flag).is_some(), "a new {effect} has no `{flag}`");
    let mut saved = new.clone();
    saved.params.remove(flag);
    (new, saved)
}

fn effects_of<'a>(p: &'a Project, s: ItemId, kind: TrackKind, effect: &str) -> Vec<&'a EffectInstance> {
    p.sequence(s).unwrap().tracks(kind)[0].items[0].effects.iter().filter(|e| e.effect == effect).collect()
}

fn flagged(e: &EffectInstance, flag: &str) -> bool {
    e.param(flag).and_then(|p| p.value.as_bool()) == Some(true)
}

/// Effects whose sign turns round on new instances, with the parameters it turns and the values a
/// saved (keyframed) and a new instance get: (effect, [(param, saved value, last key, new value)]).
const SIGNED: &[(&str, &[(&str, f64, f64, f64)])] = &[
    ("vr_projection", &[("pan", 30.0, 90.0, 60.0)]),
    ("rotate_3d", &[("rot_x", 30.0, 45.0, 15.0), ("rot_y", -20.0, 25.0, 25.0)]),
    ("lens_distortion", &[("curvature", 40.0, -60.0, 25.0)]),
];

/// FCP7 XML and FCPXML hold the reference's directions (upstream FilmCraft 7ba012788 and its
/// series). An instance saved before FilmCraft took them (no `reference_sign` flag, keyframed) and
/// a new one both come back turned the way they were. AutoCut's FCPXML writer carries static
/// values only.
#[test]
fn signs_survive_xml_round_trips() {
    for (effect, signed) in SIGNED {
        let (mut p, s) = project();
        let (mut new, mut old) = new_and_saved(effect, "reference_sign");
        for &(id, saved, keyed, fresh) in *signed {
            let mut prm = Param::new(ParamValue::Float(saved));
            prm.keyframes = vec![Keyframe::new(RATE.tick_of(10), ParamValue::Float(0.0)), Keyframe::new(RATE.tick_of(40), ParamValue::Float(keyed))];
            old.params.insert(id.into(), prm);
            new.params.insert(id.into(), Param::new(ParamValue::Float(fresh)));
        }
        let first = p.sequence(s).unwrap().video_tracks[0].items[0].id;
        p.sequence_mut(s).unwrap().find_item_mut(first).unwrap().1.effects.extend([old, new]);
        let before: Vec<EffectInstance> = effects_of(&p, s, TrackKind::Video, effect).into_iter().cloned().collect();
        // the value an instance shows at media time `t`, in the reference's direction
        let shown = |e: &EffectInstance, id: &str, t: Tick, keyed: bool| {
            let v = if keyed { e.f64_at(id, t) } else { e.param(id).unwrap().value.as_f64().unwrap() };
            if flagged(e, "reference_sign") { v } else { -v }
        };
        for (format, keyed) in [(Format::Fcp7Xml, true), (Format::Fcpxml, false)] {
            let (imp, text, _) = roundtrip(&p, s, format, &ExportOptions::default());
            assert!(!text.contains("reference_sign"), "{format:?} wrote the hidden flag: {text}");
            let after = effects_of(&imp.project, only_seq(&imp), TrackKind::Video, effect);
            assert_eq!(after.len(), 2, "{effect} {format:?}: {text}");
            for (a, b) in before.iter().zip(after) {
                assert!(flagged(b, "reference_sign"), "{effect} {format:?}: an instance read back has no flag");
                for &(id, ..) in *signed {
                    for f in [10, 25, 40] {
                        let (a, b) = (shown(a, id, RATE.tick_of(f), keyed), shown(b, id, RATE.tick_of(f), keyed));
                        assert!((a - b).abs() < 1e-6, "{effect}.{id} {format:?} frame {f}: {a} became {b}");
                    }
                }
            }
        }
    }
}

/// A Convolution Reverb read from FCP7 XML or FCPXML keeps the channels apart, as the reference
/// does, whether or not the one written had the `reference_stereo` flag (upstream FilmCraft
/// 1cf109457). The file can't keep a saved reverb's mono sum, so an export of one, in the sequence
/// or nested in it at any depth, says so once; a new reverb gives no such note (96c27d585,
/// 120a2c44f, 62488f466).
#[test]
fn convolution_reverb_read_from_xml_is_true_stereo_and_a_mono_sum_is_warned_about() {
    const NOTE: &str = "sums its input to mono";
    for format in [Format::Fcp7Xml, Format::Fcpxml] {
        let (mut p, s) = project();
        let (new, saved) = new_and_saved("convolution_reverb", "reference_stereo");
        let a1 = p.sequence(s).unwrap().audio_tracks[0].items[0].id;
        p.sequence_mut(s).unwrap().find_item_mut(a1).unwrap().1.effects.extend([saved.clone(), saved]);
        let rep = export_report(&p, s, format);
        assert_eq!(rep.entries.iter().filter(|e| e.message.contains(NOTE)).map(|e| e.count).sum::<u32>(), 1, "{format:?}: {rep:?}");
        let (imp, text, _) = roundtrip(&p, s, format, &ExportOptions::default());
        let q = imp.project.sequence(only_seq(&imp)).unwrap();
        let after: Vec<_> = q.audio_tracks.iter().flat_map(|t| &t.items).flat_map(|i| &i.effects).filter(|e| e.effect == "convolution_reverb").collect();
        assert_eq!(after.len(), 2, "{format:?}: {text}");
        assert!(after.iter().all(|e| flagged(e, "reference_stereo")), "{format:?}");
        // three levels down, and only for the saved instance
        for (fx, warned) in [(new_and_saved("convolution_reverb", "reference_stereo").1, true), (new.clone(), false)] {
            let (p, root) = nested(TrackKind::Audio, fx, 3);
            assert_eq!(export_report(&p, root, format).mentions(NOTE), warned, "{format:?}");
        }
    }
}

/// An FFT Filter read from FCP7 XML or FCPXML is a new instance, Linear in hertz when Linear
/// (upstream FilmCraft ee805ecba). A saved Linear curve (or one without Interpolation, which plays
/// Smooth) would come back sounding different, so its export says so; a saved Smooth curve and a
/// new curve don't.
#[test]
fn fft_filter_read_from_xml_is_linear_in_hertz_and_saved_curves_are_warned_about() {
    const NOTE: &str = "FFT Filter curve may change";
    for format in [Format::Fcp7Xml, Format::Fcpxml] {
        let (new, saved) = new_and_saved("fft_filter", "fft_linear_hz");
        let mut smooth = saved.clone();
        smooth.param_mut("interp").unwrap().value = ParamValue::Choice(1);
        let mut unset = saved.clone();
        unset.params.remove("interp");
        for (fx, warned) in [(saved, true), (unset, true), (smooth, false), (new, false)] {
            let (mut p, s) = project();
            let a1 = p.sequence(s).unwrap().audio_tracks[0].items[0].id;
            p.sequence_mut(s).unwrap().find_item_mut(a1).unwrap().1.effects.push(fx.clone());
            assert_eq!(export_report(&p, s, format).mentions(NOTE), warned, "{format:?}: {:?}", fx.param("interp"));
            let (imp, _, _) = roundtrip(&p, s, format, &ExportOptions::default());
            let q = imp.project.sequence(only_seq(&imp)).unwrap();
            assert!(q.audio_tracks.iter().flat_map(|t| &t.items).flat_map(|i| &i.effects).filter(|e| e.effect == "fft_filter").all(|e| e.uses_linear_fft_hz()));
            let (p, root) = nested(TrackKind::Audio, fx, 2);
            assert_eq!(export_report(&p, root, format).mentions(NOTE), warned, "{format:?}, nested");
        }
    }
}

/// #6463: FCP7 XML and FCPXML carry Dynamics' `held_level`, so a new and a saved instance both come
/// back as they were, and a file written before the flag existed reads as it did then.
#[test]
fn dynamics_held_level_survives_xml_and_files_without_it_keep_the_earlier_detection() {
    for format in [Format::Fcp7Xml, Format::Fcpxml] {
        let (new, saved) = new_and_saved("dynamics_rack", "held_level");
        let (mut p, s) = project();
        let a1 = p.sequence(s).unwrap().audio_tracks[0].items[0].id;
        p.sequence_mut(s).unwrap().find_item_mut(a1).unwrap().1.effects.extend([new.clone(), saved.clone()]);
        let (imp, text, _) = roundtrip(&p, s, format, &ExportOptions::default());
        assert!(text.contains("held_level"), "{format:?}: {text}");
        let after: Vec<EffectInstance> = effects_of(&imp.project, only_seq(&imp), TrackKind::Audio, "dynamics_rack").into_iter().cloned().collect();
        assert_eq!(after.iter().map(|e| &e.params).collect::<Vec<_>>(), [&new.params, &saved.params], "{format:?}");
    }
}

/// #6466: FCP7 XML and FCPXML carry Convolution Reverb's `convolution_room_decay`, so its Room Size means
/// the same when read back, for a new and a saved instance, and a file without the flag reads as it
/// did before the flag existed.
#[test]
fn convolution_room_size_keeps_its_meaning_through_xml() {
    const FLAG: &str = "convolution_room_decay";
    for format in [Format::Fcp7Xml, Format::Fcpxml] {
        let (mut new, mut saved) = new_and_saved("convolution_reverb", FLAG);
        for e in [&mut new, &mut saved] {
            e.param_mut("room_size").unwrap().value = ParamValue::Float(40.0);
        }
        let (mut p, s) = project();
        let a1 = p.sequence(s).unwrap().audio_tracks[0].items[0].id;
        p.sequence_mut(s).unwrap().find_item_mut(a1).unwrap().1.effects.extend([new.clone(), saved.clone()]);
        let (imp, text, _) = roundtrip(&p, s, format, &ExportOptions::default());
        assert!(text.contains(FLAG), "{format:?}: {text}");
        let after = effects_of(&imp.project, only_seq(&imp), TrackKind::Audio, "convolution_reverb");
        assert_eq!(after.iter().map(|e| &e.params).collect::<Vec<_>>(), [&new.params, &saved.params], "{format:?}");
    }
}

/// The review of #6463 (upstream FilmCraft 051c32444), for every effect whose starting values moved
/// and for both XML formats. A file that leaves values out (AutoCut's FCPXML had no on/off switches
/// once; a saved project's missing field is not written) reads with the values the effect had
/// then: a Dynamics without switches has its compressor on, and a Notch Filter its notches off.
#[test]
fn values_an_xml_file_leaves_out_read_as_they_did_when_it_was_written() {
    // (effect, values left out, what they read as)
    let earlier: &[(&str, &[(&str, ParamValue)])] = &[
        (
            "dynamics_rack",
            &[
                ("gate_on", ParamValue::Bool(false)),
                ("gate_threshold", ParamValue::Float(-50.0)),
                ("gate_attack", ParamValue::Float(2.0)),
                ("gate_hold", ParamValue::Float(50.0)),
                ("comp_on", ParamValue::Bool(true)),
                ("comp_ratio", ParamValue::Float(2.0)),
                ("comp_attack", ParamValue::Float(10.0)),
                ("comp_release", ParamValue::Float(100.0)),
                ("exp_threshold", ParamValue::Float(-60.0)),
                ("exp_ratio", ParamValue::Float(2.0)),
            ],
        ),
        ("deesser", &[("frequency", ParamValue::Float(6000.0)), ("threshold", ParamValue::Float(-12.0))]),
        ("notch", &[("n1_on", ParamValue::Bool(false)), ("n2_freq", ParamValue::Float(120.0)), ("n6_gain", ParamValue::Float(-30.0))]),
        ("scientific_filter", &[("order", ParamValue::Float(6.0)), ("cutoff", ParamValue::Float(1000.0)), ("gain", ParamValue::Float(0.0))]),
        ("chorus_flanger", &[("speed", ParamValue::Float(0.8)), ("transience", ParamValue::Float(0.0))]),
        ("flanger", &[("sinusoidal", ParamValue::Bool(true)), ("rate", ParamValue::Float(0.5)), ("mix", ParamValue::Float(50.0))]),
        ("phaser", &[("stages", ParamValue::Float(4.0)), ("upper_freq", ParamValue::Float(2500.0))]),
    ];
    // an instance as an old project holds it (no hidden flag), without those values and without any;
    // FCP7 XML only the second, as its reader falls back on labels, which Dynamics' sections share
    for (format, bare) in [(Format::Fcpxml, false), (Format::Fcpxml, true), (Format::Fcp7Xml, true)] {
        for (effect, values) in earlier {
            let def = filmcraft_project::find_effect(effect).unwrap();
            let mut old = def.instance();
            old.params.retain(|k, _| !bare && def.param(k).is_some() && values.iter().all(|(id, _)| id != k));
            let (mut p, s) = project();
            let a1 = p.sequence(s).unwrap().audio_tracks[0].items[0].id;
            p.sequence_mut(s).unwrap().find_item_mut(a1).unwrap().1.effects.push(old);
            let (imp, text, _) = roundtrip(&p, s, format, &ExportOptions::default());
            let after = effects_of(&imp.project, only_seq(&imp), TrackKind::Audio, effect);
            assert_eq!(after.len(), 1, "{effect} {format:?}: {text}");
            for (id, v) in *values {
                assert_eq!(after[0].param(id).map(|p| &p.value), Some(v), "{effect}.{id} {format:?}: {text}");
            }
        }
    }
}

/// A Lens Distortion through FCP7 XML and FCPXML (upstream FilmCraft 6c9c19c1f to 7b9453faa,
/// #6510). A new one comes back with its Fill Alpha and Fill Color (AutoCut's FCPXML keeps static
/// values of every type). A saved one (no flag, no Fill fields) is written with Fill Alpha off, as
/// it renders, so its corners stay transparent; it comes back following the reference model, so an
/// export of one that bends or decentres says the picture differs, once for each, in nested
/// sequences too. An animated Fill Color loses its keys in both formats and is warned about; a
/// static or always-white one is not.
#[test]
fn lens_distortion_through_xml_keeps_its_fill_and_warns_about_what_changes() {
    const PICTURE: &str = "the picture differs";
    const KEYS: &str = "animated Fill Color";
    let count = |rep: &Report, needle: &str| rep.entries.iter().filter(|e| e.message.contains(needle)).map(|e| e.count).sum::<u32>();
    let red = [1.0, 0.0, 0.0, 1.0];
    for format in [Format::Fcp7Xml, Format::Fcpxml] {
        let (mut new, mut saved) = new_and_saved("lens_distortion", "reference_sign");
        new.params.insert("fill_alpha".into(), Param::new(ParamValue::Bool(false)));
        new.params.insert("fill_color".into(), Param::new(ParamValue::Color(red)));
        saved.params.remove("fill_alpha");
        saved.params.remove("fill_color");
        let mut bent = saved.clone();
        bent.params.insert("curvature".into(), Param::new(ParamValue::Float(30.0)));
        let (mut p, s) = project();
        let v1 = p.sequence(s).unwrap().video_tracks[0].items[0].id;
        p.sequence_mut(s).unwrap().find_item_mut(v1).unwrap().1.effects.extend([new.clone(), saved.clone(), bent.clone(), bent.clone()]);
        let rep = export_report(&p, s, format);
        assert_eq!(count(&rep, PICTURE), 2, "{format:?}: the two saved instances that bend: {rep:?}");
        assert_eq!(count(&rep, KEYS), 0, "{format:?}: a static colour loses nothing");
        let (imp, text, _) = roundtrip(&p, s, format, &ExportOptions::default());
        let after = effects_of(&imp.project, only_seq(&imp), TrackKind::Video, "lens_distortion");
        assert_eq!(after.len(), 4, "{format:?}: {text}");
        assert!(after.iter().all(|e| flagged(e, "reference_sign")));
        let fill = |e: &EffectInstance| (e.param("fill_alpha").map(|p| p.value.clone()), e.param("fill_color").map(|p| p.value.clone()));
        assert_eq!(fill(after[0]), (Some(ParamValue::Bool(false)), Some(ParamValue::Color(red))), "{format:?}: the new instance's Fill");
        for e in &after[1..] {
            assert_eq!(fill(e).0, Some(ParamValue::Bool(false)), "{format:?}: a saved instance comes back with transparent corners");
        }
        // three levels down
        let (p, root) = nested(TrackKind::Video, bent.clone(), 3);
        assert_eq!(count(&export_report(&p, root, format), PICTURE), 1, "{format:?}, nested");
        let (p, root) = nested(TrackKind::Video, saved.clone(), 3);
        assert_eq!(count(&export_report(&p, root, format), PICTURE), 0, "{format:?}: a saved instance that does not bend looks the same");
        // an animated Fill Color: its keys are lost, unless it is white all along
        let animated = |base: [f32; 4], key: [f32; 4]| {
            let mut e = filmcraft_project::find_effect("lens_distortion").unwrap().instance();
            let mut c = Param::new(ParamValue::Color(base));
            c.keyframes = vec![Keyframe::new(RATE.tick_of(0), ParamValue::Color(key))];
            e.params.insert("fill_color".into(), c);
            e
        };
        for (fx, warned) in [(animated([1.0; 4], red), 1), (animated([1.0; 4], [1.0; 4]), 0)] {
            let (p, root) = nested(TrackKind::Video, fx, 1);
            assert_eq!(count(&export_report(&p, root, format), KEYS), warned, "{format:?}");
        }
    }
}

/// A Light Leaks read from FCP7 XML or FCPXML is a new instance and draws the washes (upstream
/// FilmCraft 2c64eb63e, e63e1708d). An export of a saved one (the earlier noise look), nested at any
/// depth too, says it will look different; a new one doesn't.
#[test]
fn light_leaks_read_from_xml_draw_the_washes_and_saved_ones_are_warned_about() {
    const NOTE: &str = "Light Leaks effect will look different";
    for format in [Format::Fcp7Xml, Format::Fcpxml] {
        let (new, saved) = new_and_saved("light_leaks", "reference_light_leaks");
        for (fx, warned) in [(saved, true), (new, false)] {
            let (mut p, s) = project();
            let v1 = p.sequence(s).unwrap().video_tracks[0].items[0].id;
            p.sequence_mut(s).unwrap().find_item_mut(v1).unwrap().1.effects.push(fx.clone());
            assert_eq!(export_report(&p, s, format).mentions(NOTE), warned, "{format:?}");
            let (imp, _, _) = roundtrip(&p, s, format, &ExportOptions::default());
            let after = effects_of(&imp.project, only_seq(&imp), TrackKind::Video, "light_leaks");
            assert!(after.len() == 1 && after[0].uses_light_leak_washes(), "{format:?}");
            let (p, root) = nested(TrackKind::Video, fx, 2);
            assert_eq!(export_report(&p, root, format).mentions(NOTE), warned, "{format:?}, nested");
        }
    }
}
