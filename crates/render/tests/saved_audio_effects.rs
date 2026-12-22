//! Audio effects as old project files hold them, against the samples the build of that time made.
//!
//! Several effects changed after projects were saved with them: new starting values, a gate that
//! holds its level, a Room Size that shapes the reverb's tail. A saved project must sound as it did
//! ([`docs/project-files.md`]), whether its file spells a value out, leaves it out or predates a
//! hidden flag. The numbers in [`SAVED`] were rendered by the build before those changes (AV530),
//! through a clip's effects and through a track's inserts. They are not to be brought up to date: a
//! difference means a saved project changed.

use filmcraft_project::EffectInstance;
use filmcraft_render::{MixStream, SourceMap, mixer};

#[path = "support/mixer.rs"]
mod support;
use support::Rig;

/// Syllables of a 180 Hz voice with sibilants at levels from −70 to −4 dB, other on each side.
fn voice(i: i64, c: usize) -> f32 {
    use std::f32::consts::TAU;
    let t = i as f32 / 48_000.0;
    let levels = [-4.0f32, -40.0, -14.0, -58.0, -22.0, -70.0, -9.0, -30.0];
    let k = i.div_euclid(3_600).rem_euclid(8) as usize;
    let g = 10f32.powf(levels[(k + c) % 8] / 20.0);
    let ess = if k % 3 == 1 { 0.5 * (TAU * 5_600.0 * t).sin() + 0.4 * (TAU * 7_300.0 * t).sin() } else { 0.0 };
    g * (0.6 * (TAU * 180.0 * t).sin() + 0.25 * (TAU * 1_140.0 * t).sin() + ess) + 0.0004 * support::noise(i, c)
}

/// The effect as the project file holds it, on a clip and on a track: the mix's RMS and eight of its samples.
struct Saved {
    name: &'static str,
    json: &'static str,
    clip: [f32; 9],
    track: [f32; 9],
}

