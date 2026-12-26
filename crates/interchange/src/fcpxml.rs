//! FCPXML (1.9–1.11) import/export.
//!
//! Mapping between FilmCraft's track model and FCPXML's magnetic model:
//! - V1 is the primary storyline (`spine`): clips, `gap`s and `transition`s.
//! - Other video tracks become connected clips with `lane = track index` (V2 → lane 1); audio-only
//!   items on audio track n become connected clips on lane `-n`. A V1/V2… clip whose linked audio
//!   sits on the same-numbered audio track with identical timing is written as one clip carrying
//!   both (`srcEnable="all"`), otherwise `srcEnable="video"`/`"audio"`.
//! - Rational times (`1001/24000s`) map exactly onto ticks.
//! - `adjust-conform` (`fit`, the default, and `none`) maps to the clip's scale-to-frame-size flag;
//!   `fill` is reported and imported as `fit`.
//! - `adjust-transform` (position in percent of frame height, FCP y-up, counter-clockwise
//!   rotation), `adjust-blend` (opacity), `adjust-volume` (dB) and their keyframes are mapped;
//!   constant speed, reverse and freeze frames use a two-point `timeMap`, whose `preservesPitch`
//!   is the clip's Maintain Audio Pitch (absent reads as 1, the DTD's default).
//! - Other effects are `filter-video` / `filter-audio` references (FilmCraft-specific) whose
//!   `param`s carry their numbers and the choices, switches, text and colours the catalog declares
//!   (a clip carrying its linked audio carries that audio's filters too). On import each value is
//!   read in its parameter's type; one that is not (`NaN`, a choice past the list) keeps the default.
//! - Markers on primary-storyline elements become sequence markers; markers on connected clips stay
//!   clip markers. Transitions are supported on the primary storyline (and read from secondary
//!   storylines); transitions elsewhere are reported.

use std::collections::{BTreeSet, HashMap, HashSet};

use filmcraft_geom::Vec2;
use filmcraft_media::MediaKind;
use filmcraft_project::{
    BinId, ClipId, EffectInstance, ItemId, ItemKind, Keyframe, Label, Marker, MarkerId, MarkerKind, Param, ParamDef, ParamKind, ParamValue, Project, Sequence,
    TrackItem, TrackKind, Transition, TransitionAlign, TransitionId, effect::find_effect_by_name,
};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
use roxmltree::Node;

use crate::common::{
    Builder, MAX_IMPORTED_TRACKS, MediaSpec, base_item, db_to_gain, empty_sequence, file_name, gain_to_db, generator_of, item_media, item_path, kind_from_ext,
    param, param_modified, path_to_file_url, resolve_path, resolve_url, scaled, set_param, settings_for, standard_effects, transition_effect, transition_name,
};
use crate::xml::{bounded, child, children, elements, finite, num, number};
use crate::{Error, ExportOptions, Format, ImportOptions, Imported, Report, Result};

// ---------------------------------------------------------------------------------------------
// Rational time
// ---------------------------------------------------------------------------------------------

fn gcd(mut a: i128, mut b: i128) -> i128 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.max(1)
}

/// Parse an FCPXML time value (`"1001/24000s"`, `"5s"`, `"0s"`, `"3.5s"`) into ticks. `None`
/// when it is not a time, or when it is too large for a tick count: the numbers come from the
/// file, so every step is checked (`"40000000s"` overflowed an `i64` of ticks, and a numerator or
/// denominator near the `i128` bounds overflowed the rational arithmetic).
pub(crate) fn parse_time(s: &str) -> Option<Tick> {
    let s = s.trim().strip_suffix('s').unwrap_or(s.trim());
    if s.is_empty() {
        return None;
    }
    if let Some((a, b)) = s.split_once('/') {
        let a: i128 = a.trim().parse().ok()?;
        let b: i128 = b.trim().parse().ok()?;
        if b == 0 {
            return None;
        }
        let n = a.checked_mul(i128::from(TICKS_PER_SECOND))?;
        // Exact for every broadcast rate; round to the nearest tick otherwise (half up:
        // `2r >= |b|`, written so that it cannot overflow).
        let q = n.checked_div_euclid(b)?;
        let r = n.checked_rem_euclid(b)?;
        let q = if r >= b.checked_abs()? - r { q.checked_add(1)? } else { q };
        return i64::try_from(q).ok().map(Tick);
    }
    if let Ok(i) = s.parse::<i64>() {
        return i.checked_mul(TICKS_PER_SECOND).map(Tick);
    }
    s.parse::<f64>().ok().map(Tick::from_seconds_f64)
}

/// The timing attributes [`attr_time`] reads where a missing value means 0.
const TIME_ATTRIBUTES: [&str; 4] = ["offset", "start", "duration", "tcStart"];

/// Format ticks as an FCPXML rational time, frame-based at `rate` when the value is on a frame.
pub(crate) fn fmt_time(t: Tick, rate: FrameRate) -> String {
    if t == Tick::ZERO {
        return "0s".into();
    }
    let f = rate.frame_at(t);
    if rate.tick_of(f) == t {
        let num = f as i128 * rate.den as i128;
        let den = rate.num as i128;
        if num % den == 0 {
            return format!("{}s", num / den);
        }
        return format!("{num}/{den}s");
    }
    let g = gcd(t.0 as i128, TICKS_PER_SECOND as i128);
    let (a, b) = (t.0 as i128 / g, TICKS_PER_SECOND as i128 / g);
    if b == 1 { format!("{a}s") } else { format!("{a}/{b}s") }
}

fn attr_time(n: Node, name: &str) -> Option<Tick> {
    n.attribute(name).and_then(parse_time)
}

fn rate_from_frame_duration(s: &str) -> Option<FrameRate> {
    let s = s.trim().strip_suffix('s')?;
    let (a, b) = s.split_once('/').unwrap_or((s, "1"));
    let (a, b): (i64, i64) = (a.parse().ok()?, b.parse().ok()?);
    // both parts must be positive: a zero or negative numerator of the rate divides by zero later
    (a > 0 && b > 0).then(|| FrameRate::new(b, a))
}

fn audio_rate_str(sr: u32) -> String {
    if sr.is_multiple_of(1000) { format!("{}k", sr / 1000) } else { format!("{}k", sr as f64 / 1000.0) }
}

fn parse_audio_rate(s: &str) -> Option<u32> {
    let s = s.trim();
    let r = match s.strip_suffix('k') {
        Some(k) => k.parse::<f64>().ok().map(|v| (v * 1000.0).round() as u32),
        None => s.parse().ok(),
    };
    r.filter(|&sr| sr > 0 && sr <= 384_000)
}

// ---------------------------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------------------------

#[derive(Clone)]
struct Asset {
    item: ItemId,
    start: Tick,
    has_video: bool,
    has_audio: bool,
}

/// Most times truncated media is imported again at a shallower depth.
const MAX_REIMPORTS: usize = 4096;

/// Deepest storyline/element nesting a hostile file may walk. The FCPXML structure can nest
/// connected clips and secondary storylines without limit, and layout recurses once per level
/// (audit: FilmCraft F3).
const MAX_XML_DEPTH: usize = 128;

struct Imp<'a, 'i, 'r> {
    b: Builder,
    opts: &'a ImportOptions,
    report: &'r mut Report,
    formats: HashMap<String, (FrameRate, u32, u32)>,
    asset_nodes: HashMap<String, Node<'a, 'i>>,
    assets: HashMap<String, Asset>,
    media_nodes: HashMap<String, Node<'a, 'i>>,
    media_items: HashMap<String, ItemId>,
    media_active: HashSet<String>,
    /// Audio of ref-clips whose nested sequence had no sound yet because a sequence inside it was
    /// cut off at a depth limit, by the sequence holding the ref-clip. A later, shallower import
    /// of that nested sequence may bring its sound back; it is placed once the document is read.
    pending_audio: HashMap<ItemId, Vec<PendingAudio<'a, 'i>>>,
    /// Each sequence's audio in the order it was met, so deferred audio is placed in that order.
    audio_replay: HashMap<ItemId, AudioReplay<'a, 'i>>,
    /// Traversals cut short by either the media-chain or XML-layout depth limit.
    depth_hits: usize,
    /// Media imported incomplete (a nested one below it was left out), by id: the
    /// (media-chain, XML-layout) depths it was imported at. Retry when neither depth is
    /// worse and at least one is shallower; both limits must still be respected.
    media_truncated_at: HashMap<String, (usize, usize)>,
    /// Re-imports of truncated media still allowed.
    reimports_left: usize,
    /// Nested references cached media may still be checked through ([`crate::common::reaches_active`]).
    cache_edges_left: usize,
    effects: HashMap<String, String>,
    /// Current storyline/element nesting, checked against [`MAX_XML_DEPTH`].
    depth: usize,
}

/// The audio half of a ref-clip whose nested sequence did not have any sound yet.
struct PendingAudio<'a, 'i> {
    /// Sequence holding the ref-clip.
    parent: ItemId,
    /// The nested sequence the ref-clip refers to.
    child: ItemId,
    audio: TrackItem,
    /// The ref-clip's picture, linked to the audio once it is placed.
    video: Option<ClipId>,
    /// The ref-clip, whose audio warnings are reported only once its sound is placed.
    diagnostics: Option<Node<'a, 'i>>,
}

/// A sequence's audio placements, kept until the deferred audio is placed: the preferred tracks
/// in the order met, and the audio the track limit has refused so far (a later replay in that
/// order may still find room for it).
#[derive(Default)]
struct AudioReplay<'a, 'i> {
    order: Vec<(ClipId, usize)>,
    unplaced: Vec<TrackItem>,
    /// Audio → its picture and the link they share once placed.
    paired: HashMap<ClipId, (ClipId, Option<u64>)>,
    /// Video clip → (track, index), built once: replays never move video clips.
    video_index: Option<HashMap<ClipId, (usize, usize)>>,
    /// Audio preferring a track past the limit: it can never be placed and is only reported.
    final_cap_skips: usize,
    /// Deferred audio → the element its warnings come from.
    diagnostics: HashMap<ClipId, Node<'a, 'i>>,
}

/// One audio clip to plan, in encounter order.
#[derive(Clone, Copy)]
struct AudioInterval {
    id: ClipId,
    preferred: usize,
    start: Tick,
    end: Tick,
}

/// Spend `work` from `left`, or nothing when it does not cover it.
fn spend_audio_work(left: &mut usize, work: usize) -> bool {
    let Some(rest) = left.checked_sub(work) else { return false };
    *left = rest;
    true
}

/// Cost units of one lookup in an index of `items` (logarithmic; units, not instructions).
fn audio_index_work(items: usize) -> usize {
    (usize::BITS - items.leading_zeros()) as usize + 1
}

/// Cost units of sorting `items`.
fn audio_sort_work(items: usize) -> usize {
    if items < 2 { 0 } else { items.saturating_mul(audio_index_work(items)) }
}

/// The track each clip gets when placed in order on the first track at or after its preferred one
/// where it overlaps nothing (what [`Builder::place`] does), found with ordered per-track indexes
/// and paid for from `work`, final track sorts included. Nothing is placed: `None` when the
/// budget runs out, and a clip no track below the limit can take is planned as `None`.
fn indexed_audio_plan(audio: &[AudioInterval], transitions: &[usize], work: &mut usize) -> Option<Vec<(ClipId, Option<usize>)>> {
    let mut tracks: Vec<BTreeSet<(Tick, Tick, ClipId)>> = Vec::new();
    let mut plan = Vec::with_capacity(audio.len());
    for clip in audio {
        let mut placed = None;
        for track in clip.preferred..MAX_IMPORTED_TRACKS {
            if !spend_audio_work(work, 1) {
                return None;
            }
            if track >= tracks.len() {
                if !spend_audio_work(work, track + 1 - tracks.len()) {
                    return None;
                }
                tracks.resize_with(track + 1, BTreeSet::new);
            }
            let intervals = tracks.get_mut(track)?;
            let index_work = audio_index_work(intervals.len());
            if !spend_audio_work(work, index_work.saturating_mul(2)) {
                return None;
            }
            // Clips on a track never overlap, so only the neighbours either side of the start can.
            let at = (clip.start, Tick(i64::MAX), ClipId(u64::MAX));
            let overlaps = |&(start, end, _): &(Tick, Tick, ClipId)| start < clip.end && clip.start < end;
            let before = intervals.range(..=at).next_back().is_some_and(overlaps);
            let after = intervals.range((std::ops::Bound::Excluded(at), std::ops::Bound::Unbounded)).next().is_some_and(overlaps);
            if before || after {
                continue;
            }
            if !spend_audio_work(work, index_work) {
                return None;
            }
            intervals.insert((clip.start, clip.end, clip.id));
            placed = Some(track);
            break;
        }
        plan.push((clip.id, placed));
    }
    for track in 0..tracks.len().max(transitions.len()) {
        let items = tracks.get(track).map_or(0, BTreeSet::len);
        let transitions = transitions.get(track).copied().unwrap_or(0);
        if !spend_audio_work(work, audio_sort_work(items).saturating_add(audio_sort_work(transitions))) {
            return None;
        }
    }
    Some(plan)
}

