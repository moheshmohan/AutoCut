//! Sequence evaluation and the CPU reference compositor.
//!
//! [`render_sequence`] turns (project, sequence, time, scale) into a premultiplied linear-light
//! image. Tracks composite bottom (V1) to top. Per item: fetch the source frame at the mapped media
//! time (already reduced for low-resolution playback), run standard effects, then the fixed effects
//! (Motion → Opacity/blend), then composite. Transitions combine outgoing/incoming layers.
//!
//! The same code renders monitors, thumbnails and exports, and is the oracle for the GPU path.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod audio;
pub mod audio_fx;
pub mod blend;
pub mod color_balance;
pub mod color_match;
pub mod colorman;
pub mod creator_fx;
pub mod denoise;
pub mod depth;
pub mod effects;
pub mod flow;
pub mod gpufx;
pub mod graphic_clip;
pub mod graphics;
pub mod image;
pub mod lumetri_cube;
pub mod lumetri_presets;
pub mod luts;
pub mod mask;
pub mod mix_stream;
pub mod mixer;
pub mod multicam;
pub mod object_track;
pub mod offline;
pub mod plan;
pub mod prefetch;
pub mod preview;
pub mod reframe;
pub mod remix;
pub mod safe_zones;
pub mod scene;
pub mod subject;
pub mod text_units;
pub mod track;
pub mod transitions;
pub mod vfx;
pub mod vr;
pub mod vr_motion;
pub mod vr_seam;
pub mod vr_source;

use std::sync::Arc;

use filmcraft_frame::{PixelData, VideoFrame, pool};
use filmcraft_geom::{Affine, Vec2};
use filmcraft_media::{FrameRequest, SharedSource};
use filmcraft_project::{ItemId, ItemKind, ParamValue, Project, Sequence, TrackItem};
use filmcraft_time::{Tick, TimeDisplay, format_time};

pub use blend::Blend;
pub use image::Image;
pub use mix_stream::MixStream;

/// Resolves project items to media sources (the engine owns the media pool).
pub trait SourceProvider: Sync {
    fn source(&self, item: ItemId) -> Option<SharedSource>;
    /// The media's copy with the room's echo taken out (`audio.dereverb`), made from its audio
    /// stream `stream`: its sound is the copy's where the copy covers the media, the media's own
    /// elsewhere. Clips with a DeReverb (WPE) effect mix it in. `None`: no copy (the default).
    fn audio_copy(&self, item: ItemId, stream: usize) -> Option<SharedSource> {
        let _ = (item, stream);
        None
    }
}

impl<F: Fn(ItemId) -> Option<SharedSource> + Sync> SourceProvider for F {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        self(item)
    }
}

/// How many nested sequences deep the picture and the sound are followed. Deeper nests draw
/// nothing and are silent, which also ends a sequence that contains itself (only a damaged project
/// has one: the editor refuses the edit).
pub const MAX_NEST_DEPTH: u32 = 8;

/// Largest factor effect sizes (blur radii, median windows…) are scaled up by for a layer decoded
/// larger than its stored media size. Real layers are decoded at or below the source size.
pub(crate) const MAX_EFFECT_PX_SCALE: f32 = 16.0;

#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    /// Output scale relative to the sequence frame size (1.0 = full, 0.5 = ½ resolution…).
    pub scale: f32,
    /// Skip standard effects (fast scrubbing / "Toggle Effects" off).
    pub effects: bool,
    /// Nesting depth guard (see [`MAX_NEST_DEPTH`]).
    pub depth: u32,
    /// Draw the sequence's visible caption tracks over the picture (Program monitor, burn-in on
    /// export). Never applies to nested sequences.
    pub captions: bool,
    /// Return the image in the sequence's working space (HDR exports, scopes) instead of
    /// converting it for an SDR monitor. Only matters for HDR / wide-gamut sequences.
    pub working_output: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self { scale: 1.0, effects: true, depth: 0, captions: false, working_output: false }
    }
}

/// Output size for a sequence at a scale.
///
/// A non-finite or non-positive scale is invalid and falls back to 1.0 rather than being cast to a
/// zero pixel count (which would silently collapse the frame to 1x1).
pub fn output_size(seq: &Sequence, scale: f32) -> (usize, usize) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    (((seq.settings.width as f32 * scale).round() as usize).max(1), ((seq.settings.height as f32 * scale).round() as usize).max(1))
}

/// Render sequence `seq_id` at timeline time `t`.
pub fn render_sequence(project: &Project, seq_id: ItemId, t: Tick, opts: RenderOptions, sources: &dyn SourceProvider) -> Image {
    let Some(seq) = project.sequence(seq_id) else { return Image::new(1, 1) };
    render_seq(project, seq, t, opts, sources)
}

fn render_seq(project: &Project, seq: &Sequence, t: Tick, opts: RenderOptions, sources: &dyn SourceProvider) -> Image {
    render_seq_tracks(project, seq, t, opts, sources, None)
}

/// The frame being composited. It stays unallocated until a layer has to be mixed into it: an
/// opaque bottom layer simply becomes the canvas, which saves a zero-filled image (33 MB at 1080p)
/// and the pass that mixes the layer over it.
struct Canvas {
    img: Option<Image>,
    w: usize,
    h: usize,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Self {
        Self { img: None, w, h }
    }
    fn is_empty(&self) -> bool {
        self.img.is_none()
    }
    /// The image, transparent black when nothing was drawn yet.
    fn get(&mut self) -> &mut Image {
        let (w, h) = (self.w, self.h);
        self.img.get_or_insert_with(|| Image::new(w, h))
    }
    fn set(&mut self, img: Image) {
        self.img = Some(img);
    }
    /// A copy of the current image.
    fn snapshot(&self) -> Image {
        self.img.clone().unwrap_or_else(|| Image::new(self.w, self.h))
    }
    fn into_image(self) -> Image {
        let (w, h) = (self.w, self.h);
        self.img.unwrap_or_else(|| Image::new(w, h))
    }
}

/// What one clip adds to the frame.
pub(crate) enum Layer {
    /// An image the size of the output.
    Full {
        image: Image,
        opacity: f32,
        blend: Blend,
        /// Every pixel has alpha exactly 1.
        opaque: bool,
    },
    /// The only part of the layer that is not transparent: a rectangle with its top-left corner at
    /// (`x`, `y`) of the output (the rest of the layer has alpha 0, which mixes nothing in).
    Region { image: Image, x: usize, y: usize, opacity: f32, blend: Blend },
}

