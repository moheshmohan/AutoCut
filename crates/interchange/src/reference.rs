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

use std::borrow::Cow;
use std::collections::BTreeSet;

use filmcraft_project::effect::{REFERENCE_SIGN, REFERENCE_STEREO, reference_sign_params};
use filmcraft_project::{EffectInstance, ItemId, ItemKind, ParamValue, Project, Sequence};

use crate::Report;

/// Whether `e` carries the hidden flag `flag`, set.
fn flagged(e: &EffectInstance, flag: &str) -> bool {
    matches!(e.param(flag).map(|p| &p.value), Some(ParamValue::Bool(true)))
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
    let _ = fcpxml;
    let (mut mono, mut fft) = (false, false);
    for e in written_sequences(project, seq).into_iter().flat_map(|s| s.all_tracks()).flat_map(|t| &t.items).flat_map(|it| &it.effects) {
        // a Convolution Reverb saved before FilmCraft kept the channels apart sums its input to
        // mono; the file's reader keeps them apart (upstream FilmCraft 96c27d585, 120a2c44f, 62488f466)
        mono |= e.effect == "convolution_reverb" && !flagged(e, REFERENCE_STEREO);
        // a saved FFT Filter curve that is (or may be) Linear runs on a log axis; a file read back
        // runs Linear in hertz, and one without Interpolation comes back Linear, not Smooth
        // (upstream FilmCraft ee805ecba)
        fft |= e.effect == "fft_filter"
            && !e.uses_linear_fft_hz()
            && e.param("interp").is_none_or(|p| p.value == ParamValue::Choice(0) || p.keyframes.iter().any(|k| k.value == ParamValue::Choice(0)));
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