/// Whether the sequence `id` has any sound.
fn has_sound(p: &Project, id: ItemId) -> bool {
    p.sequence(id).is_some_and(|s| s.audio_tracks.iter().any(|t| !t.items.is_empty()))
}

/// The video clip `id` at its indexed position, if it is still there.
fn indexed_video<'s>(seq: &'s mut Sequence, index: &HashMap<ClipId, (usize, usize)>, id: ClipId) -> Option<&'s mut TrackItem> {
    let &(track, item) = index.get(&id)?;
    seq.video_tracks.get_mut(track)?.items.get_mut(item).filter(|v| v.id == id)
}

/// Placement context of a storyline element.
struct Ctx {
    /// The sequence being laid out.
    sequence: ItemId,
    seq_rate: FrameRate,
    frame: (u32, u32),
}

pub(crate) fn import(text: &str, opts: &ImportOptions, report: &mut Report) -> Result<Imported> {
    let doc = crate::xml::parse(text).map_err(|e| Error::parse(Format::Fcpxml, e))?;
    let root = doc.root_element();
    if root.tag_name().name() != "fcpxml" {
        return Err(Error::parse(Format::Fcpxml, "root element is not <fcpxml>"));
    }
    if let Some(v) = root.attribute("version") {
        let minor = v.split('.').nth(1).and_then(|m| m.parse::<u32>().ok()).unwrap_or(0);
        if !v.starts_with("1.") || minor > 11 {
            report.info(format!("FCPXML version {v} is newer than 1.11; unknown elements were ignored"));
        }
    }
    let lib_name = child(root, "library").and_then(|l| child(l, "event")).and_then(|e| e.attribute("name")).unwrap_or("Imported FCPXML");
    let mut imp = Imp {
        b: Builder::new(lib_name),
        opts,
        report,
        formats: HashMap::new(),
        asset_nodes: HashMap::new(),
        assets: HashMap::new(),
        media_nodes: HashMap::new(),
        media_items: HashMap::new(),
        media_active: HashSet::new(),
        pending_audio: HashMap::new(),
        audio_replay: HashMap::new(),
        depth_hits: 0,
        media_truncated_at: HashMap::new(),
        reimports_left: MAX_REIMPORTS,
        cache_edges_left: crate::common::MAX_CACHE_EDGES,
        effects: HashMap::new(),
        depth: 0,
    };
    // A timing that is not a time (malformed, or too large for the timeline) is read as if it
    // were absent: say so once, with how many there were.
    let unreadable = doc.descendants().flat_map(|n| n.attributes()).filter(|a| TIME_ATTRIBUTES.contains(&a.name()) && parse_time(a.value()).is_none()).count();
    if unreadable > 0 {
        imp.report.warn(format!("{unreadable} time value(s) could not be read (malformed, or too large) and were ignored"));
    }
    if let Some(res) = child(root, "resources") {
        for r in elements(res) {
            let Some(id) = r.attribute("id") else { continue };
            match r.tag_name().name() {
                "format" => {
                    let rate = match r.attribute("frameDuration") {
                        Some(fd) => rate_from_frame_duration(fd).unwrap_or_else(|| {
                            imp.report.warn(format!("format \"{id}\" has an invalid frameDuration \"{fd}\"; the default frame rate was used"));
                            FrameRate::default()
                        }),
                        None => FrameRate::default(),
                    };
                    let w = r.attribute("width").and_then(|v| v.parse().ok()).unwrap_or(1920);
                    let h = r.attribute("height").and_then(|v| v.parse().ok()).unwrap_or(1080);
                    imp.formats.insert(id.into(), (rate, w, h));
                }
                "asset" => {
                    imp.asset_nodes.insert(id.into(), r);
                }
                "media" => {
                    imp.media_nodes.insert(id.into(), r);
                }
                "effect" => {
                    imp.effects.insert(id.into(), r.attribute("name").unwrap_or("").to_string());
                }
                _ => {}
            }
        }
    }
    let mut events: Vec<Node> = Vec::new();
    if let Some(lib) = child(root, "library") {
        events.extend(children(lib, "event"));
    }
    events.extend(children(root, "event"));
    for ev in events {
        let bin = imp.b.bin(ev.attribute("name").unwrap_or("Event"), None);
        for c in elements(ev) {
            match c.tag_name().name() {
                "project" => {
                    if let Some(s) = child(c, "sequence") {
                        let name = c.attribute("name").unwrap_or("Project");
                        let id = imp.sequence(s, name, Some(bin), None);
                        imp.b.top.push(id);
                    }
                }
                "asset-clip" | "clip" => {
                    if let Some(r) = c.attribute("ref") {
                        imp.asset(r, Some(bin));
                    }
                }
                _ => {}
            }
        }
    }
    for p in children(root, "project") {
        if let Some(s) = child(p, "sequence") {
            let id = imp.sequence(s, p.attribute("name").unwrap_or("Project"), None, None);
            imp.b.top.push(id);
        }
    }
    if imp.b.p.items.is_empty() {
        return Err(Error::Empty);
    }
    imp.restore_deferred_audio();
    Ok(imp.b.finish())
}

