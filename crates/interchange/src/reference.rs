//! Effects that act like the reference only on new instances, through FCP7 XML and FCPXML.
//!
//! A new instance of such an effect carries a hidden flag in its parameter map
//! ([`filmcraft_project::effect::REFERENCE_SIGN`]); an instance saved before the change has none
//! and keeps the old behaviour. These formats carry declared parameters only, so the flag is not
//! written. They hold the reference's directions, as files from the reference do: an instance
//! without the flag is written with its affected values negated, keyframes included, so the file
//! shows the same picture, and every instance read back is built by `EffectDef::instance` and so
//! carries the flag. OTIO keeps the whole instance, flag and all, and does not come through here.

use std::borrow::Cow;

use filmcraft_project::effect::{REFERENCE_SIGN, reference_sign_params};
use filmcraft_project::{EffectInstance, ParamValue};

/// Whether `e` carries the hidden [`REFERENCE_SIGN`] flag.
fn has_reference_sign(e: &EffectInstance) -> bool {
    matches!(e.param(REFERENCE_SIGN).map(|p| &p.value), Some(ParamValue::Bool(true)))
}

/// `e` as FCP7 XML and FCPXML hold it: unchanged for a new instance, and with the parameters
/// [`reference_sign_params`] names negated (static value and keyframes) for an instance saved
/// before its effect turned the reference's way.
pub(crate) fn as_written(e: &EffectInstance) -> Cow<'_, EffectInstance> {
    let signed = reference_sign_params(&e.effect);
    if signed.is_empty() || has_reference_sign(e) {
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
