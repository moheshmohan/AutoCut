//! `provenance.restore`'s last step: a missing clip's Google Photos source picked again by the
//! picker agent ([`crate::photos::pick_driven`] with the items' capture times, the request
//! FrameAtlas's finds use), in one picking session and one browser tab for all of them. It drives
//! Chrome with the real mouse and keyboard under the `chrome` lock, so the engine runs it only
//! with `allowChrome` and the user at the desk. What comes back is Google's re-encode of a video,
//! never the original bytes.

use std::sync::Arc;

use filmcraft_engine::provenance_restore::{RepickWanted, Repicked, Repicker};
use filmcraft_gphotos::{GooglePhotos, PickOptions, PickOutcome};

/// The picker agent as `provenance.restore` asks it.
pub struct AgentRepicker;

impl Repicker for AgentRepicker {
    fn ready(&self) -> Result<(), String> {
        crate::photos::pick_readiness()
    }

    fn repick(&self, wanted: &[RepickWanted], progress: &mut dyn FnMut(&str), cancelled: &dyn Fn() -> bool) -> Result<Vec<Repicked>, String> {
        let request = crate::photos::items_request(wanted.iter().map(|w| (w.captured.as_str(), w.kind)))?;
        let wait = crate::photos::items_wait(&request);
        let max = u32::try_from(wanted.len()).unwrap_or(filmcraft_gphotos::api::MAX_PICK).clamp(1, filmcraft_gphotos::api::MAX_PICK);
        let gp = GooglePhotos::configured().map_err(|e| e.to_string())?;
        let opts = PickOptions { max_items: Some(max), wait, resume: None, open_browser: true, since: None, videos_only: false };
        let driven = crate::photos::pick_driven(&gp, &opts, Some(request), progress, cancelled).map_err(|e| e.to_string())?;
        let note = driven.agent_note();
        if cancelled() {
            return Err("cancelled".into());
        }
        match driven.outcome {
            PickOutcome::Done(picked) => Ok(picked
                .fetched
                .into_iter()
                .map(|f| Repicked { path: f.path, media_item_id: Some(f.item.id), captured: Some(f.item.created).filter(|c| !c.trim().is_empty()) })
                .collect()),
            PickOutcome::Pending(_) => Err(match note {
                Some(n) => format!("nothing was picked in time ({n})"),
                None => "nothing was picked in time".to_string(),
            }),
        }
    }
}

/// The re-picker hosts install in `Session::provenance.repicker`.
pub fn repicker() -> Arc<dyn Repicker> {
    Arc::new(AgentRepicker)
}