fn flag(n: Node, name: &str) -> Option<bool> {
    n.attribute(name).map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

impl<'a, 'i> Imp<'a, 'i, '_> {
    fn asset(&mut self, id: &str, bin: Option<BinId>) -> Option<Asset> {
        if let Some(a) = self.assets.get(id) {
            return Some(a.clone());
        }
        let n = *self.asset_nodes.get(id)?;
        let name = n.attribute("name").unwrap_or("Asset").to_string();
        let src = child(n, "media-rep").and_then(|m| m.attribute("src")).or_else(|| n.attribute("src"));
        let fmt = n.attribute("format").and_then(|f| self.formats.get(f)).copied();
        let audio_flag = flag(n, "hasAudio");
        let mut has_video = flag(n, "hasVideo").unwrap_or(false);
        let mut has_audio = audio_flag.unwrap_or(false);
        if !has_video && !has_audio {
            // Neither flag says what the asset carries: guess from the extension. An audio file
            // gets audio (it used to get no kind, and its clips left the timeline), unless an
            // explicit hasAudio="0" says otherwise; anything else is a picture.
            if kind_from_ext(src.unwrap_or(&name)) == MediaKind::AudioOnly {
                has_audio = audio_flag.is_none();
            } else {
                has_video = true;
            }
        }
        let start = attr_time(n, "start").unwrap_or(Tick::ZERO);
        let rate = fmt.map(|f| f.0).unwrap_or_default();
        let spec = MediaSpec {
            duration: attr_time(n, "duration"),
            video: has_video.then(|| fmt.map(|(r, w, h)| (w, h, r)).unwrap_or((1920, 1080, rate))),
            audio: has_audio.then(|| {
                (n.attribute("audioRate").and_then(parse_audio_rate).unwrap_or(48_000), n.attribute("audioChannels").and_then(|c| c.parse().ok()).unwrap_or(2))
            }),
            start_tc: (start != Tick::ZERO).then(|| rate.frame_at(start)),
            kind: None,
        };
        let item = match src {
            Some(url) => {
                let p = resolve_url(url, self.opts.base_dir.as_deref());
                self.b.file_media(&format!("file:{p}"), &name, &p, &spec, bin)
            }
            None => {
                self.report.warn(format!("asset \"{name}\" has no media; imported offline"));
                let p = resolve_path(&name, self.opts.base_dir.as_deref());
                let it = self.b.file_media(&format!("asset:{id}"), &name, &p, &spec, bin);
                if let Some(m) = self.b.p.item_mut(it).and_then(|i| i.as_media_mut()) {
                    m.offline = true;
                }
                it
            }
        };
        let a = Asset { item, start, has_video, has_audio };
        self.assets.insert(id.into(), a.clone());
        Some(a)
    }

    /// Whether the cached media item `root` reaches media being imported right now: an item
    /// imported again keeps its id, so a cached ancestor that already points to it must not be put
    /// inside it, even when no resource id on the way is active.
    fn cache_reaches_active(&mut self, root: ItemId) -> bool {
        let active: HashSet<ItemId> = self.media_active.iter().filter_map(|id| self.media_items.get(id).copied()).collect();
        crate::common::reaches_active(&self.b.p, root, &active, &mut self.cache_edges_left)
    }

    /// Whether `root` is, or reaches, `target`, from the same traversal budget (true when it runs out).
    fn cache_reaches(&mut self, root: ItemId, target: ItemId) -> bool {
        crate::common::reaches_active(&self.b.p, root, &HashSet::from([target]), &mut self.cache_edges_left)
    }

    /// Place deferred audio once every sequence has had its shallower re-imports. Parents are
    /// revisited in waves, in a fixed order, so a parent whose sound came back in one wave makes
    /// the ref-clips to it ready in the next.
    fn restore_deferred_audio(&mut self) {
        let mut pending: Vec<_> = std::mem::take(&mut self.pending_audio).into_values().flatten().collect();
        pending.sort_by_key(|p| p.audio.id.0);
        'waves: while !pending.is_empty() {
            let mut waiting = Vec::new();
            let mut ready: HashMap<ItemId, Vec<PendingAudio<'a, 'i>>> = HashMap::new();
            for intent in pending {
                if self.cache_edges_left == 0 {
                    self.report_audio_work_limit();
                    break 'waves;
                }
                self.cache_edges_left -= 1;
                if has_sound(&self.b.p, intent.child) {
                    ready.entry(intent.parent).or_default().push(intent);
                } else {
                    waiting.push(intent);
                }
            }
            let mut batches: Vec<_> = ready.into_iter().collect();
            batches.sort_by_key(|(_, batch)| batch.first().map(|p| p.audio.id.0));
            let mut progressed = false;
            for (parent, batch) in batches {
                match self.replay_parent_audio(parent, batch) {
                    Some(new_audio) => progressed |= new_audio,
                    None => {
                        self.report_audio_work_limit();
                        break 'waves;
                    }
                }
            }
            if !progressed {
                break;
            }
            pending = waiting;
        }
        // Only final outcomes are reported: a later replay may have found room for earlier refusals,
        // or moved placed audio off the last track.
        let mut parents: Vec<_> = self.audio_replay.iter().collect();
        parents.sort_by_key(|(parent, state)| (state.order.first().map(|p| p.0.0), parent.0));
        for (parent, state) in parents {
            // Audio that never found a track (no replay reached it, or the last one refused it)
            // leaves its picture unlinked.
            let unplaced_links: HashMap<_, _> =
                state.unplaced.iter().filter_map(|a| state.paired.get(&a.id)).filter_map(|&(video, link)| link.map(|link| (video, link))).collect();
            if !unplaced_links.is_empty()
                && let Some(seq) = self.b.p.sequence_mut(*parent)
            {
                for video in seq.video_tracks.iter_mut().flat_map(|t| &mut t.items) {
                    if unplaced_links.get(&video.id).is_some_and(|link| video.link == Some(*link)) {
                        video.link = None;
                    }
                }
            }
            for _ in 0..state.unplaced.len().saturating_add(state.final_cap_skips) {
                self.report.warn(format!("FCPXML Audio lane exceeds the {MAX_IMPORTED_TRACKS}-track import limit; clip was skipped"));
            }
            if state.diagnostics.is_empty() {
                continue;
            }
            let placed: HashSet<_> = self.b.p.sequence(*parent).into_iter().flat_map(|s| &s.audio_tracks).flat_map(|t| &t.items).map(|a| a.id).collect();
            // Warnings of deferred audio only for the clips finally placed, once each, in the order met.
            for element in state.order.iter().filter(|(id, _)| placed.contains(id)).filter_map(|(id, _)| state.diagnostics.get(id)) {
                report_audio_adjustments(*element, &self.effects, self.report);
            }
        }
    }

    fn report_audio_work_limit(&mut self) {
        self.report.warn("FCPXML deferred audio exceeds the cache traversal budget; remaining audio was skipped");
    }

    /// Place a parent's audio again in the order it was met, now with the deferred audio whose
    /// nested sequence has sound, keeping the parent's tracks and everything else in it. The whole
    /// placement is planned and paid for from the traversal budget before the parent or its record
    /// is touched: `None` (the budget ran out) leaves both as they were.
    fn replay_parent_audio(&mut self, parent: ItemId, intents: Vec<PendingAudio<'a, 'i>>) -> Option<bool> {
        let Some(state) = self.audio_replay.get(&parent) else { return Some(false) };
        let Some(stored) = self.b.p.sequence(parent) else { return Some(false) };
        let had_audio = stored.audio_tracks.iter().any(|t| !t.items.is_empty());
        let count = stored.audio_tracks.iter().map(|t| t.items.len()).sum::<usize>();
        let video_work = if state.video_index.is_none() { stored.video_tracks.iter().map(|t| t.items.len()).sum::<usize>() } else { 0 };
        let work = count
            .saturating_mul(3)
            .saturating_add(state.unplaced.len().saturating_mul(4))
            .saturating_add(state.order.len().saturating_mul(4))
            .saturating_add(state.paired.len().saturating_mul(2))
            .saturating_add(intents.len().saturating_mul(4))
            .saturating_add(video_work)
            .saturating_add(stored.audio_tracks.len())
            .saturating_add(stored.video_tracks.len());
        if !spend_audio_work(&mut self.cache_edges_left, work) {
            return None;
        }
        // Audio placed again adds a reference to its nested sequence: refuse one that would put
        // the parent inside itself. Each nested sequence is walked once per replay.
        let mut candidates: Vec<_> = state.unplaced.iter().map(|a| (a.id, a.item)).chain(intents.iter().map(|p| (p.audio.id, p.child))).collect();
        if !spend_audio_work(&mut self.cache_edges_left, audio_sort_work(candidates.len())) {
            return None;
        }
        candidates.sort_by_key(|p| p.0.0);
        let mut rejected = HashSet::new();
        let mut reachability = HashMap::new();
        for (id, child) in candidates {
            let reaches_parent = match reachability.get(&child) {
                Some(&reaches) => reaches,
                None => {
                    let reaches = self.cache_reaches(child, parent);
                    if self.cache_edges_left == 0 {
                        return None;
                    }
                    reachability.insert(child, reaches);
                    reaches
                }
            };
            if reaches_parent {
                self.report.warn("FCPXML deferred audio could form a recursive graph or exceeds the cache traversal budget; audio was skipped");
                rejected.insert(id);
            }
        }
        let state = self.audio_replay.get(&parent)?;
        let stored = self.b.p.sequence(parent)?;
        let items: HashMap<_, _> = stored
            .audio_tracks
            .iter()
            .flat_map(|track| &track.items)
            .chain(&state.unplaced)
            .chain(intents.iter().map(|p| &p.audio))
            .map(|a| (a.id, a))
            .collect();
        let audio: Vec<_> = state
            .order
            .iter()
            .filter(|placement| !rejected.contains(&placement.0))
            .filter_map(|&(id, preferred)| items.get(&id).map(|a| AudioInterval { id, preferred, start: a.start, end: a.end() }))
            .collect();
        let transitions: Vec<_> = stored.audio_tracks.iter().map(|t| t.transitions.len()).collect();
        let plan = indexed_audio_plan(&audio, &transitions, &mut self.cache_edges_left)?;
        // Nothing stored has changed so far: a refusal only spent budget and reported.
        let Some(mut state) = self.audio_replay.remove(&parent) else { return Some(false) };
        for intent in intents {
            let id = intent.audio.id;
            state.unplaced.push(intent.audio);
            if let Some(element) = intent.diagnostics {
                state.diagnostics.insert(id, element);
            }
            if let Some(video) = intent.video {
                state.paired.insert(id, (video, None));
            }
        }
        state.unplaced.retain(|a| !rejected.contains(&a.id));
        state.paired.retain(|id, _| !rejected.contains(id));
        state.diagnostics.retain(|id, _| !rejected.contains(id));
        let Some(stored) = self.b.p.sequence_mut(parent) else {
            self.audio_replay.insert(parent, state);
            return Some(false);
        };
        let empty = empty_sequence(stored.settings.clone());
        let mut seq = std::mem::replace(stored, empty);
        let video_index = state.video_index.get_or_insert_with(|| {
            seq.video_tracks.iter().enumerate().flat_map(|(track, t)| t.items.iter().enumerate().map(move |(item, clip)| (clip.id, (track, item)))).collect()
        });
        for (audio, _) in &state.order {
            if let Some(&(video, Some(link))) = state.paired.get(audio)
                && let Some(v) = indexed_video(&mut seq, video_index, video)
                && v.link == Some(link)
            {
                v.link = None;
            }
        }
        let mut items: HashMap<_, _> = std::mem::take(&mut state.unplaced).into_iter().map(|a| (a.id, a)).collect();
        for track in &mut seq.audio_tracks {
            for item in std::mem::take(&mut track.items) {
                items.insert(item.id, item);
            }
        }
        for (id, track) in plan {
            let Some(mut audio) = items.remove(&id) else { continue };
            let Some(track) = track.filter(|&t| self.b.ensure_tracks(&mut seq, TrackKind::Audio, t.saturating_add(1))) else {
                if state.paired.contains_key(&id) {
                    audio.link = None;
                }
                state.unplaced.push(audio);
                continue;
            };
            if let Some(&(video, saved)) = state.paired.get(&id)
                && let Some(v) = indexed_video(&mut seq, video_index, video)
            {
                let link = match v.link.or(saved) {
                    Some(link) => link,
                    None => self.b.link_id(),
                };
                v.link = Some(link);
                audio.link = Some(link);
                if let Some(p) = state.paired.get_mut(&id) {
                    p.1 = Some(link);
                }
            }
            match seq.audio_tracks.get_mut(track) {
                Some(t) => t.items.push(audio),
                None => state.unplaced.push(audio),
            }
        }
        // The plan paid for these sorts; video tracks were never reordered.
        for track in &mut seq.audio_tracks {
            track.sort();
        }
        let new_audio = !had_audio && seq.audio_tracks.iter().any(|t| !t.items.is_empty());
        if let Some(stored) = self.b.p.sequence_mut(parent) {
            *stored = seq;
        }
        self.audio_replay.insert(parent, state);
        Some(new_audio)
    }

    /// Nested sequence from a `<media>` resource.
    fn media(&mut self, id: &str) -> Option<ItemId> {
        // Checked before the cache: a truncated resource being imported again already has an
        // item, and a reference back to it must never make that item contain itself.
        if self.media_active.contains(id) {
            self.report.warn(format!("recursive FCPXML media resource {id:?} ignored"));
            return None;
        }
        let depth = self.media_active.len();
        let mut again = None;
        if let Some(i) = self.media_items.get(id).copied() {
            // Imported with a nested one cut off: import it again (into the same item) where that
            // one now fits.
            let shallower =
                self.media_truncated_at.get(id).is_some_and(|&(media, xml)| depth <= media && self.depth <= xml && (depth < media || self.depth < xml));
            if !shallower || self.reimports_left == 0 {
                if self.cache_reaches_active(i) {
                    self.depth_hits += 1;
                    self.report
                        .warn(format!("FCPXML cached media {id:?} could form a recursive graph or exceeds the cache traversal budget; imported as a gap"));
                    return None;
                }
                return Some(i);
            }
            self.reimports_left -= 1;
            again = Some(i);
        }
        let n = *self.media_nodes.get(id)?;
        let s = child(n, "sequence")?;
        // The active set is the current nesting chain: a long acyclic chain of compound clips
        // would otherwise recurse once per resource.
        if depth >= crate::MAX_NESTING_DEPTH {
            self.depth_hits += 1;
            self.report.warn(format!("FCPXML media resource {id:?} is nested too deeply; imported as a gap"));
            return None;
        }
        if !self.media_active.insert(id.into()) {
            self.report.warn(format!("recursive FCPXML media resource {id:?} ignored"));
            return None;
        }
        // Mark the resource before descending: a compound clip can reference itself through a
        // ref-clip before a completed sequence is available to cache.
        let name = n.attribute("name").unwrap_or("Compound Clip").to_string();
        let hits_before = self.depth_hits;
        let item = self.sequence(s, &name, None, again);
        self.media_active.remove(id);
        self.media_items.insert(id.into(), item);
        if self.depth_hits > hits_before {
            self.media_truncated_at.insert(id.into(), (depth, self.depth));
        } else {
            self.media_truncated_at.remove(id);
        }
        Some(item)
    }

    fn sequence(&mut self, s: Node<'a, 'i>, name: &str, bin: Option<BinId>, reuse: Option<ItemId>) -> ItemId {
        let (rate, w, h) = s.attribute("format").and_then(|f| self.formats.get(f)).copied().unwrap_or((FrameRate::default(), 1920, 1080));
        let df = s.attribute("tcFormat") == Some("DF");
        let mut settings = settings_for(rate, w, h, df);
        if let Some(sr) = s.attribute("audioRate").and_then(parse_audio_rate) {
            settings.sample_rate = sr;
        }
        let id = reuse.unwrap_or_else(|| self.b.reserve_sequence(name, settings.clone(), bin));
        // Building it again replaces its clips and their deferred audio, not its item.
        self.pending_audio.remove(&id);
        self.audio_replay.remove(&id);
        let mut seq = empty_sequence(settings);
        let tc_start = attr_time(s, "tcStart").unwrap_or(Tick::ZERO);
        seq.start_timecode = rate.frame_at(tc_start);
        let ctx = Ctx { sequence: id, seq_rate: rate, frame: (w, h) };
        self.b.ensure_tracks(&mut seq, TrackKind::Video, 1);
        self.b.ensure_tracks(&mut seq, TrackKind::Audio, 1);
        if let Some(spine) = child(s, "spine") {
            // Sequence time origin is tcStart.
            self.storyline(&mut seq, &ctx, spine, -tc_start, 0, true);
        }
        seq.markers.sort_by_key(|m| m.start);
        self.b.put_sequence(id, seq);
        id
    }

    /// Lay out a storyline, refusing nesting past [`MAX_XML_DEPTH`].
    fn storyline(&mut self, seq: &mut Sequence, ctx: &Ctx, spine: Node<'a, 'i>, origin: Tick, lane: i32, primary: bool) {
        if self.depth >= MAX_XML_DEPTH {
            self.depth_hits += 1;
            self.report.warn(format!("XML storylines are nested too deeply (more than {MAX_XML_DEPTH}); deeper clips were skipped"));
            return;
        }
        self.depth += 1;
        self.storyline_inner(seq, ctx, spine, origin, lane, primary);
        self.depth -= 1;
    }

    /// Lay out a storyline. `origin` maps the storyline's offsets to timeline time
    /// (`timeline = origin + offset`). `lane` is the storyline's lane (0 = primary).
    fn storyline_inner(&mut self, seq: &mut Sequence, ctx: &Ctx, spine: Node<'a, 'i>, origin: Tick, lane: i32, primary: bool) {
        // (timeline start, timeline end, video clip on this storyline's track)
        let mut laid: Vec<(Tick, Tick, Option<filmcraft_project::ClipId>)> = Vec::new();
        let mut transitions: Vec<(usize, Node)> = Vec::new();
        for el in elements(spine) {
            let tag = el.tag_name().name();
            if tag == "transition" {
                transitions.push((laid.len(), el));
                continue;
            }
            let offset = attr_time(el, "offset").unwrap_or(Tick::ZERO);
            let t0 = origin + offset;
            let (end, clip) = self.element(seq, ctx, el, t0, lane, primary);
            laid.push((t0, end, clip));
        }
        let vidx = if lane >= 0 { lane as usize } else { usize::MAX };
        for (pos, el) in transitions {
            if vidx == usize::MAX {
                self.report.warn("transitions on audio storylines are not supported");
                continue;
            }
            let start = origin + attr_time(el, "offset").unwrap_or(Tick::ZERO);
            let dur = attr_time(el, "duration").unwrap_or(Tick::ZERO);
            if dur <= Tick::ZERO {
                continue;
            }
            let name = child(el, "filter-video")
                .and_then(|f| f.attribute("ref").and_then(|r| self.effects.get(r).cloned()).or_else(|| f.attribute("name").map(str::to_string)))
                .filter(|n| !n.is_empty())
                .or_else(|| el.attribute("name").map(str::to_string))
                .unwrap_or_else(|| "Cross Dissolve".into());
            let prev = pos.checked_sub(1).and_then(|i| laid.get(i)).copied();
            let next = laid.get(pos).copied();
            let from = prev.and_then(|p| p.2.map(|c| (c, p.1)));
            let to = next.and_then(|n| n.2.map(|c| (c, n.0)));
            if from.is_none() && to.is_none() {
                continue;
            }
            let cut = to.map(|t| t.1).or(from.map(|f| f.1)).unwrap_or(start);
            let align = if cut == start {
                TransitionAlign::StartAtCut
            } else if cut == start + dur {
                TransitionAlign::EndAtCut
            } else {
                TransitionAlign::CenterAtCut
            };
            let effect = transition_effect(&name, false, self.report);
            let id = TransitionId(self.b.alloc());
            // The clips may have been moved to another track by placement; find the track holding them.
            let clip = from.or(to).map(|c| c.0);
            if let Some(t) = seq.video_tracks.iter_mut().find(|t| clip.is_some_and(|c| t.item(c).is_some())) {
                t.transitions.push(Transition {
                    id,
                    effect,
                    start,
                    duration: dur,
                    from: from.map(|f| f.0),
                    to: to.map(|t| t.0),
                    align,
                    reverse: false,
                    sound: None,
                });
                t.sort();
            }
        }
    }

    /// Lay out one element, refusing nesting past [`MAX_XML_DEPTH`].
    fn element(&mut self, seq: &mut Sequence, ctx: &Ctx, el: Node<'a, 'i>, t0: Tick, lane: i32, primary: bool) -> (Tick, Option<filmcraft_project::ClipId>) {
        if self.depth >= MAX_XML_DEPTH {
            self.depth_hits += 1;
            self.report.warn(format!("XML elements are nested too deeply (more than {MAX_XML_DEPTH}); deeper clips were skipped"));
            return (t0, None);
        }
        self.depth += 1;
        let out = self.element_inner(seq, ctx, el, t0, lane, primary);
        self.depth -= 1;
        out
    }

    /// Lay out one storyline element at timeline time `t0`. Returns (timeline end, video clip).
    fn element_inner(
        &mut self,
        seq: &mut Sequence,
        ctx: &Ctx,
        el: Node<'a, 'i>,
        t0: Tick,
        lane: i32,
        primary: bool,
    ) -> (Tick, Option<filmcraft_project::ClipId>) {
        let tag = el.tag_name().name();
        let dur = attr_time(el, "duration").unwrap_or(Tick::ZERO);
        let local_start = attr_time(el, "start").unwrap_or(Tick::ZERO);
        let mut vclip = None;
        let mut placed: Vec<(TrackKind, filmcraft_project::ClipId)> = Vec::new();
        let name = el.attribute("name").unwrap_or("Clip").to_string();
        // A ref-clip whose nested sequence has no sound yet only because a sequence inside it was
        // cut off at a depth limit: its audio waits for the end of the import.
        let mut incomplete_audio = false;
        // Media and source in.
        let media: Option<(ItemId, Tick, bool, bool)> = match tag {
            "asset-clip" => el.attribute("ref").and_then(|r| self.asset(r, None)).map(|a| (a.item, a.start, a.has_video, a.has_audio)),
            "clip" => {
                // A clip wraps video/audio/asset-clip children that reference the asset.
                let inner = elements(el).find(|c| matches!(c.tag_name().name(), "video" | "audio" | "asset-clip") && c.attribute("ref").is_some());
                inner.and_then(|c| {
                    let a = self.asset(c.attribute("ref").unwrap_or(""), None)?;
                    // inner local time = inner.start + (t - inner.offset)
                    let shift = attr_time(c, "start").unwrap_or(Tick::ZERO) - attr_time(c, "offset").unwrap_or(Tick::ZERO);
                    let v = a.has_video && c.tag_name().name() != "audio";
                    let au = a.has_audio && (c.tag_name().name() != "video" || elements(el).any(|x| x.has_tag_name("audio")));
                    Some((a.item, a.start - shift, v, au))
                })
            }
            "ref-clip" => el.attribute("ref").and_then(|r| {
                let item = self.media(r)?;
                let tc = self.b.p.sequence(item).map(|s| s.settings.frame_rate.tick_of(s.start_timecode)).unwrap_or(Tick::ZERO);
                let has_audio = has_sound(&self.b.p, item);
                incomplete_audio = !has_audio && (self.media_truncated_at.contains_key(r) || self.pending_audio.contains_key(&item));
                Some((item, tc, true, has_audio))
            }),
            "gap" => None,
            "title" | "video" | "audio" | "sync-clip" | "mc-clip" | "live-drawing" => {
                self.report.warn(format!("FCPXML <{tag}> elements are not supported and were skipped"));
                None
            }
            _ => None,
        };
        let (speed, reverse, hold, src_base) = time_map(el, local_start).unwrap_or_else(|| {
            self.report.warn(format!("FCPXML clip \"{name}\" has a timeMap with no time between its first and last points; imported at normal speed"));
            (1.0, false, false, local_start)
        });
        if let Some((item, origin, has_v, has_a)) = media
            && dur > Tick::ZERO
        {
            let src_in = src_base - origin;
            let src_enable = el.attribute("srcEnable").unwrap_or("all");
            let want_v = has_v && src_enable != "audio" && lane >= 0;
            let want_a = has_a && src_enable != "video";
            let defer_audio = incomplete_audio && src_enable != "video";
            let link = if want_v && want_a { Some(self.b.link_id()) } else { None };
            for (kind, want) in [(TrackKind::Video, want_v), (TrackKind::Audio, want_a)] {
                let deferred = kind == TrackKind::Audio && defer_audio;
                if !want && !deferred {
                    continue;
                }
                let mut ti = self.b.clip(item, kind, &name, t0, dur, src_in.max(Tick::ZERO));
                ti.speed = speed;
                ti.reverse = reverse;
                ti.maintain_pitch = speed != 1.0 && !hold && preserves_pitch(el);
                if hold {
                    ti.frame_hold = Some(src_in.max(Tick::ZERO));
                }
                ti.link = link;
                ti.enabled = flag(el, "enabled").unwrap_or(true);
                if let Some(l) = el.attribute("label").and_then(Label::from_name) {
                    ti.label = l;
                }
                self.adjustments(&mut ti, el, local_start, src_in, speed, ctx, kind, deferred);
                if !primary || kind == TrackKind::Audio {
                    ti.markers = self.markers(el, local_start, src_in, speed, ctx.seq_rate);
                }
                let pref = match kind {
                    TrackKind::Video => lane.max(0) as usize,
                    TrackKind::Audio => {
                        if lane < 0 {
                            lane.unsigned_abs() as usize - 1
                        } else {
                            lane as usize
                        }
                    }
                };
                if kind == TrackKind::Audio {
                    let replay = self.audio_replay.entry(ctx.sequence).or_default();
                    // Past the last track: no replay can place it, and it must not move the others.
                    if pref >= MAX_IMPORTED_TRACKS {
                        replay.final_cap_skips = replay.final_cap_skips.saturating_add(1);
                        continue;
                    }
                    replay.order.push((ti.id, pref));
                    if !deferred && let Some(video) = vclip {
                        replay.paired.insert(ti.id, (video, link));
                    }
                }
                if deferred {
                    let pending = PendingAudio { parent: ctx.sequence, child: item, audio: ti, video: vclip, diagnostics: Some(el) };
                    self.pending_audio.entry(ctx.sequence).or_default().push(pending);
                    continue;
                }
                let id = ti.id;
                let track = if kind == TrackKind::Audio {
                    // Refused audio is kept (and reported at the end): placing deferred audio
                    // again in encounter order may still find room for it.
                    let (track, unplaced) = self.b.place_retaining(seq, kind, pref, ti);
                    if let Some(item) = unplaced {
                        self.audio_replay.entry(ctx.sequence).or_default().unplaced.push(item);
                    }
                    track
                } else {
                    self.b.place(seq, kind, pref, ti)
                };
                if track.is_none() {
                    if kind != TrackKind::Audio {
                        self.report.warn(format!("FCPXML {kind:?} lane exceeds the {MAX_IMPORTED_TRACKS}-track import limit; clip was skipped"));
                    }
                    continue;
                }
                placed.push((kind, id));
                if kind == TrackKind::Video {
                    vclip = Some(id);
                }
            }
        }
        if primary {
            // Markers on primary storyline elements are timeline markers.
            for m in self.markers(el, local_start, Tick::ZERO, 1.0, ctx.seq_rate) {
                seq.markers.push(Marker { start: t0 + m.start, ..m });
            }
        }
        // Connected clips and secondary storylines.
        for c in elements(el) {
            let Some(lane_attr) = c.attribute("lane") else { continue };
            let Ok(l) = lane_attr.trim().parse::<i32>() else {
                self.report.warn(format!("<{}> has lane \"{lane_attr}\", which is not a lane a sequence can have; skipped", c.tag_name().name()));
                continue;
            };
            let off = attr_time(c, "offset").unwrap_or(Tick::ZERO);
            let ct0 = t0 + (off - local_start);
            let clane = if lane > 0 && l > 0 { lane.saturating_add(l) } else { l };
            if c.has_tag_name("spine") {
                // Secondary storyline: children offsets are in the storyline's local time.
                let first = elements(c).filter(|x| !x.has_tag_name("transition")).find_map(|x| attr_time(x, "offset")).unwrap_or(Tick::ZERO);
                self.storyline(seq, ctx, c, ct0 - first, clane, false);
            } else {
                self.element(seq, ctx, c, ct0, clane, false);
            }
        }
        let _ = placed;
        (t0 + dur, vclip)
    }

    fn markers(&mut self, el: Node, local_start: Tick, src_in: Tick, speed: f64, rate: FrameRate) -> Vec<Marker> {
        let mut out = Vec::new();
        // FCPXML has no zero-duration marker: a point is written as one frame at the sequence rate.
        let frame = rate.frame_duration();
        for m in elements(el).filter(|m| matches!(m.tag_name().name(), "marker" | "chapter-marker")) {
            let rel = attr_time(m, "start").unwrap_or(Tick::ZERO) - local_start;
            let start = if src_in == Tick::ZERO && speed == 1.0 { rel } else { src_in + scaled(rel, speed) };
            let d = attr_time(m, "duration").unwrap_or(Tick::ZERO);
            out.push(Marker {
                url: String::new(),
                author: String::new(),
                custom_color: None,
                id: MarkerId(self.b.alloc()),
                start,
                duration: if d <= frame { Tick::ZERO } else { d },
                name: m.attribute("value").unwrap_or("").to_string(),
                comment: m.attribute("note").unwrap_or("").to_string(),
                kind: if m.has_tag_name("chapter-marker") { MarkerKind::Chapter } else { MarkerKind::Comment },
                color: if m.has_tag_name("chapter-marker") { Label::Mango } else { Label::Blue },
            });
        }
        out
    }

    /// `defer_diagnostics`: the clip is deferred audio, whose warnings wait until it is placed
    /// ([`report_audio_adjustments`]).
    #[allow(clippy::too_many_arguments)]
    fn adjustments(&mut self, ti: &mut TrackItem, el: Node, local_start: Tick, src_in: Tick, speed: f64, ctx: &Ctx, kind: TrackKind, defer_diagnostics: bool) {
        // keyframe time (element-local) -> media time
        let kt = |t: Tick| src_in + scaled(t - local_start, speed);
        let (fw, fh) = (ctx.frame.0 as f64, ctx.frame.1 as f64);
        let _ = ctx.seq_rate;
        // no `adjust-conform` means `fit`: the picture is scaled into the frame before any transform
        let mut conform = true;
        // a `<clip>` wraps the video it plays, which may carry its own conform; the clip's own overrides it
        if kind == TrackKind::Video
            && el.has_tag_name("clip")
            && let Some(inner) = elements(el).find(|c| matches!(c.tag_name().name(), "video" | "asset-clip") && c.attribute("ref").is_some())
            && let Some(a) = elements(inner).find(|a| a.has_tag_name("adjust-conform"))
        {
            let ty = a.attribute("type").unwrap_or("fit");
            conform = ty != "none";
            // the clip's own adjust-conform overrides this and reports for itself
            if ty == "fill" && !elements(el).any(|c| c.has_tag_name("adjust-conform")) {
                self.report.warn("adjust-conform \"fill\" is not supported; the clip was fitted to the frame instead");
            }
        }
        for a in elements(el) {
            match (a.tag_name().name(), kind) {
                ("adjust-conform", TrackKind::Video) => match a.attribute("type").unwrap_or("fit") {
                    "none" => conform = false,
                    "fill" => {
                        conform = true;
                        self.report.warn("adjust-conform \"fill\" is not supported; the clip was fitted to the frame instead");
                    }
                    _ => conform = true,
                },
                ("adjust-transform", TrackKind::Video) => {
                    let to_px = move |v: &str| {
                        let (x, y) = pair(v, finite);
                        Vec2::new(bounded(fw / 2.0 + x * fh / 100.0), bounded(fh / 2.0 - y * fh / 100.0))
                    };
                    if let Some(p) = self.kparam(a, "position", &kt, |v| ParamValue::Vec2(to_px(v)))
                        && (p.is_animated() || p.value.as_vec2().is_some_and(|v| (v.x - fw / 2.0).abs() > 1e-9 || (v.y - fh / 2.0).abs() > 1e-9))
                    {
                        set_param(ti, "motion", "position", p);
                    }
                    let mut nonuniform = false;
                    if let Some(p) = self.kparam(a, "scale", &kt, |v| {
                        let (x, y) = pair(v, number);
                        nonuniform |= (x - y).abs() > 1e-9;
                        ParamValue::Float(bounded(x * 100.0))
                    }) {
                        set_param(ti, "motion", "scale", p);
                    }
                    if nonuniform {
                        self.report.warn("non-uniform scale was imported as uniform scale");
                    }
                    if let Some(p) = self.kparam(a, "rotation", &kt, |v| ParamValue::Float(-number(v).unwrap_or(0.0))) {
                        set_param(ti, "motion", "rotation", p);
                    }
                    if let Some(p) = self.kparam(a, "anchor", &kt, |v| ParamValue::Vec2(to_px(v)))
                        && p.value.as_vec2().is_some_and(|v| (v.x - fw / 2.0).abs() > 1e-9 || (v.y - fh / 2.0).abs() > 1e-9)
                    {
                        set_param(ti, "motion", "anchor", p);
                    }
                }
                ("adjust-blend", TrackKind::Video) => {
                    if let Some(p) = self.kparam(a, "amount", &kt, |v| ParamValue::Float(bounded(number(v).unwrap_or(1.0) * 100.0))) {
                        set_param(ti, "opacity", "opacity", p);
                    }
                }
                ("adjust-volume", TrackKind::Audio) => {
                    if let Some(p) = self.kparam(a, "amount", &kt, |v| ParamValue::Float(parse_db(v))) {
                        set_param(ti, "volume", "level", p);
                    }
                }
                ("filter-video", TrackKind::Video) | ("filter-audio", TrackKind::Audio) => {
                    let name = filter_name(a, &self.effects);
                    match find_effect_by_name(&name).filter(|d| !d.intrinsic) {
                        Some(d) => {
                            let has_flag = crate::reference::carried_flag(d.id).is_some_and(|flag| {
                                children(a, "param").any(|p| {
                                    p.attribute("key").or(p.attribute("name")) == Some(flag)
                                        && matches!(p.attribute("value").map(str::trim), Some("1" | "true"))
                                })
                            });
                            let mut inst = crate::reference::as_read(d, has_flag);
                            inst.enabled = flag(a, "enabled").unwrap_or(true);
                            for p in children(a, "param") {
                                let (Some(k), Some(v)) = (p.attribute("key").or(p.attribute("name")), p.attribute("value")) else { continue };
                                if let Some(pd) = d.param(k).or_else(|| d.params.iter().find(|x| x.label.eq_ignore_ascii_case(k)))
                                    && let Some(value) = filter_value(pd, v)
                                {
                                    inst.params.insert(pd.id.to_string(), Param::new(value));
                                }
                            }
                            ti.effects.push(inst);
                        }
                        None if !defer_diagnostics => self.report.warn(format!("effect \"{name}\" is not supported and was skipped")),
                        None => {}
                    }
                }
                _ => {}
            }
        }
        if kind == TrackKind::Video {
            ti.scale_to_frame = conform;
        }
    }

    /// A parameter from an adjustment attribute plus optional `<param name><keyframeAnimation>`.
    fn kparam(&mut self, a: Node, name: &str, kt: &dyn Fn(Tick) -> Tick, mut map: impl FnMut(&str) -> ParamValue) -> Option<Param> {
        let attr = a.attribute(name);
        let pnode = children(a, "param").find(|p| p.attribute("name") == Some(name));
        let mut p = Param::new(map(attr.or(pnode.and_then(|p| p.attribute("value")))?));
        if let Some(anim) = pnode.and_then(|p| child(p, "keyframeAnimation")) {
            for k in children(anim, "keyframe") {
                let (Some(t), Some(v)) = (attr_time(k, "time"), k.attribute("value")) else { continue };
                let mut kf = Keyframe::new(kt(t), map(v));
                if k.attribute("interp") == Some("hold") {
                    kf.interp = filmcraft_project::Interpolation::Hold;
                }
                p.keyframes.push(kf);
            }
            p.keyframes.sort_by_key(|k| k.time);
            if let Some(k) = p.keyframes.first() {
                p.value = k.value.clone();
            }
        }
        Some(p)
    }
}