impl Layer {
    /// Whether every pixel of a `w`×`h` output is opaque in this layer.
    fn is_opaque(&self, w: usize, h: usize) -> bool {
        match self {
            Layer::Full { image, opaque, .. } => *opaque || image::is_opaque(&image.px, 1.0),
            // a still is stored with an alpha value for every pixel, so it comes as the region where
            // it is not transparent: all of the output for a photo that fills it
            Layer::Region { image, x, y, .. } => (*x, *y, image.w, image.h) == (0, 0, w, h) && image::is_opaque(&image.px, 1.0),
        }
    }

    /// The layer as an image the size of the output, with its opacity and blend mode.
    fn into_full(self, w: usize, h: usize) -> (Image, f32, Blend) {
        match self {
            Layer::Full { image, opacity, blend, .. } => (image, opacity, blend),
            Layer::Region { image, x, y, opacity, blend } => {
                let mut full = Image::new(w, h);
                // the part of the rectangle that lies inside the output
                let cols = image.w.min(w.saturating_sub(x));
                for ry in 0..image.h.min(h.saturating_sub(y)) {
                    let (from, to) = (ry * image.w * 4, ((y + ry) * w + x) * 4);
                    if let (Some(src), Some(dst)) = (image.px.get(from..from + cols * 4), full.px.get_mut(to..to + cols * 4)) {
                        dst.copy_from_slice(src);
                    }
                }
                (full, opacity, blend)
            }
        }
    }
}

/// The highest clip that should hide every track under it at `t`, and its track: media without
/// alpha that fills the frame at full opacity in Normal, with no effect but Color Grading (which
/// leaves alpha alone) and not through a 360° camera. Only the project is read, so the clip's real
/// picture can still be missing, transparent or of another size (a proxy): check it before leaving
/// the tracks under it out.
pub(crate) fn covering_clip<'a>(project: &Project, seq: &'a Sequence, t: Tick, opts: RenderOptions) -> Option<(usize, &'a TrackItem)> {
    let output = output_size(seq, opts.scale);
    seq.video_tracks.iter().enumerate().skip(1).rev().find_map(|(ti, track)| {
        if !track.enabled || track.transitions.iter().any(|tr| tr.range().contains(t)) {
            return None;
        }
        let item = track.item_at(t).filter(|i| i.enabled && filmcraft_project::vr::reframe_of(i).is_none())?;
        let (_, media, _) = project.resolve_media(item.item)?;
        media.info.video.as_ref().filter(|v| !v.has_alpha)?;
        let mt = item.effect_time_at(t);
        let graded_only = || item.effects.iter().filter(|e| e.enabled && e.def().is_some_and(|d| !d.intrinsic)).all(|e| e.effect == "lumetri");
        if opacity_blend(item, mt) != (1.0, Blend::Normal) || item.has_opacity_masks() || (opts.effects && !graded_only()) {
            return None;
        }
        let size = clip_size(project, item)?;
        let motion = motion_matrix(seq, item, size, clip_par(project, item), mt);
        let m = Affine::scale(opts.scale as f64, opts.scale as f64).then_apply(&motion);
        image::fills_output((size.0 as usize, size.1 as usize), &m, output).then_some((ti, item))
    })
}

/// Render a sequence, or only its video track `only` (a multi-camera angle; drawn even when the
/// track's output is off).
pub(crate) fn render_seq_tracks(project: &Project, seq: &Sequence, t: Tick, opts: RenderOptions, sources: &dyn SourceProvider, only: Option<usize>) -> Image {
    let (w, h) = output_size(seq, opts.scale);
    let mut canvas = Canvas::new(w, h);
    if opts.depth > MAX_NEST_DEPTH {
        return canvas.into_image();
    }
    let tc = format_time(t, seq.settings.frame_rate, seq.settings.drop_frame, TimeDisplay::Timecode, seq.settings.sample_rate as i64);
    let draw = |item: &TrackItem| item_layer_ex(project, seq, item, t, opts, sources, &tc, true);
    // The clip that should hide the tracks under it is drawn first. If it does, those tracks are not
    // even decoded; if not, its layer waits for its turn.
    let covering = if only.is_some() || filmcraft_media::cancel::cancelled() { None } else { covering_clip(project, seq, t, opts) };
    let mut top = covering.map(|(ti, item)| (ti, draw(item)));
    let first = match &top {
        Some((ti, Some(layer))) if layer.is_opaque(w, h) => *ti,
        _ => 0,
    };
    for (ti, track) in seq.video_tracks.iter().enumerate().skip(first) {
        // A cancelled frame job (playback moved on) stops here; its result is discarded.
        if filmcraft_media::cancel::cancelled() {
            return canvas.into_image();
        }
        if only.is_some_and(|o| o != ti) || (!track.enabled && only.is_none()) {
            continue;
        }
        // transition covering t?
        if let Some(tr) = track.transitions.iter().find(|tr| tr.range().contains(t)) {
            let a = tr.from.and_then(|id| track.item(id)).filter(|i| i.enabled);
            let b = tr.to.and_then(|id| track.item(id)).filter(|i| i.enabled);
            // An adjustment layer has no picture of its own: in a transition it is the frame below
            // with its effects, so a dissolve fades the effects in or out.
            let layer = |i: &TrackItem, below: &Image| -> Option<(Image, Blend)> {
                if is_adjustment(project, i) {
                    return opts.effects.then(|| adjustment_layer(project, seq, i, t, opts, &tc, below));
                }
                item_layer(project, seq, i, t, opts, sources, &tc).map(|(img, op, bl)| (with_opacity(img, op), bl))
            };
            let below = canvas.snapshot();
            let la = a.and_then(|i| layer(i, &below));
            let lb = b.and_then(|i| layer(i, &below));
            // a fade from or to nothing keeps the one layer's blend mode (an adjustment layer in
            // Multiply ends the fade as it carries on); between two layers they mix normally
            let bl = match (&la, &lb) {
                (Some((_, x)), None) | (None, Some((_, x))) => *x,
                _ => Blend::Normal,
            };
            let la = la.map(|l| l.0).unwrap_or_else(|| Image::new(w, h));
            let lb = lb.map(|l| l.0).unwrap_or_else(|| Image::new(w, h));
            // a flow transition or the Content-Aware Wipe reads what it learnt from the clips
            let field = transition_content(project, seq, track, tr, opts, sources);
            // reversed, it plays backwards (an iris closing on the outgoing clip) from A to B
            let mixed = transitions::apply_timed(tr, &la, &lb, t, seq.settings.frame_rate.frame_duration(), opts.scale, field.as_deref());
            blend::composite(canvas.get(), &mixed, 1.0, bl);
            continue;
        }
        let Some(item) = track.item_at(t) else { continue };
        if !item.enabled {
            continue;
        }
        if is_adjustment(project, item) {
            if !opts.effects {
                continue;
            }
            let below = canvas.snapshot();
            let (adj, bl) = adjustment_layer(project, seq, item, t, opts, &tc, &below);
            if bl == Blend::Normal {
                // The adjusted picture already replaces the original (see `adjustment_layer`).
                canvas.set(adj);
            } else {
                let mut out = below;
                blend::composite(&mut out, &adj, 1.0, bl);
                canvas.set(out);
            }
            continue;
        }
        let layer = match top.take_if(|(i, _)| *i == ti) {
            Some((_, layer)) => layer,
            None => draw(item),
        };
        match layer {
            Some(Layer::Full { image, opacity, blend: bl, opaque }) => {
                if canvas.is_empty() && opaque && opacity == 1.0 && bl == Blend::Normal && (image.w, image.h) == (w, h) {
                    // mixing an opaque layer over transparent black gives the layer itself
                    canvas.set(image);
                } else if canvas.is_empty()
                    && bl == Blend::Normal
                    && (image.w, image.h) == (w, h)
                    && w.checked_mul(h).and_then(|n| n.checked_mul(4)) == Some(image.px.len())
                {
                    // any other layer over transparent black: the mix worked out in place
                    let mut image = image;
                    blend::over_nothing(&mut image, opacity);
                    canvas.set(image);
                } else {
                    blend::composite(canvas.get(), &image, opacity, bl);
                    pool::recycle_f32(image.px);
                }
            }
            Some(Layer::Region { image, x, y, opacity, blend: bl }) => {
                blend::composite_at(canvas.get(), &image, x, y, opacity, bl);
                pool::recycle_f32(image.px);
            }
            None => {}
        }
    }
    let mut canvas = canvas.into_image();
    if opts.depth == 0 && !opts.working_output {
        colorman::to_display(&mut canvas, &seq.settings.color);
    }
    // (a nested sequence's captions are part of its picture: see `base_layer`)
    if opts.captions {
        for o in caption_overlays(seq, t, w, h) {
            o.composite_onto(&mut canvas.px, w, h);
        }
    }
    canvas
}

