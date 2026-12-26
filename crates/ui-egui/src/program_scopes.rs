//! Which picture the Lumetri Scopes read: the one the Program monitor shows, while it is drawn on
//! the GPU (upstream FilmCraft #5390).
//!
//! The scopes used to render every frame a second time, a quarter of the size, to count its
//! pixels. That picture is on the GPU already when Program shows it, so the few pixels the scopes
//! take ([`filmcraft_scopes::picture_steps`]) are copied from it there
//! ([`filmcraft_gpu::PixelPicker`]) and brought back by the scope worker. The traces then move with
//! the picture, also while a value is dragged and Program is a revision behind.
//!
//! The scopes still render their own frame when Program is not on screen or shows something else
//! (one channel, the transparency grid, the CPU compositor), when it is parked on a picture smaller
//! than theirs, and for the rest of the session once a copy has failed. HDR scopes and the
//! Reference monitor's never come here: they need another picture than Program's.
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::wgpu;
use filmcraft_gpu::{PendingPixels, PixelPicker};
use filmcraft_project::ItemId;

use crate::frames::{FrameKey, Target};

/// The scale of the frame the scopes render themselves, and its [`FrameKey::size`].
pub(crate) const OWN_SCALE: f32 = 0.25;
pub(crate) const OWN_SIZE: u32 = 250;

/// What the scopes ask for in a pass of the interface.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ask {
    /// `egui::Context::cumulative_pass_nr`.
    pub pass: u64,
    /// `Session::document_epoch`.
    pub document: u64,
    pub revision: u64,
    pub sequence: ItemId,
    pub frame: i64,
    pub playing: bool,
}

/// Where the scopes get their picture from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Take {
    /// They render the frame themselves.
    Own,
    /// Program is about to show a picture of the sequence: that one, once it is there.
    Wait,
    /// The picture Program shows.
    Shown(FrameKey),
}

/// The scopes' side of the Program monitor's GPU picture.
#[derive(Default)]
pub(crate) struct ProgramScopes {
    /// The pass Program last drew its picture in.
    drawn: Option<u64>,
    /// The pass the scopes last asked in.
    asked: Option<u64>,
    /// The open document and the project revision the scopes first saw it at. A picture of an
    /// earlier revision may be of the project before it, whose sequences can have the same ids.
    document: Option<(u64, u64)>,
    /// The frame and revision one more pass was asked for ([`ProgramScopes::again`]).
    settled: Option<(i64, u64)>,
    picker: Option<PixelPicker>,
    /// A copy failed: the scopes render their own frames from then on.
    failed: Arc<AtomicBool>,
}

impl ProgramScopes {
    /// Where the scopes get the picture of `ask` from, while Program shows `shown`.
    pub(crate) fn choose(&mut self, ask: Ask, shown: Option<FrameKey>) -> Take {
        self.asked = Some(ask.pass);
        let first = match self.document {
            Some((document, first)) if document == ask.document => first,
            _ => {
                self.document = Some((ask.document, ask.revision));
                ask.revision
            }
        };
        // (the panels are drawn in the order of the workspace, so Program may come later in this pass)
        let on_screen = self.drawn.is_some_and(|p| ask.pass.saturating_sub(p) <= 1);
        if !on_screen || self.failed.load(Ordering::Relaxed) {
            return Take::Own;
        }
        match shown.filter(|k| k.target == Target::SequencePlan(ask.sequence) && k.revision >= first) {
            Some(k) if !ask.playing && k.size < OWN_SIZE => Take::Own,
            Some(k) => Take::Shown(k),
            None => Take::Wait,
        }
    }

    /// Whether to ask for one more pass: Program shows another frame than the scopes should and has
    /// not been drawn in this pass. It may have just left the screen, and then the scopes need a
    /// frame of their own. Once a frame and revision, so an interface at rest stays at rest.
    pub(crate) fn again(&mut self, ask: Ask, shown: Option<FrameKey>) -> bool {
        let wanted = (ask.frame, ask.revision);
        self.drawn != Some(ask.pass) && shown.is_none_or(|k| (k.frame, k.revision) != wanted) && self.settled.replace(wanted) != Some(wanted)
    }

    /// Program drew its picture in `pass`, `new` when it was not on screen before. True when the
    /// scopes were drawn earlier in this pass, with the picture before it, and have to look again.
    pub(crate) fn drew(&mut self, pass: u64, new: bool) -> bool {
        self.drawn = Some(pass);
        new && self.asked == Some(pass)
    }