/// A filter parameter's value read with the type the effect catalog gives it, or `None` when the
/// attribute is not a value of that type (or the type is not written to FCPXML), so the catalog
/// default stays (craft-libs 38b2bd153). `NaN` and infinities are refused: a saved project writes
/// them as `null` and cannot read them back.
fn filter_value(pd: &ParamDef, raw: &str) -> Option<ParamValue> {
    let v = raw.trim();
    match &pd.default {
        ParamValue::Float(_) => finite(v).map(ParamValue::Float),
        ParamValue::Choice(_) => {
            let i = v.parse::<u32>().ok()?;
            // an index past the control's options is none of its choices
            let known = match pd.kind {
                ParamKind::Choice(options) => usize::try_from(i).is_ok_and(|i| i < options.len()),
                _ => true,
            };
            known.then_some(ParamValue::Choice(i))
        }
        ParamValue::Bool(_) if v == "1" || v.eq_ignore_ascii_case("true") => Some(ParamValue::Bool(true)),
        ParamValue::Bool(_) if v == "0" || v.eq_ignore_ascii_case("false") => Some(ParamValue::Bool(false)),
        ParamValue::Text(_) => Some(ParamValue::Text(raw.to_owned())),
        ParamValue::Color(_) => {
            let mut fields = v.split_whitespace();
            let mut rgba = [0.0; 4];
            for channel in &mut rgba {
                *channel = fields.next()?.parse::<f32>().ok().filter(|x| (0.0..=1.0).contains(x))?;
            }
            fields.next().is_none().then_some(ParamValue::Color(rgba))
        }
        _ => None,
    }
}