/// The content field of transition `tr` on `track` of `seq` (the flow transitions and the
/// Content-Aware Wipe; None for every other transition): computed once from both clips at the
/// transition's midpoint, the outgoing clip just before it leaves and the incoming one just after
/// it arrives, in the order the transition plays (Reverse swaps them), and cached under a key of
/// everything those two pictures depend on (the transition, both clips with their effects and
/// sources, the frame size). The CPU reference and the GPU plan both use this one field.
pub(crate) fn transition_content(
    project: &Project,
    seq: &Sequence,
    track: &filmcraft_project::Track,
    tr: &filmcraft_project::Transition,
    opts: RenderOptions,
    sources: &dyn SourceProvider,
) -> Option<Arc<transitions::content::Field>> {
    use std::hash::{Hash, Hasher};
    let pk = transitions::content::params_key(&tr.effect)?;
    let a = tr.from.and_then(|id| track.item(id)).filter(|i| i.enabled);
    let b = tr.to.and_then(|id| track.item(id)).filter(|i| i.enabled);
    let (w, h) = output_size(seq, opts.scale);
    let mut s = std::collections::hash_map::DefaultHasher::new();
    ("timeline", pk, w, h, opts.scale.to_bits(), opts.effects, opts.depth, seq.settings.width, seq.settings.height).hash(&mut s);
    serde_json::to_string(tr).unwrap_or_default().hash(&mut s);
    for item in [a, b] {
        match item {
            Some(i) => {
                serde_json::to_string(i).unwrap_or_default().hash(&mut s);
                // a media source by what it reads (a nested sequence by its id: its clips are
                // its own)
                match project.item(i.item).map(|p| &p.kind) {
                    Some(ItemKind::Media(m)) => serde_json::to_string(m).unwrap_or_default().hash(&mut s),
                    _ => i.item.hash(&mut s),
                }
            }
            None => 0u8.hash(&mut s),
        }
    }
    transitions::content::cached(s.finish(), || {
        let mid = tr.start + Tick(tr.duration.0 / 2);
        let tc = format_time(mid, seq.settings.frame_rate, seq.settings.drop_frame, TimeDisplay::Timecode, seq.settings.sample_rate as i64);
        // (an adjustment layer has no picture of its own to analyse)
        let picture = |i: Option<&TrackItem>| {
            i.filter(|i| !is_adjustment(project, i))
                .and_then(|i| item_layer(project, seq, i, mid, opts, sources, &tc))
                .map(|(img, op, _)| with_opacity(img, op))
                .unwrap_or_else(|| Image::new(w, h))
        };
        let (pa, pb) = (picture(a), picture(b));
        let (pa, pb) = if tr.reverse { (pb, pa) } else { (pa, pb) };
        transitions::content::analyse(&tr.effect, &pa, &pb)
    })
}

fn is_adjustment(project: &Project, item: &TrackItem) -> bool {
    project.item(item.item).is_some_and(|pi| matches!(pi.kind, ItemKind::AdjustmentLayer { .. }))
}

/// An adjustment layer as a layer over `below` (the composite of the tracks under it): `below`
/// with the layer's effects, faded by its opacity and opacity masks and limited to its
/// (Motion-transformed) frame, and the blend mode it mixes with.
fn adjustment_layer(project: &Project, seq: &Sequence, item: &TrackItem, t: Tick, opts: RenderOptions, tc: &str, below: &Image) -> (Image, Blend) {
    let (w, h) = (below.w, below.h);
    let mt = item.effect_time_at(t);
    let mut adj = below.clone();
    let cx = effects::FxCtx {
        t: mt,
        px_scale: opts.scale,
        mask_scale: opts.scale,
        seconds: (t - item.start).seconds(),
        before_start: item.seconds_before_start(),
        timecode: tc,
        clip_name: &item.name,
        project: Some(project),
        env: None,
        frame_rate: seq.settings.frame_rate.as_f64(),
        working: seq.settings.color.working,
    };
    for e in item.effects.iter().filter(|e| e.def().is_some_and(|d| !d.intrinsic)) {
        mask::apply_effect(&mut adj, e, &cx);
    }
    let (op, bl) = opacity_blend(item, mt);
    // Adjustment layer opacity (and opacity masks, in sequence pixels) weigh adjusted against original.
    let mut weight = Image::filled(w, h, [op; 4]);
    mask::apply_opacity_masks(&mut weight, item, mt, opts.scale);
    // Motion moves / scales the adjustment layer's frame: it only applies inside it.
    if let Some(region) = adjustment_region(seq, item, project, mt, opts.scale, w, h) {
        let cov: Vec<f32> = region.px.as_chunks::<4>().0.iter().map(|p| p[3]).collect();
        mask::scale_by(&mut weight, &cov);
    }
    let cov: Vec<f32> = weight.px.as_chunks::<4>().0.iter().map(|p| p[3]).collect();
    if bl == Blend::Normal {
        // The adjusted picture replaces the original instead of being drawn over it: what
        // Transform or Basic 3D leave empty shows nothing of the untransformed picture (#1524).
        mask::mix(&mut adj, below, &cov);
    } else {
        mask::scale_by(&mut adj, &cov);
    }
    (adj, bl)
}

