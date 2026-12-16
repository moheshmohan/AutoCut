//! `effects.deleteKeyframes`: delete keys across effect and mask parameters (and across the
//! clips Effect Controls shows) in one undoable edit. With Effect Controls focused, Delete and
//! Backspace remove the selected keys with it instead of the clip (upstream #5979). Every
//! reference is checked before anything changes, so a bad one deletes nothing.
//! Ported from upstream FilmCraft's `keyframe_move::delete_many` (in `1dc07fdfa`, used by
//! `9a2f4f4df`).
use std::collections::{BTreeMap, HashSet};

use filmcraft_project::{ClipId, Param, Sequence};
use filmcraft_time::Tick;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Result, Session, commands::bad};

pub(crate) const COMMAND: &str = "effects.deleteKeyframes";
/// The most keys one request may name. Higher than `effects.moveKeyframes`' 4096: Select All on a
/// motion-tracked clip selects a key per frame, and deleting them is linear in their number.
const MAX_KEYS: usize = 1 << 16;
/// The longest parameter id a reference may carry.
const MAX_PARAM_LEN: usize = 256;

/// A keyframe reference, as Effect Controls' selection and `effects.moveKeyframes` write it.
#[derive(Clone, Deserialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
struct Key {
    clip: u64,
    effect: usize,
    param: String,
    #[serde(default)]
    mask: Option<usize>,
    time: Tick,
}

/// One parameter's keys: clip, effect index, mask index, parameter id.
type Lane = (u64, usize, Option<usize>, String);

fn param<'a>(sequence: &'a Sequence, lane: &Lane) -> Result<&'a Param> {
    let (_, it) = sequence.find_item(ClipId(lane.0)).ok_or_else(|| bad(COMMAND, "clip does not exist"))?;
    let effect = it.effects.get(lane.1).ok_or_else(|| bad(COMMAND, "effect does not exist"))?;
    match lane.2 {
        Some(mask) => effect.masks.get(mask).and_then(|m| m.param(&lane.3)),
        None => effect.params.get(&lane.3),
    }
    .ok_or_else(|| bad(COMMAND, "parameter does not exist"))
}

fn param_mut<'a>(sequence: &'a mut Sequence, lane: &Lane) -> Result<&'a mut Param> {
    let (_, it) = sequence.find_item_mut(ClipId(lane.0)).ok_or_else(|| bad(COMMAND, "clip does not exist"))?;
    let effect = it.effects.get_mut(lane.1).ok_or_else(|| bad(COMMAND, "effect does not exist"))?;
    match lane.2 {
        Some(mask) => effect.masks.get_mut(mask).and_then(|m| m.param_mut(&lane.3)),
        None => effect.params.get_mut(&lane.3),
    }
    .ok_or_else(|| bad(COMMAND, "parameter does not exist"))
}