    /// Start copying the scopes' pixels of `picture`; with them, the flag to raise when they never
    /// arrive. `None` when the device refuses, and then every [`choose`](Self::choose) is `Own`.
    pub(crate) fn pick(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        picture: &wgpu::TextureView,
        size: (u32, u32),
    ) -> Option<(PendingPixels, Arc<AtomicBool>)> {
        // (wgpu can panic on a device that was lost, as in `gpu_present`)
        let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if self.picker.is_none() {
                self.picker = PixelPicker::new(device, queue);
            }
            let (x, y) = filmcraft_scopes::picture_steps(usize::try_from(size.0).ok()?, usize::try_from(size.1).ok()?);
            self.picker.as_ref()?.start(picture, size, (u32::try_from(x).ok()?, u32::try_from(y).ok()?))
        }));
        match started.ok().flatten() {
            Some(pixels) => Some((pixels, self.failed.clone())),
            None => {
                self.failed.store(true, Ordering::Relaxed);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEQ: ItemId = ItemId(7);

    fn ask(pass: u64, frame: i64) -> Ask {
        Ask { pass, document: 1, revision: 4, sequence: SEQ, frame, playing: false }
    }

    fn shown(frame: i64) -> Option<FrameKey> {
        Some(FrameKey { target: Target::SequencePlan(SEQ), frame, size: 500, revision: 4, draft: false })
    }

    #[test]
    fn the_scopes_follow_program_only_while_it_is_on_screen() {
        let mut p = ProgramScopes::default();
        assert_eq!(p.choose(ask(10, 3), shown(3)), Take::Own, "Program has not drawn a GPU picture");
        assert!(!p.drew(10, false));
        let there = shown(3).unwrap();
        assert_eq!(p.choose(ask(10, 3), shown(3)), Take::Shown(there), "drawn before the scopes in this pass");
        assert_eq!(p.choose(ask(11, 3), shown(3)), Take::Shown(there), "drawn after them in the last one");
        assert_eq!(p.choose(ask(12, 3), shown(3)), Take::Own, "another panel took its place");
    }

    /// What is on screen while the right picture renders is never another sequence's or project's.
    #[test]
    fn the_scopes_wait_for_a_picture_of_their_sequence() {
        let mut p = ProgramScopes::default();
        p.drew(10, true);
        assert_eq!(p.choose(ask(10, 3), None), Take::Wait);
        let other = shown(3).map(|k| FrameKey { target: Target::SequencePlan(ItemId(8)), ..k });
        assert_eq!(p.choose(ask(10, 3), other), Take::Wait);
        // a stand-in while a value is dragged: an earlier revision of the same project
        let mut later = ask(10, 3);
        later.revision = 9;
        assert_eq!(p.choose(later, shown(3)), Take::Shown(shown(3).unwrap()));
        // another project opened, its sequence with the same id
        later.document = 2;
        assert_eq!(p.choose(later, shown(3)), Take::Wait);
        let of_it = shown(3).map(|k| FrameKey { revision: 9, ..k });
        assert_eq!(p.choose(later, of_it), Take::Shown(of_it.unwrap()));
    }

    #[test]
    fn a_small_parked_picture_is_not_enough() {
        let mut p = ProgramScopes::default();
        p.drew(10, true);
        let small = shown(3).map(|k| FrameKey { size: OWN_SIZE - 1, ..k });
        assert_eq!(p.choose(ask(10, 3), small), Take::Own);
        assert_eq!(p.choose(Ask { playing: true, ..ask(10, 3) }, small), Take::Shown(small.unwrap()));
        p.failed.store(true, Ordering::Relaxed);
        assert_eq!(p.choose(Ask { playing: true, ..ask(10, 3) }, small), Take::Own, "a copy failed");
    }

    /// Scopes drawn before Program see its new picture in one more pass, and Program leaving the
    /// screen is noticed; neither keeps the interface drawing.
    #[test]
    fn one_more_pass_when_the_scopes_were_too_early() {
        let mut p = ProgramScopes::default();
        p.drew(10, true);
        // the scopes first, then Program with the frame that has just become ready
        p.choose(ask(11, 4), shown(3));
        assert!(p.again(ask(11, 4), shown(3)), "Program may be gone");
        assert!(p.drew(11, true), "the scopes were drawn with the picture before");
        p.choose(ask(12, 4), shown(4));
        assert!(!p.again(ask(12, 4), shown(4)));
        assert!(!p.drew(12, false), "nothing new");
        // still rendering: asked for once, not in every pass
        p.choose(ask(13, 5), shown(4));
        assert!(p.again(ask(13, 5), shown(4)));
        p.drew(13, false);
        p.choose(ask(14, 5), shown(4));
        assert!(!p.again(ask(14, 5), shown(4)));
        // Program first: the scopes that follow see what it drew
        assert!(!p.drew(15, true));
        p.choose(ask(15, 6), shown(5));
        assert!(!p.again(ask(15, 6), shown(5)));
    }
}
