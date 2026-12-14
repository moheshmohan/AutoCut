//! Models of AutoCut's own panels: their state, the engine commands their buttons run and the
//! jobs they follow, with no drawing (AV403, the model/view split of the UI upgrade plan). A
//! panel (`src/panels/`) draws a model's state and hands back what the user did; the model does
//! the rest against the engine [`filmcraft_engine::Session`].
//!
//! The models use only the engine, serde and the interface strings (`tl!`), not the drawing
//! toolkit, the app or the panels, so they can move to another interface as they are; a test
//! below keeps it so. Their state is the panels' `UiState` drafts, which agents read and set
//! with `ui.set`, under the same serde names as before the split.
//!
//! - [`showcase`]: the Showcase panel (review an AutoCut showcase, then build it).
//! - [`templates`]: the Templates panel and Save as Template.
//! - [`generate_audio`]: the Generate Audio panel and its music preview.
//! - [`export`]: Export mode's Destinations and publishing, its uploads after an export, and the
//!   rows AutoCut added to its Media File settings.
//! - [`tts`]: the Text to Speech panel (cloning, emotion, the Malayalam voice styles, the strict
//!   check and the model downloads).
//! - [`review`]: the Program monitor's Comment tool.
//! - [`motion_track`]: the Program monitor's Track tool (Track Object).
//! - [`aim360`]: aiming a 360° clip's camera by hand on the Program monitor.
//! - [`safe_zones`]: the monitors' Platform Safe Zones.
//! - [`object_mask`]: the Object Mask tool on the Program monitor.

pub mod aim360;
pub mod export;
pub mod generate_audio;
pub mod motion_track;
pub mod object_mask;
pub mod review;
pub mod safe_zones;
pub mod showcase;
pub mod templates;
pub mod tts;

use serde_json::Value;

/// Merge `patch` into `v`: objects field by field (recursively), anything else replaced. What
/// `ui.set` does with a panel's draft.
pub fn merge(v: &mut Value, patch: &Value) {
    match (v, patch) {
        (Value::Object(o), Value::Object(p)) => {
            for (k, pv) in p {
                match o.get_mut(k) {
                    Some(cur) => merge(cur, pv),
                    None => {
                        o.insert(k.clone(), pv.clone());
                    }
                }
            }
        }
        (v, p) => *v = p.clone(),
    }
}

/// `s` cut to at most `n` characters (on a character boundary).
pub fn cap_chars(s: &mut String, n: usize) {
    if s.chars().count() > n {
        *s = s.chars().take(n).collect();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The models never reach for the drawing toolkit, the app or the panels: they move to
    /// another interface as they are. (The names are put together here so this file passes too.)
    #[test]
    fn models_stay_free_of_the_toolkit() {
        let forbidden =
            [["e", "gui"].concat(), ["e", "frame"].concat(), ["Filmcraft", "App"].concat(), ["crate::", "panels"].concat(), ["crate::", "dock"].concat()];
        let dir = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src/models"));
        let mut files = 0;
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            files += 1;
            let text = std::fs::read_to_string(&path).unwrap();
            for word in &forbidden {
                assert!(!mentions(&text, word), "{} mentions `{word}`", path.display());
            }
        }
        assert!(files >= 9, "the models' files: {files}");
    }

    /// `word` appears where a name starts, not inside a longer one: "Reframe" and this crate's
    /// own name don't count, while the toolkit's paths and its `_extras` crate do.
    fn mentions(text: &str, word: &str) -> bool {
        text.match_indices(word).any(|(at, _)| text[..at].chars().next_back().is_none_or(|c| !(c.is_alphanumeric() || c == '_')))
    }

    #[test]
    fn a_name_inside_a_longer_one_is_not_a_mention() {
        let toolkit = ["e", "frame"].concat();
        assert!(!mentions("Auto Reframe and reframe360", &toolkit));
        assert!(mentions(&format!("use {toolkit}::App;"), &toolkit));
        assert!(mentions(&format!("({toolkit}_extras"), &toolkit));
        let ui = ["e", "gui"].concat();
        assert!(!mentions(&format!("filmcraft_ui_{ui}::models"), &ui));
        assert!(mentions(&format!("{ui}::Ui"), &ui));
    }

    #[test]
    fn merge_patches_objects_and_replaces_the_rest() {
        let mut v = json!({"a": 1, "b": {"c": 2, "d": [1, 2]}, "e": "x"});
        merge(&mut v, &json!({"b": {"c": 3, "d": [9]}, "e": null, "f": true}));
        assert_eq!(v, json!({"a": 1, "b": {"c": 3, "d": [9]}, "e": null, "f": true}));
        let mut s = json!("text");
        merge(&mut s, &json!({"now": "an object"}));
        assert_eq!(s, json!({"now": "an object"}));
    }

    #[test]
    fn cap_chars_cuts_on_characters() {
        let mut s = "ääääé".to_string();
        cap_chars(&mut s, 3);
        assert_eq!(s, "äää");
        let mut short = "ab".to_string();
        cap_chars(&mut short, 3);
        assert_eq!(short, "ab");
    }
}