/// `effects.deleteKeyframes {keyframes: [{clip, effect, param, mask?, time}]}`: removes every
/// named key in one edit (one undo step), or nothing when any reference is unreadable, repeated
/// or names a key that does not exist. `time` is the key's media time, as in the selection. A
/// parameter left without keys keeps the value of its key named last, as `effects.deleteKeyframe`
/// keeps the value of the key it removes.
pub(crate) fn delete_many(s: &mut Session, p: &Value) -> Result<Value> {
    // an unreadable target (not a list) is an error, never "everything" or "the selection"
    let raw = p.get("keyframes").and_then(Value::as_array).ok_or_else(|| bad(COMMAND, "need keyframes (a list of keyframe references)"))?;
    if raw.is_empty() || raw.len() > MAX_KEYS {
        return Err(bad(COMMAND, "keyframe count must be between 1 and 65536"));
    }
    let keys: Vec<Key> = serde_json::from_value(Value::Array(raw.clone())).map_err(|_| bad(COMMAND, "invalid keyframe reference"))?;
    let mut unique = HashSet::with_capacity(keys.len());
    if keys.iter().any(|key| key.param.len() > MAX_PARAM_LEN || !unique.insert(key.clone())) {
        return Err(bad(COMMAND, "duplicate or invalid keyframe reference"));
    }
    let count = keys.len();
    // the keys of each parameter, and the one named last there
    let mut lanes: BTreeMap<Lane, (HashSet<Tick>, Tick)> = BTreeMap::new();
    for key in keys {
        let entry = lanes.entry((key.clip, key.effect, key.mask, key.param)).or_insert_with(|| (HashSet::new(), key.time));
        entry.0.insert(key.time);
        entry.1 = key.time;
    }
    // check every reference before the edit, so a bad one leaves the project untouched
    let q = s.active_sequence().ok_or(crate::EngineError::NoSequence)?;
    for (lane, (times, _)) in &lanes {
        let present: HashSet<Tick> = param(q, lane)?.keyframes.iter().map(|k| k.time).collect();
        if !times.is_subset(&present) {
            return Err(bad(COMMAND, "keyframe does not exist"));
        }
    }
    s.edit_sequence("Delete Keyframes", |sequence, _, _| {
        for (lane, (times, last)) in &lanes {
            let prm = param_mut(sequence, lane)?;
            let kept = prm.keyframes.iter().find(|k| k.time == *last).map(|k| k.value.clone());
            prm.keyframes.retain(|k| !times.contains(&k.time));
            if prm.keyframes.is_empty()
                && let Some(value) = kept
            {
                prm.value = value;
            }
        }
        Ok(())
    })?;
    Ok(json!({"removed": count}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::Keyframe;
    use std::sync::Arc;

    fn fixture() -> (Session, Vec<Value>) {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
        let mut keys = Vec::new();
        for (param, seconds) in [("scale", 0.5), ("scale", 1.0), ("rotation", 1.5)] {
            s.execute("playhead.set", json!({"seconds":seconds})).unwrap();
            s.execute("effects.addKeyframe", json!({"clip":clip.0,"effect":"motion","param":param})).unwrap();
            let it = s.active_sequence().unwrap().find_item(clip).unwrap().1;
            let effect = it.effects.iter().position(|e| e.effect == "motion").unwrap();
            keys.push(json!({"clip":clip.0,"effect":effect,"param":param,"time":it.source_time_at(s.playhead()).0}));
        }
        (s, keys)
    }

    fn values(s: &Session, key: &Value) -> Vec<Keyframe> {
        let it = s.active_sequence().unwrap().find_item(ClipId(key["clip"].as_u64().unwrap())).unwrap().1;
        it.effects[key["effect"].as_u64().unwrap() as usize].params[key["param"].as_str().unwrap()].keyframes.clone()
    }

    /// Upstream's `deleting_keys_across_lanes_is_atomic_and_undoable`.
    #[test]
    fn deleting_keys_across_lanes_is_atomic_and_undoable() {
        let (mut session, keys) = fixture();
        let original = session.project.clone();
        let undo = session.history.undo.len();
        let mut missing = keys[2].clone();
        missing["param"] = json!("missing");
        for request in [json!([keys[0], missing]), json!([keys[0], keys[0]]), json!([])] {
            assert!(session.execute(COMMAND, json!({"keyframes": request})).is_err());
            assert!(Arc::ptr_eq(&session.project, &original));
            assert_eq!(session.history.undo.len(), undo);
        }
        let r = session.execute(COMMAND, json!({"keyframes": [keys[0], keys[2]]})).unwrap();
        assert_eq!(r["removed"], 2);
        assert_eq!(values(&session, &keys[0]).len(), 1);
        assert!(values(&session, &keys[2]).is_empty());
        assert_eq!(session.history.undo.len(), undo + 1);
        session.undo();
        assert_eq!(serde_json::to_value(&session.project).unwrap(), serde_json::to_value(original).unwrap());
    }

    /// Unreadable targets and hostile references delete nothing: a string or a number instead
    /// of a list never means "every key", and a reference to a key that is not there, an
    /// effect index past the end or an oversized request leaves the project as it was.
    #[test]
    fn unreadable_and_hostile_requests_delete_nothing() {
        let (mut s, keys) = fixture();
        let before = s.project.clone();
        let undo = s.history.undo.len();
        let mut elsewhere = keys[0].clone();
        elsewhere["time"] = json!(keys[0]["time"].as_i64().unwrap() + 1);
        for request in [
            json!({}),
            json!({"keyframes": "all"}),
            json!({"keyframes": 5}),
            json!({"keyframes": null}),
            json!({"keyframes": {"clip": keys[0]["clip"]}}),
            json!({"keyframes": [keys[0], elsewhere]}),
            json!({"keyframes": [{"clip": keys[0]["clip"], "effect": u64::MAX, "param": "scale", "time": 0}]}),
            json!({"keyframes": [{"clip": u64::MAX, "effect": 0, "param": "scale", "time": 0}]}),
            json!({"keyframes": [{"clip": keys[0]["clip"], "effect": 0, "param": "x".repeat(300), "time": 0}]}),
            json!({"keyframes": [{"clip": keys[0]["clip"], "effect": 0, "param": "scale", "time": "soon"}]}),
            json!({"keyframes": [{"clip": keys[0]["clip"], "effect": 0, "param": "scale", "mask": 7, "time": 0}]}),
            json!({"keyframes": [{"clip": keys[0]["clip"], "effect": 0, "param": "scale", "time": 0, "extra": 1}]}),
            json!({"keyframes": vec![keys[0].clone(); MAX_KEYS + 1]}),
        ] {
            assert!(s.execute(COMMAND, request.clone()).is_err(), "{request}");
            assert!(Arc::ptr_eq(&before, &s.project), "{request}");
            assert_eq!(s.history.undo.len(), undo);
        }
    }

    /// The last key of a parameter leaves its value as the parameter's still value, as
    /// `effects.deleteKeyframe` does.
    #[test]
    fn deleting_every_key_of_a_parameter_keeps_a_value() {
        let (mut s, keys) = fixture();
        let last = values(&s, &keys[1])[1].value.clone();
        s.execute(COMMAND, json!({"keyframes": [keys[0], keys[1]]})).unwrap();
        let it = s.active_sequence().unwrap().find_item(ClipId(keys[0]["clip"].as_u64().unwrap())).unwrap().1;
        let scale = it.effect("motion").unwrap().param("scale").unwrap();
        assert!(scale.keyframes.is_empty());
        assert_eq!(serde_json::to_value(&scale.value).unwrap(), serde_json::to_value(&last).unwrap());
    }
}