/// Coverage of an adjustment layer's (Motion-transformed) frame in output pixels, or `None` when
/// it covers the whole output.
fn adjustment_region(seq: &Sequence, item: &TrackItem, project: &Project, mt: Tick, scale: f32, w: usize, h: usize) -> Option<Image> {
    let size = source_size(project, item.item).unwrap_or((seq.settings.width, seq.settings.height));
    let motion = motion_matrix(seq, item, size, source_par(project, item.item), mt);
    let s = scale as f64;
    let (fw, fh) = (((size.0 as f64 * s).round() as usize).max(1), ((size.1 as f64 * s).round() as usize).max(1));
    let m = Affine::scale(s, s).then_apply(&motion).then_apply(&Affine::scale(1.0 / s, 1.0 / s));
    let full = fw == w
        && fh == h
        && (m.a - 1.0).abs() < 1e-9
        && (m.d - 1.0).abs() < 1e-9
        && m.b.abs() < 1e-12
        && m.c.abs() < 1e-12
        && m.e.abs() < 1e-9
        && m.f.abs() < 1e-9;
    if full {
        return None;
    }
    Some(Image::filled(fw, fh, [1.0; 4]).transformed(w, h, &m))
}

/// Rendered captions of the visible caption tracks at `t` for a `w`×`h` output.
pub fn caption_overlays(seq: &Sequence, t: Tick, w: usize, h: usize) -> Vec<filmcraft_captions::burn::Overlay> {
    if seq.caption_tracks.is_empty() {
        return Vec::new();
    }
    filmcraft_captions::burn::sequence_overlays(seq, t, w, h)
}

fn with_opacity(mut img: Image, op: f32) -> Image {
    img.scale_alpha(op);
    img
}

pub(crate) fn opacity_blend(item: &TrackItem, mt: Tick) -> (f32, Blend) {
    match item.effect("opacity") {
        Some(e) if e.enabled => {
            let op = (e.f64_at("opacity", mt) / 100.0).clamp(0.0, 1.0) as f32;
            let bl = match e.param("blend").map(|p| &p.value) {
                Some(ParamValue::Choice(c)) => Blend::from_index(*c),
                _ => Blend::Normal,
            };
            (op, bl)
        }
        _ => (1.0, Blend::Normal),
    }
}

/// Size of an item's source at full resolution.
pub fn source_size(project: &Project, item: ItemId) -> Option<(u32, u32)> {
    project.source_size(item)
}

/// Size of the picture a clip shows before Motion, at full resolution: its source's, or a 360°
/// clip's virtual camera frame ([`filmcraft_project::vr`]).
pub fn clip_size(project: &Project, item: &TrackItem) -> Option<(u32, u32)> {
    project.clip_source_size(item)
}

/// [`source_par`] of what a clip shows (square pixels through a virtual camera).
pub fn clip_par(project: &Project, item: &TrackItem) -> Option<(u32, u32)> {
    project.clip_source_par(item)
}

/// Whether an effect of a clip runs in its effect chain: an enabled standard effect that is not
/// a graphic layer or the virtual camera (which makes the clip's picture, [`vr`]).
pub(crate) fn in_chain(e: &filmcraft_project::EffectInstance) -> bool {
    e.def().is_some_and(|d| !d.intrinsic) && !filmcraft_project::graphic::is_layer(e) && e.effect != vr::REFRAME
}

/// Pixel aspect ratio of an item's source, for [`motion_matrix`]: Interpret Footage's override,
/// else the media's; `None` for items drawn in sequence pixels (graphics, adjustment layers).
pub fn source_par(project: &Project, item: ItemId) -> Option<(u32, u32)> {
    project.source_par(item)
}

/// The Motion transform of an item at media time `mt`, mapping full-res source pixels to
/// full-res sequence pixels.
///
/// `src` is the source's size in its own (storage) pixels and `src_par` their pixel aspect ratio
/// (`None`: the sequence's, for graphics and adjustment layers). Motion works in square display
/// units, as Premiere's does: the Anchor Point is in source pixels and the Position in sequence
/// pixels, but Scale and Rotation see the picture at its display aspect, so a 1440 x 1080 clip with
/// 4:3 pixels covers a 1920 x 1080 square-pixel frame at 100 %, and a square-pixel clip in a 4:3
/// sequence is narrowed to its display width. Scale to Frame Size fits the display size too.
pub fn motion_matrix(seq: &Sequence, item: &TrackItem, src: (u32, u32), src_par: Option<(u32, u32)>, mt: Tick) -> Affine {
    let (sw, sh) = (seq.settings.width as f64, seq.settings.height as f64);
    let seq_par = filmcraft_project::sane_par(seq.settings.par);
    let src_par = src_par.map_or(seq_par, filmcraft_project::sane_par);
    let (p, q) = (filmcraft_project::par_ratio(src_par), filmcraft_project::par_ratio(seq_par));
    let mut pos = Vec2::new(sw / 2.0, sh / 2.0);
    let mut anchor = Vec2::new(src.0 as f64 / 2.0, src.1 as f64 / 2.0);
    let mut scale = Vec2::new(1.0, 1.0);
    let mut rot = 0.0;
    if let Some(m) = item.effect("motion").filter(|m| m.enabled) {
        let p = m.vec2_at("position", mt);
        if !p.x.is_nan() && m.param("position").is_some() {
            pos = p;
        }
        let a = m.vec2_at("anchor", mt);
        if !a.x.is_nan() && m.param("anchor").is_some() {
            anchor = a;
        }
        let s = m.f64_at("scale", mt) / 100.0;
        let uniform = m.param("uniform_scale").and_then(|p| p.value.as_bool()).unwrap_or(true);
        let swid = if uniform { s } else { m.f64_at("scale_width", mt) / 100.0 };
        scale = Vec2::new(swid, s);
        rot = m.f64_at("rotation", mt);
    }
    if item.scale_to_frame {
        // the display size fitted in the frame's display size
        let fit = (sw * q / (src.0.max(1) as f64 * p)).min(sh / src.1.max(1) as f64);
        scale = scale * fit;
    }
    // source px → (× p) display units → Scale, Rotation → (÷ q) sequence px. Without rotation the
    // two stretches merge into one horizontal factor, exactly 1 when the ratios are the same.
    if rot == 0.0 {
        let r = if src_par == seq_par { 1.0 } else { p / q };
        return Affine::motion(pos, Vec2::new(scale.x * r, scale.y), rot, anchor);
    }
    Affine::translate(pos.x, pos.y).then_apply(&Affine::scale(1.0 / q, 1.0)).then_apply(&Affine::motion(
        Vec2::ZERO,
        Vec2::new(scale.x * p, scale.y),
        rot,
        anchor,
    ))
}