fn filter_name(element: Node, effects: &HashMap<String, String>) -> String {
    element.attribute("ref").and_then(|r| effects.get(r).cloned()).or_else(|| element.attribute("name").map(str::to_string)).unwrap_or_default()
}

/// The unsupported-effect warnings of a deferred audio clip, reported once its sound is placed:
/// only the element is kept while it waits, not a list of warnings.
fn report_audio_adjustments(element: Node, effects: &HashMap<String, String>, report: &mut Report) {
    for filter in children(element, "filter-audio") {
        let name = filter_name(filter, effects);
        if find_effect_by_name(&name).filter(|d| !d.intrinsic).is_none() {
            report.warn(format!("effect \"{name}\" is not supported and was skipped"));
        }
    }
}

/// Two numbers ("x y", or one for both), each read by `read`: [`finite`], where `NaN` and
/// infinities are no numbers (a point's `NaN` would say "auto"), or [`number`].
fn pair(v: &str, read: fn(&str) -> Option<f64>) -> (f64, f64) {
    let mut it = v.split_whitespace().filter_map(read);
    let x = it.next().unwrap_or(0.0);
    (x, it.next().unwrap_or(x))
}

/// A level in dB ("-6dB"); text that is no number reads as 0 dB, `NaN` or an infinity as `NaN`
/// ([`number`]).
fn parse_db(v: &str) -> f64 {
    let s = v.trim();
    let s = s.strip_suffix("dB").or_else(|| s.strip_suffix("db")).unwrap_or(s);
    number(s).unwrap_or(0.0)
}

/// Whether a retimed element's sound keeps its pitch: `timeMap`'s `preservesPitch` (1 when absent,
/// as the FCPXML DTD declares it).
fn preserves_pitch(el: Node) -> bool {
    child(el, "timeMap").is_some_and(|tm| tm.attribute("preservesPitch").is_none_or(|v| v.trim() != "0"))
}

/// (speed, reverse, freeze, source time at the element's local start) from a `timeMap`, or `None`
/// when its first and last points share a time, so it gives no speed (craft-libs d5d4481f4).
fn time_map(el: Node, local_start: Tick) -> Option<(f64, bool, bool, Tick)> {
    let Some(tm) = child(el, "timeMap") else { return Some((1.0, false, false, local_start)) };
    let pts: Vec<(Tick, Tick)> = children(tm, "timept").filter_map(|p| Some((attr_time(p, "time")?, attr_time(p, "value")?))).collect();
    let (Some(&(t0, v0)), Some(&(t1, v1))) = (pts.first(), pts.last()) else { return Some((1.0, false, false, local_start)) };
    if pts.len() < 2 {
        return Some((1.0, false, false, v0));
    }
    let dt = (t1 - t0).0 as f64;
    let dv = (v1 - v0).0 as f64;
    let at_start = |s: f64| v0 + Tick(((local_start - t0).0 as f64 * s).round() as i64);
    if dv == 0.0 {
        return Some((1.0, false, true, v0));
    }
    let s = (dv / dt * 1_000_000.0).round() / 1_000_000.0;
    // No time between the ends gives an infinite speed, which a saved project writes as `null`
    // and cannot read back.
    if !s.is_finite() {
        return None;
    }
    // Too slow to tell from zero at the precision kept: a freeze, like values that do not change.
    if s == 0.0 {
        return Some((1.0, false, true, v0));
    }
    if s < 0.0 {
        // Reverse: source runs from v0 down; our source_in is the lowest source time used.
        let speed = -s;
        let hi = at_start(s);
        let len = (t1 - local_start).max(Tick::ZERO);
        return Some((speed, true, false, hi - scaled(len, speed)));
    }
    Some((s, false, false, at_start(s)))
}

// ---------------------------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------------------------

struct Res {
    id: String,
}

struct Exp<'a, 'r> {
    p: &'a Project,
    report: &'r mut Report,
    formats: Vec<(String, FrameRate, u32, u32)>,
    assets: HashMap<ItemId, Res>,
    medias: HashMap<ItemId, Res>,
    effects: HashMap<String, Res>,
    next: usize,
    /// Resource XML fragments, written before the library.
    res_out: Vec<String>,
    building: Vec<ItemId>,
}

pub(crate) fn export(p: &Project, seq_id: ItemId, opts: &ExportOptions, report: &mut Report) -> Result<String> {
    crate::warn_marker_metadata_loss(p, seq_id, report);
    crate::reference::warn_flag_loss(p, seq_id, true, report);
    let seq = p.sequence(seq_id).ok_or(Error::NoSequence(seq_id))?;
    let mut x = Exp {
        p,
        report,
        formats: Vec::new(),
        assets: HashMap::new(),
        medias: HashMap::new(),
        effects: HashMap::new(),
        next: 1,
        res_out: Vec::new(),
        building: Vec::new(),
    };
    let fmt = x.format(seq.settings.frame_rate, seq.settings.width, seq.settings.height);
    let name = opts.name.clone().unwrap_or_else(|| p.item(seq_id).map(|i| i.name.clone()).unwrap_or_default());
    let body = x.sequence_xml(seq_id, &fmt, 4);
    let mut out =
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE fcpxml>\n<fcpxml version=\"{}\">\n  <resources>\n", opts.fcpxml_version.as_str());
    for r in &x.res_out {
        out.push_str(r);
    }
    out.push_str("  </resources>\n");
    out.push_str(&format!("  <library>\n    <event name=\"{}\">\n", crate::xml::escape_attr(&p.name)));
    out.push_str(&format!("      <project name=\"{}\">\n", crate::xml::escape_attr(&name)));
    out.push_str(&body);
    out.push_str("      </project>\n    </event>\n  </library>\n</fcpxml>\n");
    Ok(out)
}

/// One storyline element being written.
struct El {
    start: Tick,
    end: Tick,
    /// Local time of the element at its start.
    local: Tick,
    xml_open: String,
    children: Vec<String>,
    close: String,
}

impl Exp<'_, '_> {
    fn rid(&mut self) -> String {
        let r = format!("r{}", self.next);
        self.next += 1;
        r
    }

    fn format(&mut self, rate: FrameRate, w: u32, h: u32) -> String {
        if let Some(f) = self.formats.iter().find(|f| f.1 == rate && f.2 == w && f.3 == h) {
            return f.0.clone();
        }
        let id = self.rid();
        self.res_out.push(format!(
            "    <format id=\"{id}\" name=\"FFVideoFormat{h}p{}\" frameDuration=\"{}/{}s\" width=\"{w}\" height=\"{h}\"/>\n",
            rate.label().replace('.', ""),
            rate.den,
            rate.num
        ));
        self.formats.push((id.clone(), rate, w, h));
        id
    }

    fn asset(&mut self, item: ItemId, rate: FrameRate) -> String {
        if let Some(r) = self.assets.get(&item) {
            return r.id.clone();
        }
        let Some(m) = item_media(self.p, item) else {
            self.report.warn("clip without media skipped");
            return String::new();
        };
        let name = self.p.item(item).map(|i| i.name.clone()).unwrap_or_default();
        let fmt = m.info.video.as_ref().map(|v| self.format(m.interpret.frame_rate.unwrap_or(v.frame_rate), v.width, v.height));
        let id = self.rid();
        let mrate = m.info.video.as_ref().map(|v| v.frame_rate).unwrap_or(rate);
        let start = m.info.start_timecode.map(|f| mrate.tick_of(f)).unwrap_or(Tick::ZERO);
        let mut a = format!(
            "    <asset id=\"{id}\" name=\"{}\" start=\"{}\" duration=\"{}\" hasVideo=\"{}\" hasAudio=\"{}\"",
            crate::xml::escape_attr(&name),
            fmt_time(start, mrate),
            fmt_time(m.info.duration, mrate),
            m.info.video.is_some() as u8,
            m.info.has_audio() as u8
        );
        if let Some(f) = fmt {
            a.push_str(&format!(" format=\"{f}\""));
        }
        if let Some(au) = m.info.audio() {
            a.push_str(&format!(" audioSources=\"1\" audioChannels=\"{}\" audioRate=\"{}\"", au.channels, au.sample_rate));
        }
        let path = item_path(self.p, item).unwrap_or("");
        let src = if crate::common::is_absolute(path) { path_to_file_url(path, false) } else { path.to_string() };
        a.push_str(&format!(">\n      <media-rep kind=\"original-media\" src=\"{}\"/>\n    </asset>\n", crate::xml::escape_attr(&src)));
        self.res_out.push(a);
        self.assets.insert(item, Res { id: id.clone() });
        let _ = file_name;
        id
    }

