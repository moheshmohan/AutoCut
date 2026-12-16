//! Effects that act like the reference only on new instances (a hidden flag on each new instance,
//! none on one saved before), through FCP7 XML and FCPXML: the files hold the reference's
//! behaviour, saved instances come back looking the same, and what can't be kept is warned about.

mod support;

use filmcraft_interchange::{ExportOptions, Format};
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
const SIGNED: &[(&str, &[(&str, f64, f64, f64)])] =
    &[("vr_projection", &[("pan", 30.0, 90.0, 60.0)]), ("rotate_3d", &[("rot_x", 30.0, 45.0, 15.0), ("rot_y", -20.0, 25.0, 25.0)])];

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