/// Where a render with effects places the clip's own pixels: [`motion_matrix`], with Auto Reframe's
/// cover on the sequence's aspect ([`reframe_cover`]). Source pixels to sequence pixels. Overlays
/// drawn on those pixels (mask outlines, Corner Pin's corners) and clicks on the picture need it;
/// Motion's own box keeps [`motion_matrix`]. An adjustment layer's frame renders through Motion
/// alone, with no cover.
pub fn layer_matrix(project: &Project, seq: &Sequence, item: &TrackItem, src: (u32, u32), src_par: Option<(u32, u32)>, mt: Tick) -> Affine {
    let motion = motion_matrix(seq, item, src, src_par, mt);
    if is_adjustment(project, item) { motion } else { reframe_cover(seq, item, src, motion) }
}

/// The placement of a clip whose Auto Reframe follows the sequence's aspect
/// ([`vfx::reframes_to_sequence`]), for rendering with effects: `motion` ([`motion_matrix`]) scaled
/// up about the source's centre, just enough for the picture to cover the whole frame and never
/// below Motion's own scale. The effect puts the subject at that centre, so it lands where
/// Position puts it, as after Fill Frame. Every frame corner is mapped back into the source, so
/// Rotation, Position, a non-uniform Scale and pixel aspects are all counted. The effect then picks
/// the window that shows. Other clips, and a frame centre off the picture, keep `motion`.
pub(crate) fn reframe_cover(seq: &Sequence, item: &TrackItem, src: (u32, u32), motion: Affine) -> Affine {
    if !vfx::reframes_to_sequence(item) {
        return motion;
    }
    let Some(inv) = motion.inverse() else { return motion };
    let (sw, sh) = (seq.settings.width as f64, seq.settings.height as f64);
    let (w, h) = (src.0 as f64, src.1 as f64);
    let c = inv.apply(Vec2::new(sw / 2.0, sh / 2.0));
    if !(c.x > 0.0 && c.x < w && c.y > 0.0 && c.y < h) {
        return motion;
    }
    // scaled by k about the centre m, a corner mapped back to q lands at m + (q − m) / k: inside
    // the source when k is at least the share of the half width (or height) it needs
    let m = Vec2::new(w / 2.0, h / 2.0);
    let mut k: f64 = 1.0;
    for corner in [Vec2::new(0.0, 0.0), Vec2::new(sw, 0.0), Vec2::new(0.0, sh), Vec2::new(sw, sh)] {
        let q = inv.apply(corner);
        k = k.max((q.x - m.x).abs() / m.x).max((q.y - m.y).abs() / m.y);
    }
    if !k.is_finite() || k <= 1.0 {
        return motion;
    }
    motion.then_apply(&Affine::translate(m.x, m.y).then_apply(&Affine::scale(k, k)).then_apply(&Affine::translate(-m.x, -m.y)))
}

/// Render one track item's layer at timeline time `t` into a canvas-sized image.
/// Returns (layer, opacity, blend).
pub(crate) fn item_layer(
    project: &Project,
    seq: &Sequence,
    item: &TrackItem,
    t: Tick,
    opts: RenderOptions,
    sources: &dyn SourceProvider,
    tc: &str,
) -> Option<(Image, f32, Blend)> {
    let (w, h) = output_size(seq, opts.scale);
    item_layer_ex(project, seq, item, t, opts, sources, tc, false).map(|l| l.into_full(w, h))
}

/// Whether a placement matrix leaves the layer exactly where it is.
fn identity_placement(m: &Affine) -> bool {
    (m.a - 1.0).abs() < 1e-9 && (m.d - 1.0).abs() < 1e-9 && m.b == 0.0 && m.c == 0.0 && m.e.abs() < 1e-9 && m.f.abs() < 1e-9
}