    fn media(&mut self, item: ItemId) -> String {
        if let Some(r) = self.medias.get(&item) {
            return r.id.clone();
        }
        let Some(s) = self.p.sequence(item) else {
            self.report.warn("missing nested sequence skipped");
            return String::new();
        };
        let fmt = self.format(s.settings.frame_rate, s.settings.width, s.settings.height);
        let id = self.rid();
        self.medias.insert(item, Res { id: id.clone() });
        self.building.push(item);
        let body = self.sequence_xml(item, &fmt, 3);
        self.building.pop();
        let name = self.p.item(item).map(|i| i.name.clone()).unwrap_or_default();
        self.res_out.push(format!("    <media id=\"{id}\" name=\"{}\">\n{body}    </media>\n", crate::xml::escape_attr(&name)));
        id
    }

    fn effect(&mut self, name: &str, id_hint: &str) -> String {
        if let Some(r) = self.effects.get(name) {
            return r.id.clone();
        }
        let id = self.rid();
        self.res_out.push(format!(
            "    <effect id=\"{id}\" name=\"{}\" uid=\"filmcraft.{}\"/>\n",
            crate::xml::escape_attr(name),
            crate::xml::escape_attr(id_hint)
        ));
        self.effects.insert(name.to_string(), Res { id: id.clone() });
        id
    }

    fn sequence_xml(&mut self, seq_id: ItemId, fmt: &str, indent: usize) -> String {
        let Some(seq) = self.p.sequence(seq_id) else { return String::new() };
        let rate = seq.settings.frame_rate;
        let df = seq.settings.drop_frame && rate.supports_drop_frame();
        let tc0 = rate.tick_of(seq.start_timecode);
        let pad = "  ".repeat(indent);
        let mut o = format!(
            "{pad}<sequence format=\"{fmt}\" duration=\"{}\" tcStart=\"{}\" tcFormat=\"{}\" audioLayout=\"stereo\" audioRate=\"{}\">\n{pad}  <spine>\n",
            fmt_time(seq.duration(), rate),
            fmt_time(tc0, rate),
            if df { "DF" } else { "NDF" },
            audio_rate_str(seq.settings.sample_rate)
        );
        // Which audio items merge into video clips (same index track, linked, identical timing).
        let mut merged: HashMap<filmcraft_project::ClipId, filmcraft_project::ClipId> = HashMap::new();
        for (vi, vt) in seq.video_tracks.iter().enumerate() {
            let Some(at) = seq.audio_tracks.get(vi) else { continue };
            for v in &vt.items {
                if let Some(a) = at.items.iter().find(|a| {
                    a.link.is_some()
                        && a.link == v.link
                        && a.item == v.item
                        && a.start == v.start
                        && a.duration == v.duration
                        && a.source_in == v.source_in
                        && a.speed == v.speed
                        && a.reverse == v.reverse
                        && a.frame_hold == v.frame_hold
                        && a.enabled == v.enabled
                }) {
                    merged.insert(v.id, a.id);
                }
            }
        }
        let merged_audio: std::collections::HashSet<_> = merged.values().copied().collect();
        if seq.all_tracks().skip(1).any(|t| !t.transitions.is_empty()) {
            self.report.warn("FCPXML export keeps transitions on V1 only; transitions on other tracks were dropped");
        }
        // Primary storyline from V1 (gaps fill holes, plus a trailing gap covering connected clips).
        let v1 = seq.video_tracks.first();
        let mut els: Vec<El> = Vec::new();
        let mut trans_after: Vec<(usize, String)> = Vec::new();
        let mut t = Tick::ZERO;
        let push_gap = |els: &mut Vec<El>, a: Tick, b: Tick| {
            els.push(El {
                start: a,
                end: b,
                local: tc0 + a,
                xml_open: format!(
                    "<gap name=\"Gap\" offset=\"{}\" start=\"{}\" duration=\"{}\"",
                    fmt_time(tc0 + a, rate),
                    fmt_time(tc0 + a, rate),
                    fmt_time(b - a, rate)
                ),
                children: vec![],
                close: "gap".into(),
            })
        };
        if let Some(v1) = v1 {
            for it in &v1.items {
                if it.start > t {
                    push_gap(&mut els, t, it.start);
                }
                for tr in v1.transitions.iter().filter(|tr| tr.to == Some(it.id)) {
                    trans_after.push((els.len(), self.transition_xml(tr, tc0, rate)));
                }
                let audio = merged.get(&it.id).and_then(|a| seq.audio_tracks[0].item(*a));
                let el = self.clip_el(it, audio, TrackKind::Video, tc0 + it.start, None, seq, true);
                els.push(el);
                for tr in v1.transitions.iter().filter(|tr| tr.from == Some(it.id) && tr.to.is_none()) {
                    trans_after.push((els.len(), self.transition_xml(tr, tc0, rate)));
                }
                t = it.end();
            }
        }
        let last_start = seq.all_tracks().skip(1).flat_map(|tr| tr.items.iter().map(|i| i.start)).chain(seq.markers.iter().map(|m| m.start)).max();
        if let Some(ls) = last_start
            && ls >= t
        {
            let end = seq.duration().max(ls + rate.frame_duration());
            push_gap(&mut els, t, end);
        }
        // Connected clips.
        for (kind, tracks) in [(TrackKind::Video, &seq.video_tracks), (TrackKind::Audio, &seq.audio_tracks)] {
            for (ti, track) in tracks.iter().enumerate() {
                if kind == TrackKind::Video && ti == 0 {
                    continue;
                }
                let lane = if kind == TrackKind::Video { ti as i32 } else { -(ti as i32 + 1) };
                for it in &track.items {
                    if merged_audio.contains(&it.id) {
                        continue;
                    }
                    let Some(pi) = els.iter().position(|e| e.start <= it.start && it.start < e.end) else {
                        self.report.warn("a connected clip could not be attached and was dropped");
                        continue;
                    };
                    let local = els[pi].local + (it.start - els[pi].start);
                    let audio =
                        if kind == TrackKind::Video { merged.get(&it.id).and_then(|a| seq.audio_tracks.get(ti).and_then(|t| t.item(*a))) } else { None };
                    let el = self.clip_el(it, audio, kind, local, Some(lane), seq, false);
                    let s = self.render_el(&el, 0);
                    els[pi].children.push(s);
                }
            }
        }
        // Sequence markers on the covering primary element.
        for m in &seq.markers {
            match els.iter().position(|e| e.start <= m.start && m.start < e.end) {
                Some(pi) => {
                    let local = els[pi].local + (m.start - els[pi].start);
                    let s = marker_xml(m, local, rate);
                    els[pi].children.push(s);
                }
                None => self.report.warn("a sequence marker past the end of the timeline was dropped"),
            }
        }
        let inner = format!("{pad}    ");
        let mut ti = 0;
        for (i, e) in els.iter().enumerate() {
            while ti < trans_after.len() && trans_after[ti].0 == i {
                o.push_str(&format!("{inner}{}\n", trans_after[ti].1));
                ti += 1;
            }
            o.push_str(&self.render_el(e, indent + 2));
        }
        while ti < trans_after.len() {
            o.push_str(&format!("{inner}{}\n", trans_after[ti].1));
            ti += 1;
        }
        o.push_str(&format!("{pad}  </spine>\n{pad}</sequence>\n"));
        o
    }

    fn render_el(&self, e: &El, indent: usize) -> String {
        let pad = "  ".repeat(indent);
        if e.children.is_empty() {
            return format!("{pad}{}/>\n", e.xml_open);
        }
        let mut s = format!("{pad}{}>\n", e.xml_open);
        for c in &e.children {
            for line in c.lines() {
                s.push_str(&format!("{pad}  {line}\n"));
            }
        }
        s.push_str(&format!("{pad}</{}>\n", e.close));
        s
    }

    fn transition_xml(&mut self, tr: &Transition, tc0: Tick, rate: FrameRate) -> String {
        let name = transition_name(&tr.effect);
        let r = self.effect(&name, &tr.effect.effect);
        format!(
            "<transition name=\"{n}\" offset=\"{}\" duration=\"{}\"><filter-video ref=\"{r}\" name=\"{n}\"/></transition>",
            fmt_time(tc0 + tr.start, rate),
            fmt_time(tr.duration, rate),
            n = crate::xml::escape_attr(&name)
        )
    }

    /// A `filter-video` / `filter-audio` reference for effect `e` with its values: every Float, and
    /// the Choice, Bool, Text and Color values the catalog declares with that type, so values an
    /// application keeps outside the catalog stay out of the file (craft-libs 38b2bd153). Color
    /// channels are clamped to 0..1, the range the importer accepts, so a tint a little out of it
    /// still reads back (craft-libs a0405b1ed).
    fn filter_xml(&mut self, e: &EffectInstance, kind: TrackKind) -> String {
        // the reference's directions, which an instance saved before FilmCraft took them doesn't have
        let written = crate::reference::as_written(e);
        let e: &EffectInstance = &written;
        let def = e.def();
        let name = def.map_or(e.effect.as_str(), |d| d.name);
        let r = self.effect(name, &e.effect);
        let tag = if kind == TrackKind::Video { "filter-video" } else { "filter-audio" };
        let mut s = format!("<{tag} ref=\"{r}\" name=\"{}\"", crate::xml::escape_attr(name));
        if !e.enabled {
            s.push_str(" enabled=\"0\"");
        }
        let mut has_params = false;
        for (key, p) in &e.params {
            let declared = def.and_then(|d| d.param(key)).map(|pd| &pd.default);
            let value = match (&p.value, declared) {
                (ParamValue::Float(v), _) => num(*v),
                (ParamValue::Choice(i), Some(ParamValue::Choice(_))) => i.to_string(),
                (ParamValue::Bool(b), Some(ParamValue::Bool(_))) => u8::from(*b).to_string(),
                (ParamValue::Bool(b), None) if crate::reference::carried_flag(&e.effect) == Some(key.as_str()) => u8::from(*b).to_string(),
                (ParamValue::Text(t), Some(ParamValue::Text(_))) => crate::xml::escape_attr(t),
                (ParamValue::Color(c), Some(ParamValue::Color(_))) => {
                    let [red, green, blue, alpha] = c.map(|x| x.clamp(0.0, 1.0));
                    format!("{red} {green} {blue} {alpha}")
                }
                _ => continue,
            };
            if !has_params {
                s.push_str(">\n");
                has_params = true;
            }
            let key = crate::xml::escape_attr(key);
            s.push_str(&format!("  <param name=\"{key}\" key=\"{key}\" value=\"{value}\"/>\n"));
        }
        if has_params {
            s.push_str(&format!("</{tag}>"));
        } else {
            s.push_str("/>");
        }
        self.report.info(format!("effect \"{name}\" written as an FCPXML filter reference (FilmCraft-specific)"));
        s
    }

