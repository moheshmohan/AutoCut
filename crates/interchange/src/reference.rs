//! Effects that act like the reference only on new instances, through FCP7 XML and FCPXML.
//!
//! A new instance of such an effect carries a hidden flag in its parameter map
//! ([`filmcraft_project::effect::REFERENCE_SIGN`], [`REFERENCE_STEREO`]); an instance saved before
//! the change has none and keeps the old behaviour. These formats carry declared parameters only,
//! so the flags are not written. They hold the reference's behaviour, as files from the reference
//! do: an instance without the sign flag is written with its affected values negated, keyframes
//! included, so the file shows the same picture, and every instance read back is built by
//! `EffectDef::instance` and so carries the flags. What a file read back can't show as it was is
//! warned about on export. OTIO keeps the whole instance, flags and all, and does not come
//! through here.
//!
//! [`carried_flag`] names the flags that are written after all: those of effects whose files must
//! keep reading as they did. A file without the flag gives an instance without it.

use std::borrow::Cow;
use std::collections::BTreeSet;

use filmcraft_project::effect::{CONVOLUTION_ROOM_DECAY, DYNAMICS_HELD_LEVEL, REFERENCE_SIGN, REFERENCE_STEREO, reference_sign_params};
use filmcraft_project::{EffectDef, EffectInstance, ItemId, ItemKind, ParamValue, Project, Sequence};

use crate::Report;

/// Whether `e` carries the hidden flag `flag`, set.
fn flagged(e: &EffectInstance, flag: &str) -> bool {
    matches!(e.param(flag).map(|p| &p.value), Some(ParamValue::Bool(true)))
}

/// The hidden flag FCP7 XML and FCPXML carry for `effect`, as one parameter more than it declares.
/// A new instance written with it comes back as it was; a file written before the flag existed, or
/// by another application, has none, and its effect sounds as it always has when read.
pub(crate) fn carried_flag(effect: &str) -> Option<&'static str> {
    match effect {
        "dynamics_rack" => Some(DYNAMICS_HELD_LEVEL),
        "convolution_reverb" => Some(CONVOLUTION_ROOM_DECAY),
        _ => None,
    }
}

/// The audio effects whose starting values moved (#6402, #6411, #6500) after files that leave
/// values out were written: AutoCut's FCPXML had no on/off switches once, a project saved without a
/// field is written without it, and other applications write what they like.
const MOVED_DEFAULTS: &[&str] = &["dynamics_rack", "deesser", "notch", "scientific_filter", "chorus_flanger", "flanger", "phaser"];

/// The instance an effect read from FCP7 XML or FCPXML starts from, before the file's own values go
/// in: a new one, without its [`carried_flag`] unless the file has it (`flag_in_file`). For the
/// effects [`MOVED_DEFAULTS`] names, a value the file leaves out is the one a saved instance without
/// it has ([`EffectInstance::missing_value`]), so the file sounds as it did, not as a new effect.
pub(crate) fn as_read(d: &EffectDef, flag_in_file: bool) -> EffectInstance {
    let mut inst = d.instance();
    if !flag_in_file && let Some(flag) = carried_flag(d.id) {
        inst.params.remove(flag);
    }
    if MOVED_DEFAULTS.contains(&d.id) {
        for pd in &d.params {
            let v = inst.missing_value(pd).clone();
            if let Some(p) = inst.params.get_mut(pd.id) {
                p.value = v;
            }
        }
    }
    inst
}

/// `e` as FCP7 XML and FCPXML hold it: unchanged for a new instance, and with the parameters
/// [`reference_sign_params`] names negated (static value and keyframes) for an instance saved
/// before its effect turned the reference's way.
pub(crate) fn as_written(e: &EffectInstance) -> Cow<'_, EffectInstance> {
    let signed = reference_sign_params(&e.effect);
    if signed.is_empty() || flagged(e, REFERENCE_SIGN) {
        return Cow::Borrowed(e);
    }
    let mut out = e.clone();
    // a saved Lens Distortion leaves its uncovered corners transparent: the file says Fill Alpha off
    // (#6510), so the instance read back, which fills like the reference, keeps them so
    if e.effect == "lens_distortion" {
        out.params.entry("fill_alpha".to_string()).or_insert_with(|| filmcraft_project::Param::new(ParamValue::Bool(false)));
    }
    for id in signed {
        let Some(p) = out.params.get_mut(*id) else { continue };
        for v in std::iter::once(&mut p.value).chain(p.keyframes.iter_mut().map(|k| &mut k.value)) {
            if let ParamValue::Float(x) = v {
                *x = -*x;
            }
        }
    }
    Cow::Owned(out)
}