/// [`item_layer`], which may also hand back only the non-transparent rectangle of a layer
/// (`allow_region`): for a clip of plain media (no effects, no masks, no speed blending, no colour
/// management, placed as it is) whose frame carries an alpha plane, only the part where alpha is not
/// zero is converted and mixed, the rest of the layer being transparent anyway; and a frame
/// without alpha is known to be opaque.
#[allow(clippy::too_many_arguments)]
pub(crate) fn item_layer_ex(
    project: &Project,
    seq: &Sequence,
    item: &TrackItem,
    t: Tick,
    opts: RenderOptions,
    sources: &dyn SourceProvider,
    tc: &str,
    allow_region: bool,
) -> Option<Layer> {
    let (w, h) = output_size(seq, opts.scale);
    // `mt`: where effects and Motion/Opacity are evaluated (differs from the shown frame's media
    // time inside a frame hold without Hold Filters).
    let mt = item.effect_time_at(t);
    let src_size = clip_size(project, item)?;
    let motion = motion_matrix(seq, item, src_size, clip_par(project, item), mt);
    let motion = if opts.effects { reframe_cover(seq, item, src_size, motion) } else { motion };
    // How many output pixels one source pixel covers → request a reduced frame when possible.
    let lin = ((motion.a * motion.a + motion.b * motion.b).sqrt()).max((motion.c * motion.c + motion.d * motion.d).sqrt());
    let want = effects_scale(item, mt, frame_scale(lin * opts.scale as f64, sources.source(item.item).as_ref()), opts);
    let pi = project.item(item.item)?;
    if matches!(pi.kind, ItemKind::Graphic { .. }) && !(item.has_opacity_masks() || opts.effects && item.has_standard_effects()) {
        // vectors straight to the output: no resampling, crisp at any Motion scale. Only the
        // rectangle the layers cover is drawn and mixed, the same pixels as a whole transparent
        // frame with them on it: a title or a counter covers a corner, and a zeroed 1080p float
        // frame plus a mix over all of it per graphic per frame was an eighth of a showcase export.
        let m = Affine::scale(opts.scale as f64, opts.scale as f64).then_apply(&motion);
        let (op, bl) = opacity_blend(item, mt);
        let (image, x, y) = graphic_clip::render_graphic_tight(item, mt, src_size, &m, w, h).unwrap_or((Image::new(0, 0), 0, 0));
        let (x, y) = (usize::try_from(x).unwrap_or(0), usize::try_from(y).unwrap_or(0));
        return Some(Layer::Region { image, x, y, opacity: op, blend: bl });
    }
    // plain media: nothing but the frame itself reaches the output
    let plain_media = matches!(pi.kind, ItemKind::Media(_) | ItemKind::Subclip { .. })
        && filmcraft_project::vr::reframe_of(item).is_none()
        && !(opts.effects && item.has_standard_effects())
        && !item.effect("opacity").is_some_and(|e| e.enabled && !e.masks.is_empty());
    let mut fetched = None;
    if allow_region && plain_media {
        let (src, frame, n) = media_frame(item, t, sources, want, src_size)?;
        let (lw, lh) = frame.decimated_size(n);
        let px_scale = lw as f32 / src_size.0.max(1) as f32;
        let m =
            Affine::scale(opts.scale as f64, opts.scale as f64).then_apply(&motion).then_apply(&Affine::scale(1.0 / px_scale as f64, 1.0 / px_scale as f64));
        if (lw, lh) == (w, h) && identity_placement(&m) && interpolation_blend(item, t, detail_rate(&src)).is_none() {
            let cs = colorman::source_space(project, item.item, &frame);
            if !colorman::needs_management(&seq.settings.color, cs, &frame) {
                let (op, bl) = opacity_blend(item, mt);
                return Some(plain_layer(&frame, n, op, bl));
            }
        }
        // anything else takes the general path below, with the frame already fetched
        fetched = Some((src, frame, n));
    }
    let mut layer = match fetched {
        Some((src, frame, n)) => media_image(project, seq, item, t, &src, &frame, n, want),
        None => base_layer(project, seq, item, t, opts, sources, want)?,
    };
    let px_scale = layer.w as f32 / src_size.0.max(1) as f32;
    // layer px → source px → sequence px → output px
    let m = Affine::scale(opts.scale as f64, opts.scale as f64).then_apply(&motion).then_apply(&Affine::scale(1.0 / px_scale as f64, 1.0 / px_scale as f64));
    // Effect sizes scale with the picture actually decoded over the width the project stored for the
    // media; a stored width far off the file's (a damaged or crafted project) must not blow them up.
    let mask_scale = px_scale;
    let px_scale = px_scale.min(MAX_EFFECT_PX_SCALE);
    if opts.effects {
        let env = vfx::ItemEnv { project, seq, item, t, opts, sources, want, layer_size: (layer.w, layer.h), layer_to_output: m, tc };
        let cx = effects::FxCtx {
            t: mt,
            px_scale,
            mask_scale,
            seconds: (t - item.start).seconds(),
            before_start: item.seconds_before_start(),
            timecode: tc,
            clip_name: &item.name,
            project: Some(project),
            env: Some(&env),
            frame_rate: seq.settings.frame_rate.as_f64(),
            working: seq.settings.color.working,
        };
        for e in item.effects.iter().filter(|e| in_chain(e)) {
            if filmcraft_media::cancel::cancelled() {
                return None;
            }
            mask::apply_effect(&mut layer, e, &cx);
        }
    }
    mask::apply_opacity_masks(&mut layer, item, mt, mask_scale);
    let placed = if layer.w == w && layer.h == h && identity_placement(&m) { layer } else { layer.transformed(w, h, &m) };
    let (op, bl) = opacity_blend(item, mt);
    Some(Layer::Full { image: placed, opacity: op, blend: bl, opaque: false })
}

/// The layer of a plain media frame (see [`item_layer_ex`]): only the part with alpha when the frame
/// has an alpha plane, the whole picture otherwise (opaque when it has no alpha at all).
fn plain_layer(frame: &VideoFrame, n: usize, opacity: f32, blend: Blend) -> Layer {
    match frame.alpha_region(n) {
        Some(r) => {
            let (r, px) = frame.to_linear_f32_region(n, None, r);
            Layer::Region { image: Image { w: r.w, h: r.h, px }, x: r.x, y: r.y, opacity, blend }
        }
        None => {
            let (w, h, px) = frame.to_linear_f32_decimated(n);
            let opaque = matches!(frame.data, PixelData::Yuv8 { alpha: None, .. } | PixelData::Yuv16 { alpha: None, .. });
            Layer::Full { image: Image { w, h, px }, opacity, blend, opaque }
        }
    }
}

/// The source frame of a media clip at timeline `t` (at `want` of its size), and the decimation to
/// convert it with.
fn media_frame(item: &TrackItem, t: Tick, sources: &dyn SourceProvider, want: f32, src_size: (u32, u32)) -> Option<(SharedSource, Arc<VideoFrame>, usize)> {
    let src = sources.source(item.item)?;
    let frame = src.video_frame(FrameRequest { time: video_source_time(item, t, detail_rate(&src)), scale: want }).ok()?;
    let n = decimation(frame.width as f32, src_size.0 as f32 * want);
    Some((src, frame, n))
}

/// The media time to ask a source for the video frame a clip shows at timeline `t`. A reversed
/// clip's source time is the instant just before its mirrored position; readers that round the
/// request to the nearest unit of a coarse timescale (MP4) land on the next frame from there,
/// showing one frame past the clip's source range and never its In (#318). Snapped down to the
/// start of the `media_rate` frame that contains it, every reader shows that frame.
pub(crate) fn video_source_time(item: &TrackItem, t: Tick, media_rate: filmcraft_time::FrameRate) -> Tick {
    let ft = item.source_time_at(t);
    if !item.reverse || item.frame_hold.is_some() || media_rate.frame_duration().0 <= 0 {
        return ft;
    }
    media_rate.tick_of(media_rate.frame_at(ft)).clamp(item.source_in.min(ft), ft)
}

/// The time in `nested` whose picture a clip of it shows at timeline `t`. Reversed, it is the start
/// of the nested sequence's frame, as for media ([`video_source_time`]): from the instant before a
/// frame's end, the clips inside would round to their next frame.
pub(crate) fn nested_time(item: &TrackItem, t: Tick, nested: &Sequence) -> Tick {
    video_source_time(item, t, nested.settings.frame_rate)
}

/// The linear image of a media clip's `frame`, colour managed, and blended (or, with Optical Flow,
/// motion interpolated) with the next frame when the clip's speed asks for it.
#[allow(clippy::too_many_arguments)]
fn media_image(project: &Project, seq: &Sequence, item: &TrackItem, t: Tick, src: &SharedSource, frame: &VideoFrame, n: usize, want: f32) -> Image {
    let img = colorman::decode(project, item.item, frame, n, &seq.settings.color);
    match interpolation_blend(item, t, detail_rate(src)) {
        Some((next_time, wgt)) => match src.video_frame(FrameRequest { time: next_time, scale: want }) {
            Ok(f2) if f2.width == frame.width && f2.height == frame.height => {
                let b = colorman::decode(project, item.item, &f2, n, &seq.settings.color);
                if item.time_interpolation == filmcraft_project::TimeInterpolation::OpticalFlow { flow::interpolate(&img, &b, wgt) } else { img.lerp(&b, wgt) }
            }
            _ => img,
        },
        None => img,
    }
}