    /// A clip element at `offset` (in its parent's local time).
    #[allow(clippy::too_many_arguments)]
    fn clip_el(&mut self, it: &TrackItem, audio: Option<&TrackItem>, kind: TrackKind, offset: Tick, lane: Option<i32>, seq: &Sequence, primary: bool) -> El {
        let rate = seq.settings.frame_rate;
        let base = base_item(self.p, it.item);
        let is_seq = matches!(self.p.item(base).map(|i| &i.kind), Some(ItemKind::Sequence(_)));
        let generator = generator_of(self.p, base).cloned();
        let lane_attr = lane.map(|l| format!(" lane=\"{l}\"")).unwrap_or_default();
        let name = crate::xml::escape_attr(&it.name);
        if let Some(g) = generator {
            self.report.warn(format!("generator \"{}\" is not supported in FCPXML; written as a gap", g.label()));
            return El {
                start: it.start,
                end: it.end(),
                local: offset,
                xml_open: format!(
                    "<gap name=\"{name}\"{lane_attr} offset=\"{}\" start=\"{}\" duration=\"{}\"",
                    fmt_time(offset, rate),
                    fmt_time(offset, rate),
                    fmt_time(it.duration, rate)
                ),
                children: vec![],
                close: "gap".into(),
            };
        }
        // Local timeline of the element: origin + source time (retimed clips use a timeMap).
        let (tag, r, origin) = if is_seq {
            let r = if self.building.contains(&base) {
                self.report.warn("recursive nested sequence");
                String::new()
            } else {
                self.media(base)
            };
            let origin = self.p.sequence(base).map(|s| s.settings.frame_rate.tick_of(s.start_timecode)).unwrap_or(Tick::ZERO);
            ("ref-clip", r, origin)
        } else {
            let r = match crate::common::uncarried_clip(self.p, it, rate) {
                Some(clip) => {
                    self.report.warn(format!("{clip} is not supported in FCPXML: it is written as a clip without media and is not read back on import"));
                    String::new()
                }
                None => self.asset(base, rate),
            };
            let m = item_media(self.p, base);
            let mrate = m.and_then(|m| m.info.video.as_ref().map(|v| v.frame_rate)).unwrap_or(rate);
            let st = m.and_then(|m| m.info.start_timecode).map(|f| mrate.tick_of(f)).unwrap_or(Tick::ZERO);
            ("asset-clip", r, st)
        };
        let retimed = it.speed != 1.0 || it.reverse || it.frame_hold.is_some();
        let local = origin + it.source_in;
        // A nested sequence has sound when it holds any, merged with this picture or not.
        let has_audio = item_media(self.p, base).is_some_and(|m| m.info.has_audio()) || has_sound(self.p, base);
        let has_video = item_media(self.p, base).is_none_or(|m| m.info.video.is_some());
        let src_enable = match (kind, audio.is_some()) {
            (TrackKind::Video, true) => "",
            (TrackKind::Video, false) if has_audio => " srcEnable=\"video\"",
            (TrackKind::Audio, _) if has_video => " srcEnable=\"audio\"",
            _ => "",
        };
        let enabled = if it.enabled { "" } else { " enabled=\"0\"" };
        let mut children = Vec::new();
        if retimed {
            let v0 = origin + it.frame_hold.unwrap_or(it.source_in);
            let (a, b) = if let Some(h) = it.frame_hold {
                (origin + h, origin + h)
            } else if it.reverse {
                (v0 + scaled(it.duration, it.speed), v0)
            } else {
                (v0, v0 + scaled(it.duration, it.speed))
            };
            // the sound keeps its pitch or plays varispeed (the DTD's default is to keep it)
            let pitch = if it.frame_hold.is_some() {
                ""
            } else if it.maintain_pitch {
                " preservesPitch=\"1\""
            } else {
                " preservesPitch=\"0\""
            };
            children.push(format!(
                "<timeMap{pitch}>\n  <timept time=\"{}\" value=\"{}\" interp=\"linear\"/>\n  <timept time=\"{}\" value=\"{}\" interp=\"linear\"/>\n</timeMap>",
                fmt_time(local, rate),
                fmt_time(a, rate),
                fmt_time(local + it.duration, rate),
                fmt_time(b, rate)
            ));
        }
        // keyframe media time -> element local time
        let to_local = |t: Tick| -> Tick {
            if it.speed == 0.0 || it.frame_hold.is_some() { local } else { local + Tick(((t - it.source_in).0 as f64 / it.speed).round() as i64) }
        };
        if kind == TrackKind::Video {
            // a clip without scale-to-frame keeps its native pixels; an absent element would mean `fit`
            if !it.scale_to_frame {
                children.push("<adjust-conform type=\"none\"/>".into());
            }
            self.transform(it, seq, &to_local, &mut children);
        }
        if let Some(a) = audio.or((kind == TrackKind::Audio).then_some(it)) {
            if param_modified(a, "volume", "level") || a.gain_db != 0.0 {
                let g = a.gain_db;
                children.push(kparam_xml(
                    "adjust-volume",
                    "amount",
                    param(a, "volume", "level"),
                    rate,
                    &to_local,
                    |v| format!("{}dB", num(v.as_f64().unwrap_or(0.0) + g)),
                    "0dB",
                ));
            }
            if param_modified(a, "panner", "balance") || param_modified(a, "channel_volume", "left") || param_modified(a, "channel_volume", "right") {
                self.report.warn("pan and channel volume are not exported to FCPXML");
            }
        }
        // Linked audio written in the same element has no element of its own: its filters go here
        // too, or they were lost (craft-libs 38b2bd153).
        for (item, track) in std::iter::once((it, kind)).chain(audio.map(|a| (a, TrackKind::Audio))) {
            for e in standard_effects(item) {
                children.push(self.filter_xml(e, track));
            }
        }
        if !primary || kind == TrackKind::Audio {
            for m in &it.markers {
                children.push(marker_xml(m, to_local(m.start), rate));
            }
        } else if !it.markers.is_empty() {
            self.report.info("clip markers on V1 are written as primary-storyline markers and import as sequence markers");
            for m in &it.markers {
                children.push(marker_xml(m, to_local(m.start), rate));
            }
        }
        El {
            start: it.start,
            end: it.end(),
            local,
            xml_open: format!(
                "<{tag} ref=\"{r}\"{lane_attr} name=\"{name}\" offset=\"{}\" start=\"{}\" duration=\"{}\"{src_enable}{enabled}",
                fmt_time(offset, rate),
                fmt_time(local, rate),
                fmt_time(it.duration, rate)
            ),
            children,
            close: tag.into(),
        }
    }

    fn transform(&mut self, it: &TrackItem, seq: &Sequence, to_local: &dyn Fn(Tick) -> Tick, out: &mut Vec<String>) {
        let rate = seq.settings.frame_rate;
        let (fw, fh) = (seq.settings.width as f64, seq.settings.height as f64);
        let pos = |v: &ParamValue| {
            let p = v.as_vec2().unwrap_or(Vec2::new(f64::NAN, f64::NAN));
            let x = if p.x.is_nan() { 0.0 } else { (p.x - fw / 2.0) / fh * 100.0 };
            let y = if p.y.is_nan() { 0.0 } else { -(p.y - fh / 2.0) / fh * 100.0 };
            format!("{} {}", num(x), num(y))
        };
        let changed = ["position", "scale", "rotation", "anchor"].iter().any(|p| param_modified(it, "motion", p));
        if changed {
            if param_modified(it, "motion", "scale_width") || param(it, "motion", "uniform_scale").and_then(|p| p.value.as_bool()) == Some(false) {
                self.report.warn("non-uniform scale is not exported to FCPXML");
            }
            let mut attrs = Vec::new();
            let mut params = Vec::new();
            for (id, attr, f) in [
                ("position", "position", &pos as &dyn Fn(&ParamValue) -> String),
                ("scale", "scale", &|v: &ParamValue| {
                    let s = v.as_f64().unwrap_or(100.0) / 100.0;
                    format!("{} {}", num(s), num(s))
                }),
                ("rotation", "rotation", &|v: &ParamValue| num(-v.as_f64().unwrap_or(0.0))),
                ("anchor", "anchor", &pos),
            ] {
                let Some(p) = param(it, "motion", id) else { continue };
                if !param_modified(it, "motion", id) {
                    continue;
                }
                attrs.push(format!(" {attr}=\"{}\"", f(&p.value)));
                if p.is_animated() {
                    let mut s = format!("  <param name=\"{attr}\">\n    <keyframeAnimation>\n");
                    for k in &p.keyframes {
                        let interp = if k.interp == filmcraft_project::Interpolation::Hold { " interp=\"hold\"" } else { "" };
                        s.push_str(&format!("      <keyframe time=\"{}\" value=\"{}\"{interp}/>\n", fmt_time(to_local(k.time), rate), f(&k.value)));
                    }
                    s.push_str("    </keyframeAnimation>\n  </param>");
                    params.push(s);
                }
            }
            out.push(wrap("adjust-transform", &attrs.concat(), &params));
        }
        if param_modified(it, "opacity", "opacity") {
            out.push(kparam_xml("adjust-blend", "amount", param(it, "opacity", "opacity"), rate, to_local, |v| num(v.as_f64().unwrap_or(100.0) / 100.0), "1"));
        }
        if param(it, "opacity", "blend").and_then(|p| p.value.as_f64()).is_some_and(|b| b != 0.0) {
            self.report.warn("blend modes are not exported to FCPXML");
        }
        let _ = (db_to_gain(0.0), gain_to_db(1.0));
    }
}

fn wrap(tag: &str, attrs: &str, params: &[String]) -> String {
    if params.is_empty() { format!("<{tag}{attrs}/>") } else { format!("<{tag}{attrs}>\n{}\n</{tag}>", params.join("\n")) }
}

fn kparam_xml(
    tag: &str,
    name: &str,
    p: Option<&Param>,
    rate: FrameRate,
    to_local: &dyn Fn(Tick) -> Tick,
    f: impl Fn(&ParamValue) -> String,
    default: &str,
) -> String {
    let Some(p) = p else { return format!("<{tag} {name}=\"{default}\"/>") };
    let attrs = format!(" {name}=\"{}\"", f(&p.value));
    let mut params = Vec::new();
    if p.is_animated() {
        let mut s = format!("  <param name=\"{name}\">\n    <keyframeAnimation>\n");
        for k in &p.keyframes {
            let interp = if k.interp == filmcraft_project::Interpolation::Hold { " interp=\"hold\"" } else { "" };
            s.push_str(&format!("      <keyframe time=\"{}\" value=\"{}\"{interp}/>\n", fmt_time(to_local(k.time), rate), f(&k.value)));
        }
        s.push_str("    </keyframeAnimation>\n  </param>");
        params.push(s);
    }
    wrap(tag, &attrs, &params)
}