const SAVED: &[Saved] = &[
    Saved {
        name: "Dynamics without a value",
        json: r#"{"effect":"dynamics_rack","enabled":true,"params":{}}"#,
        clip: [0.060474806, -0.038018536, 0.00038754498, -0.016113022, 2.3556959e-5, 0.00010238953, 0.013807719, -2.8274118e-5, 0.11922157],
        track: [0.060474806, -0.03801854, 0.00038754498, -0.016113022, 2.3556959e-5, 0.000102389524, 0.01380772, -2.8274118e-5, 0.11922156],
    },
    Saved {
        name: "Dynamics, gate and expander on, their values left out",
        json: r#"{"effect":"dynamics_rack","enabled":true,"params":{"gate_on":{"value":{"Bool":true}},"exp_on":{"value":{"Bool":true}}}}"#,
        clip: [0.03961952, -0.026622927, 0.00020273484, -0.00802989, 1.6047587e-5, 6.8600355e-5, 0.007116341, -1.4093543e-5, 0.082016714],
        track: [0.03961952, -0.026622927, 0.00020273484, -0.008029889, 1.6047587e-5, 6.8600355e-5, 0.0071163406, -1.4093541e-5, 0.08201671],
    },
    Saved {
        name: "Dynamics, every value of the gate and expander",
        json: r#"{"effect":"dynamics_rack","enabled":true,"params":{"gate_on":{"value":{"Bool":true}},"exp_on":{"value":{"Bool":true}},"comp_on":{"value":{"Bool":true}},"gate_threshold":{"value":{"Float":-45.0}},"gate_attack":{"value":{"Float":1.0}},"gate_release":{"value":{"Float":20.0}},"gate_hold":{"value":{"Float":4.0}},"exp_threshold":{"value":{"Float":-32.0}},"exp_ratio":{"value":{"Float":1.5}},"comp_threshold":{"value":{"Float":-30.0}},"comp_ratio":{"value":{"Float":3.0}},"comp_attack":{"value":{"Float":5.0}},"comp_release":{"value":{"Float":80.0}}}}"#,
        clip: [0.016762795, -0.011909888, 9.404819e-5, -0.0040719043, 6.805482e-6, 3.1307456e-5, 0.0032398147, -7.0738583e-6, 0.034406215],
        track: [0.016762795, -0.011909888, 9.404819e-5, -0.0040719043, 6.8054815e-6, 3.1307456e-5, 0.003239815, -7.0738583e-6, 0.034406215],
    },
    Saved {
        name: "DeEsser without a value",
        json: r#"{"effect":"deesser","enabled":true,"params":{}}"#,
        clip: [0.07940628, -0.046083406, 0.00043536612, -0.03588326, 3.287789e-5, 0.00013480934, 0.0153387, -0.00012138375, 0.16079679],
        track: [0.07940628, -0.046083406, 0.00043536612, -0.03588326, 3.2877895e-5, 0.00013480934, 0.0153387, -0.00012138375, 0.16079679],
    },
    Saved {
        name: "DeEsser without its frequency",
        json: r#"{"effect":"deesser","enabled":true,"params":{"threshold":{"value":{"Float":-30.0}},"reduction":{"value":{"Float":18.0}}}}"#,
        clip: [0.07912164, -0.044062775, 0.00043636956, -0.03502704, 3.3372995e-5, 0.00014618253, 0.015159769, -0.00016593578, 0.15530469],
        track: [0.07912164, -0.044062775, 0.00043636956, -0.03502704, 3.3372995e-5, 0.00014618253, 0.015159769, -0.00016593578, 0.15530469],
    },
    Saved {
        name: "Notch Filter, notches 2 and 3 on, where they sit left out",
        json: r#"{"effect":"notch","enabled":true,"params":{"n2_on":{"value":{"Bool":true}},"n3_on":{"value":{"Bool":true}}}}"#,
        clip: [0.04400163, 0.010076381, -0.0023395303, 0.023288306, -0.00028815106, -0.00028050592, 0.013049579, 0.00028621647, -0.030794708],
        track: [0.04400163, 0.010076381, -0.0023395303, 0.023288306, -0.00028815106, -0.00028050595, 0.013049579, 0.00028621647, -0.030794706],
    },
    Saved {
        name: "Scientific Filter without a value",
        json: r#"{"effect":"scientific_filter","enabled":true,"params":{}}"#,
        clip: [0.073997766, -0.12290028, 0.0006843098, -0.01184489, -9.918509e-5, -0.00011735224, 0.04074977, -0.00021588108, 0.16966507],
        track: [0.073997766, -0.12290027, 0.0006843098, -0.01184489, -9.918509e-5, -0.00011735223, 0.04074977, -0.00021588108, 0.16966507],
    },
    Saved {
        name: "Chorus/Flanger without a value",
        json: r#"{"effect":"chorus_flanger","enabled":true,"params":{}}"#,
        clip: [0.045275446, -0.0068499213, 0.000773028, 0.0033269296, 0.00053820596, -4.5189627e-5, 0.0087342635, 7.788204e-5, 0.070620626],
        track: [0.045275446, -0.006849922, 0.00077302806, 0.0033269317, 0.00053820596, -4.5189645e-5, 0.008734264, 7.7882054e-5, 0.07062063],
    },
    Saved {
        name: "Flanger without a value",
        json: r#"{"effect":"flanger","enabled":true,"params":{}}"#,
        clip: [0.05916699, -0.06596471, -0.00020122755, -0.006863186, -8.433375e-5, 0.00016036499, -0.028112223, 0.00016285437, 0.18324883],
        track: [0.05916699, -0.06596471, -0.00020122754, -0.0068631875, -8.4333755e-5, 0.00016036499, -0.028112223, 0.00016285435, 0.18324883],
    },
    Saved {
        name: "Phaser without a value",
        json: r#"{"effect":"phaser","enabled":true,"params":{}}"#,
        clip: [0.06977803, -0.09987872, 0.00066417444, 0.015448103, -8.113572e-5, 0.00019107877, -0.007125535, -2.4401557e-5, 0.20319557],
        track: [0.069778025, -0.09987872, 0.0006641745, 0.015448102, -8.1135724e-5, 0.00019107877, -0.0071255346, -2.4401557e-5, 0.20319557],
    },
    Saved {
        name: "Convolution Reverb, Room Size 45 %",
        json: r#"{"effect":"convolution_reverb","enabled":true,"params":{"impulse":{"value":{"Choice":2}},"room_size":{"value":{"Float":45.0}},"mix":{"value":{"Float":60.0}}}}"#,
        clip: [0.043367304, -0.038101707, -0.021379093, -0.015903952, 0.01951171, -0.050610296, 0.037623346, -0.01748283, 0.08039422],
        track: [0.043367304, -0.03810169, -0.021379085, -0.015903955, 0.019511718, -0.050610285, 0.03762335, -0.017482834, 0.080394216],
    },
    Saved {
        name: "Convolution Reverb, Room Size 20 %, channels apart",
        json: r#"{"effect":"convolution_reverb","enabled":true,"params":{"reference_stereo":{"value":{"Bool":true}},"room_size":{"value":{"Float":20.0}},"mix":{"value":{"Float":100.0}}}}"#,
        clip: [0.08065306, 0.17965184, -0.0014425477, 0.044464268, -0.0054369764, 0.0075345216, -0.018246876, -0.00056923635, -0.18799491],
        track: [0.08065306, 0.17965181, -0.0014425496, 0.044464264, -0.0054369722, 0.007534511, -0.01824688, -0.0005692355, -0.18799494],
    },
];

/// The RMS (both sides) and eight samples (four of each side) of 0.3 s of the mix.
fn heard(e: &EffectInstance, on_track: bool) -> [f32; 9] {
    let mut r = Rig::new(&[voice]);
    if on_track {
        r.track(0).effects.push(e.clone());
    } else {
        r.track(0).items[0].effects.push(e.clone());
    }
    let out = r.mix_cut(96_000, 14_400, &[1024, 700], None);
    let rms = (out.iter().flatten().map(|v| f64::from(*v).powi(2)).sum::<f64>() / 28_800.0).sqrt();
    let mut seen = [rms as f32; 9];
    for (k, s) in seen.iter_mut().skip(1).enumerate() {
        *s = out[k / 4][777 + 3_301 * (k % 4) + 53 * (k / 4)];
    }
    seen
}

#[test]
fn saved_effects_sound_as_they_did() {
    for s in SAVED {
        let e: EffectInstance = serde_json::from_str(s.json).unwrap_or_else(|e| panic!("{}: {e}", s.name));
        for (on_track, then) in [(false, s.clip), (true, s.track)] {
            let now = heard(&e, on_track);
            // the platforms' sines and FFTs differ in the last bits
            let worst = now.iter().zip(then).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
            assert!(worst < 2e-5, "{} (on a track: {on_track}): {now:?}, then {then:?}", s.name);
        }
        // and what the file holds is no new instance
        let new = filmcraft_project::find_effect(&e.effect).unwrap().instance();
        assert!(heard(&new, false).iter().zip(s.clip).any(|(a, b)| (a - b).abs() > 1e-3), "{}: a new instance sounds the same", s.name);
    }
}