/// A track item's picture at timeline `t` before any effect (decoded, colour managed, frame
/// blended; nested sequences rendered; graphics rasterised), at `want` of its source size.
pub(crate) fn base_layer(
    project: &Project,
    seq: &Sequence,
    item: &TrackItem,
    t: Tick,
    opts: RenderOptions,
    sources: &dyn SourceProvider,
    want: f32,
) -> Option<Image> {
    let mt = item.effect_time_at(t);
    let src_size = clip_size(project, item)?;
    let pi = project.item(item.item)?;
    Some(match &pi.kind {
        ItemKind::Media(_) | ItemKind::Subclip { .. } if filmcraft_project::vr::reframe_of(item).is_some() => {
            return reframed_layer(project, seq, item, t, sources, want);
        }
        ItemKind::Media(_) | ItemKind::Subclip { .. } => {
            let (src, frame, n) = media_frame(item, t, sources, want, src_size)?;
            media_image(project, seq, item, t, &src, &frame, n, want)
        }
        ItemKind::Sequence(nested) => {
            let ft = nested_time(item, t, nested);
            let sub = RenderOptions { scale: want, effects: opts.effects, depth: opts.depth + 1, captions: false, working_output: true };
            match item.multicam_angle(nested) {
                // a multi-camera clip shows its angle's track only (nothing for an audio-only angle)
                Some(angle) => match nested.angle_video_track_index(angle) {
                    Some(ti) => render_seq_tracks(project, nested, ft, sub, sources, Some(ti)),
                    None => {
                        let (nw, nh) = output_size(nested, want);
                        Image::new(nw, nh)
                    }
                },
                // A nested sequence shows its captions wherever it is nested, as part of its
                // picture (Premiere does the same), whether or not the outer sequence shows its own.
                None => render_seq(project, nested, ft, RenderOptions { captions: true, ..sub }, sources),
            }
        }
        ItemKind::AdjustmentLayer { .. } => return None,
        ItemKind::Script(_) => return None,
        ItemKind::Graphic { .. } => {
            // standard effects work on the graphic at source resolution, then Motion places it
            let (gw, gh) = (((src_size.0 as f32 * want).ceil() as usize).max(1), ((src_size.1 as f32 * want).ceil() as usize).max(1));
            let mut img = Image::new(gw, gh);
            graphic_clip::render_graphic(item, mt, src_size, &Affine::scale(want as f64, want as f64), &mut img);
            img
        }
    })
}

/// How a 360° clip seen through its virtual camera at timeline `t`, at `want` of the camera's
/// frame, reads its source: the view, the frame's size at `want`, the source's model at full size
/// and the scale to ask the source for (as sharp as the view needs, no sharper).
pub(crate) struct Reframing {
    pub view: vr::View,
    pub out: (usize, usize),
    pub spherical: filmcraft_media::Spherical,
    pub scale: f32,
}

pub(crate) fn reframing(project: &Project, item: &TrackItem, t: Tick, src: &SharedSource, want: f32) -> Option<Reframing> {
    let (view, size) = vr::item_view(item, item.effect_time_at(t))?;
    let want = if want.is_finite() { want.clamp(1.0 / 64.0, 1.0) } else { 1.0 };
    let out = (((size.0 as f32 * want).round() as usize).max(1), ((size.1 as f32 * want).round() as usize).max(1));
    // a picture without VR Properties is taken as a whole equirectangular sphere (as Premiere's
    // Immersive Video effects take every picture)
    let spherical = project.vr_of(item.item).cloned().unwrap_or_else(filmcraft_media::Spherical::equirect);
    let v = src.info().video.as_ref()?;
    let model = vr::SourceModel::new(&spherical, (v.width as usize, v.height as usize));
    let scale = vr::source_scale(&model, &view, out.0) as f32;
    Some(Reframing { view, out, spherical, scale })
}

/// A 360° clip's picture at timeline `t`: what its virtual camera sees, at `want` of the camera's
/// frame (decoded, colour managed and frame blended as any clip, then projected; [`vr`]).
fn reframed_layer(project: &Project, seq: &Sequence, item: &TrackItem, t: Tick, sources: &dyn SourceProvider, want: f32) -> Option<Image> {
    let src = sources.source(item.item)?;
    let r = reframing(project, item, t, &src, want)?;
    let full_w = src.info().video.as_ref().map_or(1, |v| v.width.max(1));
    let time = video_source_time(item, t, detail_rate(&src));
    let frame = src.video_frame(FrameRequest { time, scale: r.scale }).ok()?;
    let n = decimation(frame.width as f32, full_w as f32 * r.scale);
    let img = media_image(project, seq, item, t, &src, &frame, n, r.scale);
    // (levelled by the recording's horizon at the frame's own time; near things on a dual
    // fisheye's seam stitched by the lenses' shifts, measured on the decoded frame)
    let model = vr::SourceModel::at(&r.spherical, (img.w, img.h), time);
    let model = match r.spherical.seam_flow {
        true => {
            let frames = vr_seam::seam_frames(&src, time, r.scale, frame.clone());
            let at_frame = vr::SourceModel::at(&r.spherical, (frame.width as usize, frame.height as usize), time);
            vr_seam::with_seam(model, vr_seam::seam_of(&at_frame, &frames.iter().map(|f| f.as_ref()).collect::<Vec<_>>()))
        }
        false => model,
    };
    let taps = vr::taps(&model, &r.view, r.out.0);
    Some(vr::reframe(&img, &model, &r.view, r.out.0, r.out.1, taps))
}

/// The layer of one clip at timeline `t` with its effects applied, on a canvas the size of the
/// sequence output (transparent elsewhere), before opacity and blending. Used by Apply Match.
pub fn render_clip(
    project: &Project,
    seq_id: ItemId,
    clip: filmcraft_project::ClipId,
    t: Tick,
    opts: RenderOptions,
    sources: &dyn SourceProvider,
) -> Option<Image> {
    let seq = project.sequence(seq_id)?;
    let (_, item) = seq.find_item(clip)?;
    let tc = format_time(t, seq.settings.frame_rate, seq.settings.drop_frame, TimeDisplay::Timecode, seq.settings.sample_rate as i64);
    item_layer(project, seq, item, t, opts, sources, &tc).map(|(img, _, _)| img)
}