fn marker_xml(m: &Marker, local: Tick, rate: FrameRate) -> String {
    let tag = if m.kind == MarkerKind::Chapter { "chapter-marker" } else { "marker" };
    let dur = if m.duration > Tick::ZERO { m.duration } else { rate.frame_duration() };
    let note = if m.comment.is_empty() { String::new() } else { format!(" note=\"{}\"", crate::xml::escape_attr(&m.comment)) };
    format!("<{tag} start=\"{}\" duration=\"{}\" value=\"{}\"{note}/>", fmt_time(local, rate), fmt_time(dur, rate), crate::xml::escape_attr(&m.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A parent with a picture, two ordinary sounds (the second pushed to A2 by the first) and a
    /// deferred sound met before them, whose nested sequence now has sound.
    fn replay_fixture<'a, 'r>(opts: &'a ImportOptions, report: &'r mut Report) -> (Imp<'a, 'a, 'r>, ItemId, Vec<PendingAudio<'a, 'a>>) {
        let mut imp = Imp {
            b: Builder::new("Budget fixture"),
            opts,
            report,
            formats: HashMap::new(),
            asset_nodes: HashMap::new(),
            assets: HashMap::new(),
            media_nodes: HashMap::new(),
            media_items: HashMap::new(),
            media_active: HashSet::new(),
            pending_audio: HashMap::new(),
            audio_replay: HashMap::new(),
            depth_hits: 0,
            media_truncated_at: HashMap::new(),
            reimports_left: MAX_REIMPORTS,
            cache_edges_left: crate::common::MAX_CACHE_EDGES,
            effects: HashMap::new(),
            depth: 0,
        };
        let settings = settings_for(FrameRate::default(), 1920, 1080, false);
        let leaf = imp.b.reserve_sequence("Leaf", settings.clone(), None);
        let child = imp.b.reserve_sequence("Child", settings.clone(), None);
        let mut child_seq = empty_sequence(settings.clone());
        let sound = imp.b.clip(leaf, TrackKind::Audio, "Child sound", Tick(0), Tick(20), Tick(0));
        assert_eq!(imp.b.place(&mut child_seq, TrackKind::Audio, 0, sound), Some(0));
        imp.b.put_sequence(child, child_seq);
        let parent = imp.b.reserve_sequence("Parent", settings.clone(), None);
        let mut seq = empty_sequence(settings);
        let deferred = imp.b.clip(child, TrackKind::Audio, "Deferred", Tick(0), Tick(5), Tick(0));
        let mut video = imp.b.clip(child, TrackKind::Video, "Deferred video", Tick(0), Tick(5), Tick(0));
        // Explicit coordinates make full-value equality meaningful (automatic points are NaN).
        for name in ["position", "anchor"] {
            video.effect_mut("motion").unwrap().param_mut(name).unwrap().value = ParamValue::Vec2(Vec2::new(960.0, 540.0));
        }
        let video_id = video.id;
        assert_eq!(imp.b.place(&mut seq, TrackKind::Video, 0, video), Some(0));
        let ordinary0 = imp.b.clip(leaf, TrackKind::Audio, "Ordinary 0", Tick(0), Tick(10), Tick(0));
        let ordinary1 = imp.b.clip(leaf, TrackKind::Audio, "Ordinary 1", Tick(9), Tick(3), Tick(0));
        let state = AudioReplay { order: vec![(deferred.id, 0), (ordinary0.id, 0), (ordinary1.id, 0)], ..AudioReplay::default() };
        assert_eq!(imp.b.place(&mut seq, TrackKind::Audio, 0, ordinary0), Some(0));
        assert_eq!(imp.b.place(&mut seq, TrackKind::Audio, 0, ordinary1), Some(1));
        seq.start_timecode = 7;
        seq.audio_tracks[0].name = "Original A1".into();
        seq.audio_tracks[0].locked = true;
        seq.audio_tracks[0].enabled = false;
        imp.b.put_sequence(parent, seq);
        imp.audio_replay.insert(parent, state);
        let pending = vec![PendingAudio { parent, child, audio: deferred, video: Some(video_id), diagnostics: None }];
        (imp, parent, pending)
    }

    type Ledger = (Vec<(ClipId, usize)>, Vec<TrackItem>, HashMap<ClipId, (ClipId, Option<u64>)>, Option<HashMap<ClipId, (usize, usize)>>, usize);

    fn ledger(state: &AudioReplay) -> Ledger {
        (state.order.clone(), state.unplaced.clone(), state.paired.clone(), state.video_index.clone(), state.diagnostics.len())
    }

    #[test]
    fn audio_replay_budget_refusal_preserves_parent_and_ledger() {
        let opts = ImportOptions::default();
        let mut report = Report::default();
        let (mut imp, parent, intents) = replay_fixture(&opts, &mut report);
        assert_eq!(intents.len(), 1);
        assert!(has_sound(&imp.b.p, intents[0].child));
        let original = imp.b.p.sequence(parent).unwrap().clone();
        assert_eq!(imp.b.p.sequence(parent), Some(&original), "the fixture supports full-value clone equality");
        let before = ledger(imp.audio_replay.get(&parent).unwrap());
        // Linear charging alone admits this run; indexed planning must also pay the final sort.
        imp.cache_edges_left = 54;
        let result = imp.replay_parent_audio(parent, intents);
        let parent_unchanged = imp.b.p.sequence(parent) == Some(&original);
        let ledger_unchanged = ledger(imp.audio_replay.get(&parent).unwrap()) == before;
        assert!(
            result.is_none() && parent_unchanged && ledger_unchanged,
            "audio replay budget refusal: result={result:?}, parent_unchanged={parent_unchanged}, ledger_unchanged={ledger_unchanged}",
        );

        let mut empty_report = Report::default();
        let (mut empty_imp, empty_parent, empty_intents) = replay_fixture(&opts, &mut empty_report);
        let pending_id = empty_intents[0].audio.id;
        for track in &mut empty_imp.b.p.sequence_mut(empty_parent).unwrap().audio_tracks {
            track.items.clear();
        }
        empty_imp.audio_replay.get_mut(&empty_parent).unwrap().order.retain(|p| p.0 == pending_id);
        assert!(!has_sound(&empty_imp.b.p, empty_parent));
        assert!(has_sound(&empty_imp.b.p, empty_intents[0].child));
        let original = empty_imp.b.p.sequence(empty_parent).unwrap().clone();
        let before = ledger(empty_imp.audio_replay.get(&empty_parent).unwrap());
        // Twelve units pay for the record but leave nothing for the ready child's first graph edge.
        empty_imp.cache_edges_left = 12;
        let result = empty_imp.replay_parent_audio(empty_parent, empty_intents);
        let parent_unchanged = empty_imp.b.p.sequence(empty_parent) == Some(&original);
        let ledger_unchanged = ledger(empty_imp.audio_replay.get(&empty_parent).unwrap()) == before;
        assert!(
            result.is_none() && parent_unchanged && ledger_unchanged,
            "empty parent audio replay budget refusal: result={result:?}, parent_unchanged={parent_unchanged}, ledger_unchanged={ledger_unchanged}",
        );
    }

    #[test]
    fn repeated_audio_children_share_one_reachability_walk_per_replay() {
        let opts = ImportOptions::default();
        let mut report = Report::default();
        let (mut imp, parent, initial) = replay_fixture(&opts, &mut report);
        let child = initial[0].child;
        let leaf = imp.b.p.sequence(child).unwrap().audio_tracks[0].items[0].item;
        for i in 0..1000 {
            let audio = imp.b.clip(leaf, TrackKind::Audio, "Child edge", Tick(i), Tick(1), Tick(0));
            imp.b.p.sequence_mut(child).unwrap().audio_tracks[0].items.push(audio);
        }
        for track in imp.b.p.sequence_mut(parent).unwrap().all_tracks_mut() {
            track.items.clear();
        }
        let mut state = AudioReplay::default();
        let mut intents = Vec::new();
        for i in 0..1100 {
            let audio = imp.b.clip(child, TrackKind::Audio, "Repeated child", Tick(i), Tick(1), Tick(0));
            state.order.push((audio.id, 0));
            intents.push(PendingAudio { parent, child, audio, video: None, diagnostics: None });
        }
        imp.audio_replay.insert(parent, state);
        // 1100 walks of the child's 1001 references would spend over a million edges.
        assert_eq!(imp.replay_parent_audio(parent, intents), Some(true), "one shared child must not spend the graph budget once per reference");
        let seq = imp.b.p.sequence(parent).unwrap();
        assert_eq!(seq.audio_tracks.iter().map(|t| t.items.len()).sum::<usize>(), 1100);
        assert!(imp.cache_edges_left > 0);
    }

    #[test]
    fn indexed_audio_plan_preserves_first_fit_boundaries_and_cap_recovery() {
        let intervals = [
            AudioInterval { id: ClipId(1), preferred: 254, start: Tick(0), end: Tick(5) },
            AudioInterval { id: ClipId(2), preferred: 254, start: Tick(0), end: Tick(10) },
            AudioInterval { id: ClipId(3), preferred: 254, start: Tick(9), end: Tick(12) },
            AudioInterval { id: ClipId(4), preferred: 255, start: Tick(11), end: Tick(13) },
        ];
        let mut work = crate::common::MAX_CACHE_EDGES;
        let plan = indexed_audio_plan(&intervals, &[], &mut work).unwrap();
        assert_eq!(plan, vec![(ClipId(1), Some(254)), (ClipId(2), Some(255)), (ClipId(3), Some(254)), (ClipId(4), Some(255))]);
        let intervals = [
            AudioInterval { id: ClipId(1), preferred: 0, start: Tick(0), end: Tick(10) },
            AudioInterval { id: ClipId(2), preferred: 0, start: Tick(10), end: Tick(20) },
            AudioInterval { id: ClipId(3), preferred: 0, start: Tick(3), end: Tick(4) },
            AudioInterval { id: ClipId(4), preferred: 0, start: Tick(-2), end: Tick(2) },
            AudioInterval { id: ClipId(5), preferred: 0, start: Tick(0), end: Tick(0) },
            AudioInterval { id: ClipId(6), preferred: 0, start: Tick(5), end: Tick(5) },
        ];
        let mut work = crate::common::MAX_CACHE_EDGES;
        let lanes: Vec<_> = indexed_audio_plan(&intervals, &[], &mut work).unwrap().into_iter().map(|p| p.1).collect();
        assert_eq!(lanes, vec![Some(0), Some(0), Some(1), Some(1), Some(0), Some(1)]);
        // A clip past the last track is planned as refused, never as a 257th track.
        let mut work = crate::common::MAX_CACHE_EDGES;
        let outside = [AudioInterval { id: ClipId(9), preferred: MAX_IMPORTED_TRACKS, start: Tick(0), end: Tick(1) }];
        assert_eq!(indexed_audio_plan(&outside, &[], &mut work), Some(vec![(ClipId(9), None)]));
        let mut none = 0;
        assert_eq!(indexed_audio_plan(&intervals, &[], &mut none), None, "an empty budget plans nothing");
    }

    #[test]
    fn indexed_audio_replay_preserves_items_pairs_and_track_metadata() {
        let opts = ImportOptions::default();
        let mut report = Report::default();
        let (mut imp, parent, intents) = replay_fixture(&opts, &mut report);
        let mut expected = intents[0].audio.clone();
        let original = imp.b.p.sequence(parent).unwrap().clone();
        assert!(imp.replay_parent_audio(parent, intents).is_some());
        let seq = imp.b.p.sequence(parent).unwrap();
        assert_eq!(seq.settings, original.settings);
        assert_eq!(seq.start_timecode, original.start_timecode);
        assert_eq!(seq.markers, original.markers);
        assert_eq!(seq.audio_tracks[0].id, original.audio_tracks[0].id);
        assert_eq!(seq.audio_tracks[0].name, "Original A1");
        assert!(seq.audio_tracks[0].locked);
        assert!(!seq.audio_tracks[0].enabled);
        assert_eq!(seq.video_tracks[0].id, original.video_tracks[0].id);
        assert_eq!(seq.video_tracks[0].transitions, original.video_tracks[0].transitions);
        assert_eq!(seq.audio_tracks[0].items.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), vec!["Deferred", "Ordinary 1"]);
        assert_eq!(seq.audio_tracks[1].items[0].name, "Ordinary 0");
        let actual = &seq.audio_tracks[0].items[0];
        expected.link = actual.link;
        assert_eq!(actual, &expected);
        assert!(actual.link.is_some());
        assert_eq!(actual.link, seq.video_tracks[0].items[0].link);
        assert!(imp.audio_replay.get(&parent).unwrap().unplaced.is_empty());
    }

    /// A time too large for a tick count, or with a numerator or denominator near the `i128`
    /// bounds, is not a time: each of these overflowed the arithmetic (a panic in debug builds,
    /// a wrapped time in release builds). A value that rounds near the bounds still reads.
    #[test]
    fn hostile_times_do_not_overflow() {
        let max = i128::MAX;
        let min = i128::MIN;
        for bad in [
            "40000000s".to_string(),
            format!("{}s", i64::MAX),
            format!("-{}s", i64::MAX),
            format!("{max}/1s"),
            format!("{min}/1s"),
            format!("1/{min}s"),
            format!("{}/1s", i64::MAX),
        ] {
            assert_eq!(parse_time(&bad), None, "{bad}");
        }
        // 2r beside a denominator near i128::MAX overflowed; this is 0.9988 ticks, which rounds to 1
        assert_eq!(parse_time(&format!("669000000000000000000000000/{max}s")), Some(Tick(1)));
        assert_eq!(parse_time(&format!("1/{max}s")), Some(Tick::ZERO));
        // the largest whole-second value that fits still reads
        let fits = i64::MAX / TICKS_PER_SECOND;
        assert_eq!(parse_time(&format!("{fits}s")), Some(Tick(fits * TICKS_PER_SECOND)));
        assert_eq!(parse_time(&format!("{}s", fits + 1)), None);
    }

    #[test]
    fn rational_times_are_exact() {
        let r = FrameRate::FPS_23_976;
        assert_eq!(parse_time("1001/24000s"), Some(r.frame_duration()));
        assert_eq!(parse_time("3600s"), Some(Tick(3600 * TICKS_PER_SECOND)));
        assert_eq!(parse_time("0s"), Some(Tick::ZERO));
        assert_eq!(fmt_time(r.tick_of(1), r), "1001/24000s");
        assert_eq!(fmt_time(r.tick_of(24000), r), "1001s");
        assert_eq!(fmt_time(FrameRate::FPS_25.tick_of(50), FrameRate::FPS_25), "2s");
        for rate in FrameRate::COMMON {
            for f in [0, 1, 7, 1799, 1800, 86_313, 1_000_003] {
                let t = rate.tick_of(f);
                assert_eq!(parse_time(&fmt_time(t, rate)), Some(t), "{rate} {f}");
            }
        }
        let odd = Tick(12_345);
        assert_eq!(parse_time(&fmt_time(odd, r)), Some(odd));
        assert_eq!(rate_from_frame_duration("1001/30000s"), Some(FrameRate::FPS_29_97));
        assert_eq!(rate_from_frame_duration("100/2500s"), Some(FrameRate::FPS_25));
        for bad in ["100/0s", "0/100s", "-100/2500s", "100/-2500s", "0s", "x"] {
            assert_eq!(rate_from_frame_duration(bad), None, "{bad}");
        }
    }

    /// A zero frame duration denominator gave the format a zero frame rate, and export then
    /// divided by zero (`fmt_time`) as soon as the sequence had a start timecode or a marker.
    #[test]
    fn zero_frame_duration_falls_back_to_the_default_rate() {
        for fd in ["100/0s", "0/100s", "-100/2500s"] {
            let xml = format!(
                r#"<?xml version="1.0"?><fcpxml version="1.10"><resources><format id="f1" frameDuration="{fd}" width="1920" height="1080"/>
<asset id="a1" name="c" start="0s" duration="10s" hasVideo="1" format="f1"><media-rep kind="original-media" src="file:///tmp/c.mov"/></asset></resources>
<library><event name="E"><project name="P"><sequence format="f1" tcStart="3600/1s" tcFormat="DF"><spine>
<asset-clip ref="a1" offset="3600s" duration="5s"><marker start="1s" duration="1/25s" value="m"/></asset-clip></spine></sequence></project></event></library></fcpxml>"#
            );
            let (imported, report) = crate::import(xml.as_bytes(), crate::Format::Fcpxml, None).expect("import succeeds");
            for seq in &imported.sequences {
                crate::export(&imported.project, *seq, crate::Format::Fcpxml, &crate::ExportOptions::default()).expect("export succeeds");
            }
            assert!(report.mentions("invalid frameDuration"), "{fd}: {report}");
        }
    }
}