/// `root` and every sequence an export of it writes (the sequences nested in it at any depth, and
/// those subclips are cut from), each once. Cycle-safe through the visited set.
fn written_sequences(project: &Project, root: ItemId) -> Vec<&Sequence> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        match project.item(id).map(|i| &i.kind) {
            Some(ItemKind::Sequence(s)) => {
                pending.extend(s.all_tracks().flat_map(|t| &t.items).map(|it| it.item).filter(|i| !seen.contains(i)));
                out.push(&**s);
            }
            Some(ItemKind::Subclip { parent, .. }) => pending.push(*parent),
            _ => {}
        }
    }
    out
}

/// Warns, once per export of `seq` to FCP7 XML (`fcpxml` false) or FCPXML, about the instances in
/// any sequence the file holds that a file read back can't give back as they are.
pub(crate) fn warn_flag_loss(project: &Project, seq: ItemId, fcpxml: bool, report: &mut Report) {
    let (mut mono, mut fft, mut leaks) = (false, false, false);
    let (mut lens_picture, mut lens_fill_keys) = (0, 0);
    for e in written_sequences(project, seq).into_iter().flat_map(|s| s.all_tracks()).flat_map(|t| &t.items).flat_map(|it| &it.effects) {
        // a Convolution Reverb saved before FilmCraft kept the channels apart sums its input to
        // mono; the file's reader keeps them apart (upstream FilmCraft 96c27d585, 120a2c44f, 62488f466)
        mono |= e.effect == "convolution_reverb" && !flagged(e, REFERENCE_STEREO);
        // a saved Light Leaks keeps the earlier noise look; one read back draws the washes
        // (upstream FilmCraft 2c64eb63e)
        leaks |= e.effect == "light_leaks" && !e.uses_light_leak_washes();
        // Lens Distortion (upstream FilmCraft 25d28ee74, 302f9fe34, 7b9453faa): a saved instance
        // that bends or decentres keeps its values in the file, but one read back follows the
        // reference model, so the picture differs; and neither format writes the keys of a colour,
        // so an animated Fill Color comes back as its stored colour (AutoCut's FCPXML keeps a static
        // Fill Alpha and Fill Color, so only the keys are lost there)
        if e.effect == "lens_distortion" {
            let used = |id: &str| e.param(id).is_some_and(|p| p.is_animated() || p.value.as_f64().is_some_and(|v| v != 0.0));
            let saved = !flagged(e, REFERENCE_SIGN);
            lens_picture += u32::from(saved && ["curvature", "v_decentering", "h_decentering"].into_iter().any(used));
            // the stored colour and every key: a colour animated from white to red is tinted though its stored value is white
            let tinted = e
                .param("fill_color")
                .is_some_and(|p| std::iter::once(&p.value).chain(p.keyframes.iter().map(|k| &k.value)).any(|v| v.as_color().is_some_and(|c| c != [1.0; 4])));
            lens_fill_keys += u32::from(!saved && tinted && e.param("fill_color").is_some_and(|p| p.is_animated()));
        }
        // a saved FFT Filter curve that is (or may be) Linear runs on a log axis; a file read back
        // runs Linear in hertz, and one without Interpolation comes back Linear, not Smooth
        // (upstream FilmCraft ee805ecba)
        fft |= e.effect == "fft_filter"
            && !e.uses_linear_fft_hz()
            && e.param("interp").is_none_or(|p| p.value == ParamValue::Choice(0) || p.keyframes.iter().any(|k| k.value == ParamValue::Choice(0)));
    }
    let format = if fcpxml { "FCPXML" } else { "FCP7 XML" };
    for _ in 0..lens_picture {
        report.warn("A Lens Distortion saved before FilmCraft matched the reference keeps its values in this file, but a file read back bends and decentres by the reference model: the picture differs.");
    }
    for _ in 0..lens_fill_keys {
        report.warn(format!("{format} cannot hold Lens Distortion's animated Fill Color: the file keeps the stored colour without its keyframes."));
    }
    if leaks {
        report.warn("A saved Light Leaks effect will look different when this file is opened. Use a FilmCraft project or OTIO to keep its original look.");
    }
    if fft {
        report.warn("A saved FFT Filter curve may change when this file is opened. Use a FilmCraft project or OTIO to keep its original sound.");
    }
    // one note covers all of them
    if mono {
        report.warn(
            "A Convolution Reverb in this project sums its input to mono. This format cannot keep that: the file's reader keeps the channels apart. Use a FilmCraft project or OTIO to retain the mono sum.",
        );
    }
}