/// Frame Blending / Optical Flow on a speed-changed clip: the later source frame to mix in and
/// its weight (0..1) at timeline `t`, or None when the exact media time falls on a source frame
/// (or the clip plays at 100 %, is frame-held, or uses Frame Sampling). Frame Blending cross-fades
/// the two frames; Optical Flow synthesises the in-between frame from their motion ([`flow`]).
pub fn interpolation_blend(item: &TrackItem, t: Tick, src_rate: filmcraft_time::FrameRate) -> Option<(Tick, f32)> {
    if item.time_interpolation == filmcraft_project::TimeInterpolation::FrameSampling || item.frame_hold.is_some() {
        return None;
    }
    if (item.speed.abs() - 1.0).abs() < 1e-9 && !item.has_time_remap() {
        return None;
    }
    let mt = item.source_time_at(t);
    if src_rate.frame_duration().0 <= 0 {
        return None;
    }
    // position in source frames from the media origin
    let f = src_rate.frame_at(mt);
    let f0 = src_rate.tick_of(f);
    let frac = (mt - f0).0 as f64 / (src_rate.tick_of(f + 1) - f0).0.max(1) as f64;
    if frac <= 1e-6 {
        return None;
    }
    // the mix depends only on the media position, so reversed clips blend the same pair
    Some((src_rate.tick_of(f + 1), frac.clamp(0.0, 1.0) as f32))
}

/// The blur (Gaussian σ in working-image pixels) a clip whose only effect is a Gaussian Blur keeps
/// at least, see [`effects_scale`].
pub const BLUR_WORKING_SIGMA: f64 = 6.0;

/// The working scale of a clip's effects: `want` (how many output pixels one source pixel covers,
/// at most 1) lowered for a clip whose only standard effect is a large Gaussian Blur, so the blur
/// still spans [`BLUR_WORKING_SIGMA`] working pixels. A blurred background (a portrait shot behind
/// itself, filled and blurred) used to decode, blur and place a 1080×1920 picture to show detail
/// the blur takes out anyway: three box passes per axis and two transposes over 2 Mpixels per
/// frame, the largest cost of such an export. At a fifth of the size (σ 30 → 6, decoded at a
/// quarter) the picture is the same to the eye: 51.6 dB PSNR against the full-size blur on a test
/// card of fine checkers and hard edges, 48 dB at the largest reduction (`blur_tests`); the box
/// decimation and the bilinear placement add a fraction of a pixel to the blur. Only a blur over both dimensions and without
/// a mask qualifies, with no other enabled standard effect and no opacity mask (those depend on
/// the working size), and the scale is lowered at most eightfold.
pub(crate) fn effects_scale(item: &TrackItem, mt: Tick, want: f32, opts: RenderOptions) -> f32 {
    if !opts.effects || item.has_opacity_masks() {
        return want;
    }
    let mut fx = item.effects.iter().filter(|e| e.enabled && e.def().is_some_and(|d| !d.intrinsic) && !filmcraft_project::graphic::is_layer(e));
    let (Some(blur), None) = (fx.next(), fx.next()) else { return want };
    if !matches!(blur.effect.as_str(), "gaussian_blur" | "gaussian_blur_legacy") || !blur.masks.is_empty() || effects::choice(blur, "dimensions") != 0 {
        return want;
    }
    // σ in source pixels (`gpufx`: blurriness × px_scale / 2)
    let sigma = blur.f64_at("blurriness", mt) * 0.5;
    if !(sigma.is_finite() && sigma > BLUR_WORKING_SIGMA) {
        return want;
    }
    want.min((BLUR_WORKING_SIGMA / sigma).max(1.0 / 8.0) as f32)
}

/// The rate a source's frames come at: its media's, or finer for a stand-in with frames made
/// between them ([`filmcraft_media::MediaSource::time_detail`]).
pub fn detail_rate(src: &SharedSource) -> filmcraft_time::FrameRate {
    let r = src.info().frame_rate();
    let k = i64::from(src.time_detail().clamp(1, 16));
    if k == 1 { r } else { filmcraft_time::FrameRate { num: r.num.saturating_mul(k), den: r.den } }
}

/// The scale to ask a clip's source for when one source pixel covers `lin` output pixels: as
/// small as the output needs, at most the picture's own size — or, for a sharper stand-in (an
/// upscaled copy, [`filmcraft_media::MediaSource::max_scale`]), as large as it can give.
pub(crate) fn frame_scale(lin: f64, src: Option<&SharedSource>) -> f32 {
    let most = src.map_or(1.0, |s| f64::from(s.max_scale())).clamp(1.0, 8.0);
    if lin.is_finite() { lin.clamp(1.0 / 64.0, most) as f32 } else { 1.0 }
}

/// Largest power-of-two box decimation that keeps at least `target_w` pixels of width.
pub(crate) fn decimation(have_w: f32, target_w: f32) -> usize {
    let mut n = 1usize;
    while n < 16 && have_w / (n as f32 * 2.0) >= target_w.max(1.0) {
        n *= 2;
    }
    n
}

/// Render a single project item (e.g. for the Source monitor) at media time `t`.
pub fn render_item(project: &Project, item: ItemId, t: Tick, scale: f32, sources: &dyn SourceProvider) -> Option<Image> {
    let pi = project.item(item)?;
    match &pi.kind {
        ItemKind::Sequence(s) => Some(render_seq(project, s, t, RenderOptions { scale, ..Default::default() }, sources)),
        _ => {
            let src = sources.source(item)?;
            let f = src.video_frame(FrameRequest { time: t, scale }).ok()?;
            let full_w = src.info().video.as_ref().map_or(f.width, |v| v.width) as f32;
            let n = decimation(f.width as f32, full_w * scale);
            // the Source monitor shows media as SDR Rec. 709 (log/HDR tone mapped per its colour space)
            Some(colorman::decode(project, item, &f, n, &filmcraft_color::ColorPipeline::REC709))
        }
    }
}

/// A shared, clonable source map for tests and simple hosts.
#[derive(Default, Clone)]
pub struct SourceMap(pub std::collections::HashMap<ItemId, SharedSource>);

impl SourceProvider for SourceMap {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        self.0.get(&item).cloned()
    }
}

pub fn arc_source(s: impl filmcraft_media::MediaSource + 'static) -> SharedSource {
    Arc::new(s)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod lumetri_hdr_tests;

#[cfg(test)]
#[path = "adjustment_tests.rs"]
mod adjustment_tests;

#[cfg(test)]
#[path = "mixer_tests.rs"]
mod mixer_tests;

#[cfg(test)]
mod transition_sound_tests;

#[cfg(test)]
mod nest_tests;

#[cfg(test)]
mod sharper_tests;

#[cfg(test)]
#[path = "preview_tests.rs"]
mod preview_tests;

#[cfg(test)]
#[path = "region_tests.rs"]
mod region_tests;

#[cfg(test)]
#[path = "par_tests.rs"]
mod par_tests;

#[cfg(test)]
#[path = "blur_tests.rs"]
mod blur_tests;

#[cfg(test)]
mod mix_stream_tests;
