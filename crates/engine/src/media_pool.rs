//! The media pool: one shared [`MediaSource`] per project item, created lazily from its
//! [`MediaRef`], plus the registry of container/codec openers.
//!
//! - Sources are cached per item **and per reference** (the file path, the offline flag), so a
//!   relink, Make Offline or their undo picks up the right file on the next frame.
//! - Media that can't be opened (missing, unreadable) or was made offline renders the offline
//!   slate ([`filmcraft_render::offline`]) instead of failing; the reason is kept for the UI. So
//!   do the frames of a file that opens but whose picture FilmCraft cannot decode (a codec or
//!   profile without a decoder).
//! - With proxies enabled ([`MediaPool::set_use_proxies`]) items with an attached proxy are read
//!   from it. Proxy frames are smaller; the source still reports the full-resolution size, and the
//!   compositor derives its pixel scale from the frame it gets, so effects and Motion render the
//!   same picture at lower resolution. Export asks for [`MediaPool::full_res_provider`].
//! - Paths that came from a document (the project file, a template, an interchange file) are
//!   opened through [`crate::doc_path`] ([`MediaPool::follow`]); a refused one renders as missing.
//! - Camera raw footage (DNG, CinemaDNG) is developed with its item's Source Settings
//!   (`Interpretation::raw`, part of the cache key), also after a refresh or a relink, and never
//!   read from a proxy (a proxy has the settings of the day it was made baked in).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::raw::{RawInfo, RawSettings};
use filmcraft_media::spherical::LensModel;
use filmcraft_media::{FrameRequest, MediaError, MediaInfo, MediaSource, Opener, SharedSource};
use filmcraft_project::{ItemId, MediaClip, MediaRef, Project};
use filmcraft_render::offline::OfflineReason;
use filmcraft_time::Tick;

use crate::Services;
use crate::watched::{Seen, Watched};

/// Why an item renders the offline slate, as last seen by the pool.
#[derive(Clone, Debug, PartialEq)]
pub struct OfflineStatus {
    pub reason: OfflineReason,
    pub path: String,
    pub error: String,
}

/// An offline item an export or a rendered frame drew the slate for (#1054). `status` is the
/// word `media.status` uses: `missing`, `offline` (made offline) or `unreadable`.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct OfflineMedia {
    pub item: u64,
    pub name: String,
    pub path: String,
    pub status: &'static str,
    pub error: String,
}

/// What supplies an item's sound, for what is kept of it (the Timeline's waveform peaks): the
/// media item read, the file or generator its source reads (the proxy's file when a proxy stands
/// in), what the project knows of that file, and whether the media is offline (made offline, its
/// file missing or unreadable: its source is the silent slate). It changes on relink, Replace
/// Footage, a proxy switch and when the file goes missing or comes back, so what was read from one
/// file is never shown for another (upstream 3f3080fcc, 620899f6e). See
/// [`MediaPool::source_and_origin`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioOrigin {
    /// The media item whose file is read (a subclip's or a merged clip's own media).
    pub root: ItemId,
    /// `proxy:<path>`, `file:<path>` or `generator:<parameters>`.
    pub read: String,
    /// The size and content fingerprint the project has for the file.
    pub identity: Option<filmcraft_project::MediaIdentity>,
    pub duration: Tick,
    pub offline: bool,
}

/// A source the pool keeps for an item.
struct Cached {
    /// The reference it was opened for ([`media_key`]; "" matches any).
    key: String,
    source: SharedSource,
    /// For a file just read again (refreshed or relinked): the camera raw settings the item had
    /// then, so the next look develops this open source with them instead of reading the file
    /// again ([`MediaPool::insert_reopened_file`]).
    reopened_for: Option<RawSettings>,
}

impl Cached {
    fn new(key: String, source: SharedSource) -> Self {
        Self { key, source, reopened_for: None }
    }
}

pub struct MediaPool {
    /// item → the source for its reference
    sources: RwLock<HashMap<ItemId, Cached>>,
    proxies: RwLock<HashMap<ItemId, Cached>>,
    offline: Arc<RwLock<HashMap<ItemId, OfflineStatus>>>,
    use_proxies: AtomicBool,
    /// Per item: video frames that failed in a row in the monitors (see [`Self::monitor_source`]).
    failures: Arc<Mutex<HashMap<ItemId, u32>>>,
    /// Openers tried before the built-in ones (MP4/MOV + codecs register here).
    pub openers: RwLock<Vec<Opener>>,
    /// Media and proxy paths that came from a document, with that document's path (see
    /// [`Self::follow`]).
    stored: RwLock<HashMap<String, Option<PathBuf>>>,
    /// item → its copy without the room's echo (Remove Room Echo, `audio.dereverb`)
    copies: RwLock<HashMap<ItemId, Cached>>,
}

impl Default for MediaPool {
    /// A pool with the built-in container/codec openers registered.
    fn default() -> Self {
        Self {
            sources: RwLock::new(HashMap::new()),
            proxies: RwLock::new(HashMap::new()),
            offline: Arc::new(RwLock::new(HashMap::new())),
            use_proxies: AtomicBool::new(false),
            failures: Arc::default(),
            openers: RwLock::new(filmcraft_codecs::openers()),
            stored: RwLock::default(),
            copies: RwLock::default(),
        }
    }
}

/// Largest file [`MediaPool::probe_file`] reads whole when no streaming reader takes it (WAV,
/// MP3 and other byte-opened formats, or an unsupported container).
pub const PROBE_WHOLE_FILE_MAX: u64 = 64 * 1024 * 1024;

/// Cache key of a media clip's full-resolution reference ("" matches anything: sources inserted
/// without a key). A generator's key holds its parameters, so a Color Matte whose color changes
/// (or comes back with undo) is generated again.
pub fn media_key(m: &MediaClip) -> String {
    match &m.media {
        MediaRef::File { path } if m.offline => format!("offline:{path}"),
        MediaRef::File { path } => format!("file:{path}{}{}{}{}{}", raw_key(m), denoise_key(m), upscale_key(m), interpolate_key(m), cleaned_key(m)),
        MediaRef::Generator(g) => format!("generator:{g:?}"),
    }
}

/// The part of a source's key its camera raw settings make (empty when it develops as the file
/// says): a change, or its undo, develops the pictures again.
fn raw_key(m: &MediaClip) -> String {
    m.interpret.raw.map(|r| format!("|raw:{r:?}")).unwrap_or_default()
}

/// Clip ▸ Source Settings… of camera raw footage: `s` developed with the item's raw settings
/// (`s` itself when it has none, or when it is not camera raw or no longer develops).
fn with_item_raw_settings(s: SharedSource, m: &MediaClip, path: &str) -> SharedSource {
    match &m.interpret.raw {
        Some(r) => s.with_raw_settings(r).unwrap_or_else(|| {
            log::warn!("{path}: camera raw settings not applied (not camera raw, or it no longer develops)");
            s
        }),
        None => s,
    }
}

/// The part of a source's key its noise reduction makes (empty when off).
fn denoise_key(m: &MediaClip) -> String {
    m.interpret.denoise.map(|d| format!("|denoise:{}:{}", d.strength, d.frames)).unwrap_or_default()
}

/// The part of a source's key its sharper copy makes (empty when off).
fn upscale_key(m: &MediaClip) -> String {
    m.interpret.upscaled.as_ref().map(|u| format!("|upscaled:{}", u.path)).unwrap_or_default()
}

/// The part of a source's key its in-between frames make (empty when off).
fn cleaned_key(m: &MediaClip) -> String {
    m.interpret.cleaned.as_ref().map(|c| format!("|cleaned:{}:{}:{}", c.path, c.start.0, c.duration.0)).unwrap_or_default()
}

fn interpolate_key(m: &MediaClip) -> String {
    m.interpret.interpolated.as_ref().map(|u| format!("|interpolated:{}:{}:{}", u.path, u.start.0, u.duration.0)).unwrap_or_default()
}

/// `src` with the media's noise reduction (`media.denoise`), if it has any and a picture.
fn denoised(m: &MediaClip, src: SharedSource) -> SharedSource {
    match m.interpret.denoise {
        Some(d) if m.info.has_video() => Arc::new(filmcraft_render::denoise::DenoisedSource::new(
            src,
            filmcraft_render::denoise::DenoiseOptions { strength: d.strength, radius: usize::from(d.frames) },
        )),
        _ => src,
    }
}

/// Keep `src` (just opened for `item`, reference `key`) in `map` and return it, unless another
/// caller kept a source for the same reference meanwhile: then return that one, and `src` goes.
///
/// The frames of an export render in parallel, so the first batch of a clip asks for its source
/// many times at once and every caller finds none and opens the file. Each used to go on with its
/// own source: its own decoder and frame cache, a seek from the keyframe each (14 decoders for one
/// clip of a showcase export, all but one dropped after their frame). Now they all share the first
/// one kept; only the extra openings of the container are wasted. (Making the others wait for the
/// first opening instead would hold a lock across an opening that can run rayon work, a still's
/// develop, inviting the work-stealing deadlock of #480.)
fn keep(map: &RwLock<HashMap<ItemId, Cached>>, item: ItemId, key: String, src: SharedSource) -> SharedSource {
    let mut map = map.write().unwrap_or_else(|e| e.into_inner());
    if let Some(kept) = map.get(&item)
        && (kept.key.is_empty() || kept.key == key)
    {
        return kept.source.clone();
    }
    map.insert(item, Cached::new(key, src.clone()));
    src
}

/// Open the image sequence that `first` (a numbered still) starts: its frames from that number to
/// the highest present one, played at `rate`. Frames are listed with [`Services::list_dir`], or
/// found by probing consecutive numbers (stopping after 100 missing in a row) when the host cannot
/// list directories.
pub fn open_image_sequence(first: &str, services: &dyn Services, rate: filmcraft_time::FrameRate, name: &str) -> Result<SharedSource, MediaError> {
    let frames = image_sequence_frames(first, services)?;
    let loader = match services.file_loader() {
        Some(l) => l,
        None => {
            // no lasting file access: read the (encoded) frames now
            let mut files = HashMap::new();
            for p in frames.iter().flatten() {
                if let Ok(b) = services.read_file(p) {
                    files.insert(p.clone(), Arc::<[u8]>::from(b));
                }
            }
            Arc::new(move |p: &str| files.get(p).map(|b| b.to_vec()).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, p.to_string())))
        }
    };
    Ok(Arc::new(filmcraft_media::sequence::ImageSequenceSource::with_decoder(name, frames, rate, loader, filmcraft_codecs::heif::sequence_frame)?))
}

/// The frames of the image sequence starting at `first` (see [`open_image_sequence`]).
pub fn image_sequence_frames(first: &str, services: &dyn Services) -> Result<Vec<Option<String>>, MediaError> {
    use filmcraft_media::sequence::{Numbered, sequence_frames};
    let n = Numbered::parse(first).ok_or_else(|| MediaError::Unsupported(format!("{first}: not a numbered still image")))?;
    let io = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::NotFound { MediaError::Offline(format!("{first}: {e}")) } else { MediaError::Io(format!("{first}: {e}")) }
    };
    services.file_size(first).map_err(io)?;
    // Keep the separator for filesystem roots: on Windows `C:` is drive-relative,
    // and on Unix an empty directory denotes the current working directory.
    let trimmed = n.dir.trim_end_matches(['/', '\\']);
    let root = trimmed.is_empty() || matches!(trimmed.as_bytes(), [b'A'..=b'Z' | b'a'..=b'z', b':']);
    let directory = if root { n.dir.as_str() } else { trimmed };
    match services.list_dir(directory) {
        Some(list) => Ok(sequence_frames(&n, &list.map_err(io)?)),
        None => {
            let mut names = vec![n.file_name(n.number)];
            let mut misses = 0;
            let mut k = n.number + 1;
            while misses < 100 && names.len() < 1_000_000 {
                if services.file_size(&n.path(k)).is_ok() {
                    names.push(n.file_name(k));
                    misses = 0;
                } else {
                    misses += 1;
                }
                k += 1;
            }
            Ok(sequence_frames(&n, &names))
        }
    }
}

fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

impl MediaPool {
    pub fn register_opener(&self, o: Opener) {
        self.openers.write().unwrap_or_else(|e| e.into_inner()).push(o);
    }

    /// Cache a source for an item, valid whatever the item's reference (generators).
    pub fn insert(&self, item: ItemId, src: SharedSource) {
        self.insert_keyed(item, String::new(), src);
    }

    /// Cache a source for an item under its [`media_key`].
    pub fn insert_keyed(&self, item: ItemId, key: String, src: SharedSource) {
        self.sources.write().unwrap_or_else(|e| e.into_inner()).insert(item, Cached::new(key, src));
    }

    /// Cache a source opened from `path` for an item.
    pub fn insert_file(&self, item: ItemId, path: &str, src: SharedSource) {
        self.cache_file(item, path, src, None);
    }

    /// Cache a file just read again for an item (refreshed or relinked) whose camera raw settings
    /// are `raw`: the next look develops this open source with them instead of reading the file
    /// once more (an item without settings uses it as it is).
    pub(crate) fn insert_reopened_file(&self, item: ItemId, path: &str, src: SharedSource, raw: Option<RawSettings>) {
        self.cache_file(item, path, src, raw);
    }

    fn cache_file(&self, item: ItemId, path: &str, src: SharedSource, reopened_for: Option<RawSettings>) {
        self.offline.write().unwrap_or_else(|e| e.into_inner()).remove(&item);
        let source = self.unsupported_as_slate(item, path, src);
        self.sources.write().unwrap_or_else(|e| e.into_inner()).insert(item, Cached { key: format!("file:{path}"), source, reopened_for });
    }

    /// `src` (opened from `path` for `item`) showing the unreadable slate for the frames it
    /// cannot decode.
    fn unsupported_as_slate(&self, item: ItemId, path: &str, src: SharedSource) -> SharedSource {
        Arc::new(UnsupportedAsSlate::new(src, item, path, self.offline.clone()))
    }

    pub fn remove(&self, item: ItemId) {
        self.sources.write().unwrap_or_else(|e| e.into_inner()).remove(&item);
        self.proxies.write().unwrap_or_else(|e| e.into_inner()).remove(&item);
        self.offline.write().unwrap_or_else(|e| e.into_inner()).remove(&item);
    }

    /// Record the media and proxy paths of `p`, loaded from the document at `document` (None: one
    /// without a file), as stored paths: they are opened only as [`crate::doc_path::resolve`]
    /// allows. A path already recorded keeps the document it came from first.
    pub fn add_stored(&self, p: &Project, document: Option<&str>) {
        let paths = p.items.values().filter_map(|i| i.as_media()).flat_map(|m| [Some(&m.media), m.proxy.as_ref()]).filter_map(|r| match r {
            Some(MediaRef::File { path }) => Some(path.clone()),
            _ => None,
        });
        self.add_stored_paths(paths, document);
    }

    /// [`Self::add_stored`] for single paths.
    pub fn add_stored_paths(&self, paths: impl IntoIterator<Item = String>, document: Option<&str>) {
        let document = document.filter(|d| !d.is_empty()).map(PathBuf::from);
        let mut stored = self.stored.write().unwrap_or_else(|e| e.into_inner());
        for p in paths {
            stored.entry(p).or_insert_with(|| document.clone());
        }
    }

    /// Whether `path` is a stored path of a loaded document ([`Self::add_stored`]).
    pub(crate) fn has_stored_path(&self, path: &str) -> bool {
        self.stored.read().unwrap_or_else(|e| e.into_inner()).contains_key(path)
    }

    /// Forget the stored paths (a new project).
    pub fn clear_stored(&self) {
        self.stored.write().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// The user picked `path` in this session (import, Link Media): open it as given.
    pub fn allow(&self, path: &str) {
        self.stored.write().unwrap_or_else(|e| e.into_inner()).remove(path);
    }

    /// The file to open for `path`, a media or proxy path of the project: a stored path as
    /// [`crate::doc_path::resolve`] resolves it, any other path as given.
    pub fn follow(&self, path: &str) -> Result<String, crate::doc_path::NotFollowed> {
        // The web host reads only the files the user gave it, under its own virtual paths.
        if cfg!(target_arch = "wasm32") {
            return Ok(path.to_string());
        }
        match self.stored.read().unwrap_or_else(|e| e.into_inner()).get(path) {
            Some(document) => crate::doc_path::resolve(path, document.as_deref()),
            None => Ok(path.to_string()),
        }
    }

    /// [`Self::follow`] as a media error (a refused path is a missing file).
    fn follow_media(&self, path: &str) -> Result<String, MediaError> {
        self.follow(path).map_err(|why| MediaError::Offline(format!("{path} is not opened: {why}")))
    }

    /// Forget every opened source (files are re-read on next use).
    pub fn clear(&self) {
        self.sources.write().unwrap_or_else(|e| e.into_inner()).clear();
        self.proxies.write().unwrap_or_else(|e| e.into_inner()).clear();
        self.offline.write().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn cached(&self, item: ItemId) -> Option<SharedSource> {
        self.sources.read().unwrap_or_else(|e| e.into_inner()).get(&item).map(|c| c.source.clone())
    }

    /// Sources opened so far (originals and proxies; `perf.stats`).
    pub fn open_sources(&self) -> usize {
        self.sources.read().unwrap_or_else(|e| e.into_inner()).len() + self.proxies.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn use_proxies(&self) -> bool {
        self.use_proxies.load(Ordering::Relaxed)
    }

    pub fn set_use_proxies(&self, on: bool) {
        self.use_proxies.store(on, Ordering::Relaxed);
    }

    /// `src` (item `item`) as the monitors show it: once [`DAMAGED_AFTER`] of its video frames in a
    /// row fail to decode or read (a damaged file), its failing frames show the unreadable slate
    /// instead of nothing, until a frame decodes again (#626, follow-up to #762). Only for preview:
    /// exports and other renders use the pool's sources directly, so they never contain the slate.
    pub fn monitor_source(&self, item: ItemId, src: SharedSource) -> SharedSource {
        Arc::new(DamagedAsSlate {
            slate: SlateSource::new(src.info().clone(), &src.info().name, OfflineReason::Unreadable),
            inner: src,
            item,
            failures: self.failures.clone(),
        })
    }

    /// Why an item last rendered offline (None = online or not opened yet).
    pub fn offline_status(&self, item: ItemId) -> Option<OfflineStatus> {
        self.offline.read().unwrap_or_else(|e| e.into_inner()).get(&item).cloned()
    }

    /// [`Self::offline_status`] for a job on another thread, as it is whenever it asks.
    pub(crate) fn offline_statuses(&self) -> impl Fn(ItemId) -> Option<OfflineStatus> + Send + use<> {
        let offline = self.offline.clone();
        move |item| offline.read().unwrap_or_else(|e| e.into_inner()).get(&item).cloned()
    }

    /// Open a file through the registered openers.
    pub fn open_bytes(&self, name: &str, bytes: Arc<[u8]>) -> Result<SharedSource, MediaError> {
        let openers = self.openers.read().unwrap_or_else(|e| e.into_inner()).clone();
        filmcraft_media::open_bytes(name, bytes, &openers)
    }

    /// Read and open a file through `services` (through its random-access reader when the host
    /// has one: containers then read only their index now and samples on demand).
    pub fn open_file(&self, path: &str, services: &dyn Services) -> Result<SharedSource, MediaError> {
        let io = |e: std::io::Error| if e.kind() == std::io::ErrorKind::NotFound { MediaError::Offline(e.to_string()) } else { MediaError::Io(e.to_string()) };
        if let Some(r) = services.reader(path) {
            let openers = self.openers.read().unwrap_or_else(|e| e.into_inner()).clone();
            return filmcraft_media::reader::open_reader(&file_name(path), r.map_err(io)?, &filmcraft_codecs::reader_openers(), &openers);
        }
        let bytes = services.read_file(path).map_err(io)?;
        self.open_bytes(&file_name(path), bytes.into())
    }

    /// Open a file to look at it (Media Browser properties and thumbnails), not to import it: a
    /// format without a streaming reader is read whole only up to [`PROBE_WHOLE_FILE_MAX`] bytes
    /// (#157). Hosts without random-access readers open the file as [`Self::open_file`] does.
    pub fn probe_file(&self, path: &str, services: &dyn Services) -> Result<SharedSource, MediaError> {
        let Some(r) = services.reader(path) else { return self.open_file(path, services) };
        let r = r.map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { MediaError::Offline(e.to_string()) } else { MediaError::Io(e.to_string()) })?;
        let openers = self.openers.read().unwrap_or_else(|e| e.into_inner()).clone();
        filmcraft_media::reader::open_reader_within(&file_name(path), r, &filmcraft_codecs::reader_openers(), &openers, PROBE_WHOLE_FILE_MAX)
    }

    /// Resolve (and cache) the source for a project item, using proxies when they are enabled.
    pub fn source_for(&self, p: &Project, item: ItemId, services: &dyn Services) -> Option<SharedSource> {
        self.resolve(p, item, services, self.use_proxies())
    }

    /// [`Self::source_for`], with the [`AudioOrigin`] of the source it gives, from that one lookup
    /// (so a proxy that opened late is never paired with the original's file). `None` when the
    /// item has no source, or when the source is only a stand-in for now (on the web, a slate
    /// while the file's bytes are still arriving): ask again later.
    pub fn source_and_origin(&self, p: &Project, item: ItemId, services: &dyn Services) -> Option<(SharedSource, AudioOrigin)> {
        let src = self.source_for(p, item, services)?;
        let (root, m, _) = p.resolve_media(item)?;
        let kept =
            |map: &RwLock<HashMap<ItemId, Cached>>| map.read().unwrap_or_else(|e| e.into_inner()).get(&root).is_some_and(|c| Arc::ptr_eq(&c.source, &src));
        let read = match (&m.proxy, &m.media) {
            (Some(MediaRef::File { path }), _) if kept(&self.proxies) => format!("proxy:{path}"),
            (_, MediaRef::File { path }) if kept(&self.sources) => format!("file:{path}"),
            (_, MediaRef::Generator(g)) if kept(&self.sources) => format!("generator:{g:?}"),
            _ => return None,
        };
        let origin = AudioOrigin { root, read, identity: m.identity, duration: m.info.duration, offline: src.is_offline_slate() };
        Some((src, origin))
    }

    /// Resolve the full-resolution source for an item (never a proxy).
    pub fn full_res_source(&self, p: &Project, item: ItemId, services: &dyn Services) -> Option<SharedSource> {
        self.resolve(p, item, services, false)
    }

    /// The size the file behind a still item decodes to, and the EXIF Orientation its decoder
    /// turns it by, from the file's headers alone ([`filmcraft_media::still::probe_geometry`]):
    /// no picture is decoded and the pool keeps no source for the item, so the load-time still
    /// migration never pulls a decoded frame into the pool. Like [`Self::full_res_source`] this
    /// reads the original file, never a proxy, and follows the same path policy. `None` when the
    /// item is not a still, is offline, or its file cannot be probed (or its decoder never turns
    /// the picture).
    pub fn still_geometry(&self, p: &Project, item: ItemId, services: &dyn Services) -> Option<(u32, u32, filmcraft_media::still::Orientation)> {
        let (_, m, _) = p.resolve_media(item)?;
        if m.offline || m.info.kind != filmcraft_media::MediaKind::Still {
            return None;
        }
        let MediaRef::File { path } = &m.media else { return None };
        let file = self.follow_media(path).ok()?;
        match services.reader(&file) {
            Some(r) => filmcraft_media::still::probe_geometry_reader(&file_name(&file), &*r.ok()?),
            None => filmcraft_media::still::probe_geometry(&file_name(&file), &services.read_file_bounded(&file, PROBE_WHOLE_FILE_MAX).ok()?),
        }
    }

    fn resolve(&self, p: &Project, item: ItemId, services: &dyn Services, proxies: bool) -> Option<SharedSource> {
        let (item, m, _) = p.resolve_media(item)?;
        let it = p.item(item)?;
        // a proxy of camera raw footage has the Source Settings of the day it was made baked in
        if proxies
            && !m.offline
            && !filmcraft_media::still::dng::is_camera_raw(&m.info)
            && let Some(MediaRef::File { path }) = &m.proxy
            && let Some(s) = self.proxy_source(item, path, m, services)
        {
            return Some(s);
        }
        let key = media_key(m);
        // A refreshed or relinked camera raw file is open already: develop it with the item's
        // settings on first use instead of reading it again. A numbered sequence is opened by its
        // own opener, so it is read again.
        let developed = {
            let sources = self.sources.read().unwrap_or_else(|e| e.into_inner());
            match (sources.get(&item), &m.media) {
                (Some(c), _) if c.key.is_empty() || c.key == key => return Some(c.source.clone()),
                (Some(c), MediaRef::File { path })
                    if !m.offline
                        && m.info.kind != filmcraft_media::MediaKind::ImageSequence
                        && c.reopened_for.is_some()
                        && c.reopened_for == m.interpret.raw
                        && c.key.strip_prefix("file:") == Some(path.as_str()) =>
                {
                    Some(c.source.clone())
                }
                _ => None,
            }
        }
        .and_then(|opened| m.interpret.raw.as_ref().and_then(|r| opened.with_raw_settings(r)));
        let src: SharedSource = match (&m.media, developed) {
            (MediaRef::Generator(g), _) => {
                let v = m.info.video.as_ref();
                let (w, h, r) = v.map(|v| (v.width, v.height, v.frame_rate)).unwrap_or((1920, 1080, Default::default()));
                Arc::new(GeneratorSource::new(g.clone(), w, h, r, m.info.duration).with_name(&it.name))
            }
            (MediaRef::File { path }, _) if m.offline => {
                self.set_offline(item, OfflineReason::MadeOffline, path, "made offline");
                Arc::new(SlateSource::new(m.info.clone(), &file_name(path), OfflineReason::MadeOffline))
            }
            (MediaRef::File { .. }, Some(developed)) => {
                self.offline.write().unwrap_or_else(|e| e.into_inner()).remove(&item);
                let s = self.cleaner(m, developed, services);
                let s = self.finer(m, s, services);
                denoised(m, self.sharper(m, s, services))
            }
            (MediaRef::File { path }, None) => match self.follow_media(path).and_then(|file| {
                if m.info.kind == filmcraft_media::MediaKind::ImageSequence {
                    open_image_sequence(&file, services, m.info.frame_rate(), &it.name)
                } else {
                    self.open_file(&file, services)
                }
            }) {
                Ok(s) => {
                    self.offline.write().unwrap_or_else(|e| e.into_inner()).remove(&item);
                    let s = self.unsupported_as_slate(item, path, with_item_raw_settings(s, m, path));
                    let s = self.cleaner(m, s, services);
                    let s = self.finer(m, s, services);
                    denoised(m, self.sharper(m, s, services))
                }
                Err(_) if filmcraft_media::pending::is_set() => {
                    // the host is still fetching the file's bytes: show the slate for now, retry later
                    return Some(Arc::new(SlateSource::new(m.info.clone(), &file_name(path), OfflineReason::Missing)));
                }
                Err(e) => {
                    log::warn!("media offline: {path}: {e}");
                    let reason = if matches!(e, MediaError::Offline(_)) { OfflineReason::Missing } else { OfflineReason::Unreadable };
                    self.set_offline(item, reason, path, &e.to_string());
                    Arc::new(SlateSource::new(m.info.clone(), &file_name(path), reason))
                }
            },
        };
        Some(keep(&self.sources, item, key, src))
    }

    /// `src` with its sharper copy in its place (Upscale and Restore, `media.upscale`) when the
    /// media has one that opens; else `src` as it is.
    fn sharper(&self, m: &MediaClip, src: SharedSource, services: &dyn Services) -> SharedSource {
        let Some(u) = &m.interpret.upscaled else { return src };
        if !m.info.has_video() {
            return src;
        }
        match self.follow_media(&u.path).and_then(|file| self.open_file(&file, services)) {
            Ok(sharp) if sharp.info().video.is_some() => Arc::new(SharperSource { sharp, original: src, info: m.info.clone() }),
            Ok(_) => src,
            Err(e) => {
                log::warn!("upscaled copy offline: {}: {e}; the media is shown as it is", u.path);
                src
            }
        }
    }

    /// `src` with its in-between frames in their range (Smooth Slow Motion, `media.interpolate`)
    /// when the media has a copy that opens; else `src` as it is.
    fn finer(&self, m: &MediaClip, src: SharedSource, services: &dyn Services) -> SharedSource {
        let Some(u) = &m.interpret.interpolated else { return src };
        if !m.info.has_video() || u.duration.0 <= 0 {
            return src;
        }
        match self.follow_media(&u.path).and_then(|file| self.open_file(&file, services)) {
            Ok(fine) if fine.info().video.is_some() => Arc::new(FinerSource {
                fine,
                original: src,
                info: m.info.clone(),
                start: u.start,
                end: u.start + u.duration,
                factor: u32::from(u.factor.max(1)),
            }),
            Ok(_) => src,
            Err(e) => {
                log::warn!("in-between frames offline: {}: {e}; the media is shown as it is", u.path);
                src
            }
        }
    }

    /// `src` with a thing taken out in its range (Remove Object, `clip.removeObject`) when the
    /// media has a copy that opens; else `src` as it is.
    fn cleaner(&self, m: &MediaClip, src: SharedSource, services: &dyn Services) -> SharedSource {
        let Some(c) = &m.interpret.cleaned else { return src };
        if !m.info.has_video() || c.duration.0 <= 0 {
            return src;
        }
        match self.follow_media(&c.path).and_then(|file| self.open_file(&file, services)) {
            Ok(clean) if clean.info().video.is_some() => {
                Arc::new(FinerSource { fine: clean, original: src, info: m.info.clone(), start: c.start, end: c.start + c.duration, factor: 1 })
            }
            Ok(_) => src,
            Err(e) => {
                log::warn!("the copy with the object removed is offline: {}: {e}; the media is shown as it is", c.path);
                src
            }
        }
    }

    fn set_offline(&self, item: ItemId, reason: OfflineReason, path: &str, error: &str) {
        self.offline.write().unwrap_or_else(|e| e.into_inner()).insert(item, OfflineStatus { reason, path: path.to_string(), error: error.to_string() });
    }

    fn proxy_source(&self, item: ItemId, path: &str, m: &MediaClip, services: &dyn Services) -> Option<SharedSource> {
        let key = format!("proxy:{path}{}", denoise_key(m));
        if let Some(c) = self.proxies.read().unwrap_or_else(|e| e.into_inner()).get(&item)
            && c.key == key
        {
            return Some(c.source.clone());
        }
        match self.follow_media(path).and_then(|file| self.open_file(&file, services)) {
            Ok(s) => {
                // a proxy with fewer audio streams than the original (say one track of an OBS
                // recording's seven) still stands in for the picture; the audio comes from the
                // original, so every clip keeps the stream it plays
                let audio_from = if s.info().audio_streams.len() < m.info.audio_streams.len() {
                    log::warn!("proxy has fewer audio streams than the original: {path}; audio from full-resolution media");
                    match &m.media {
                        MediaRef::File { path: original } if !m.offline => self.follow_media(original).and_then(|file| self.open_file(&file, services)).ok(),
                        _ => None,
                    }
                } else {
                    None
                };
                let src: SharedSource = denoised(m, Arc::new(ProxySource { proxy: s, info: m.info.clone(), audio_from }));
                Some(keep(&self.proxies, item, key, src))
            }
            Err(e) => {
                // a missing proxy falls back to the full-resolution media
                log::warn!("proxy offline: {path}: {e}");
                None
            }
        }
    }

    /// The copy of `item`'s sound from its audio stream `stream` without the room's echo
    /// (`audio.dereverb`), heard in its range in place of `original` (the item's source as the
    /// clip plays it); `None` when the media has no such copy or it does not open.
    pub fn audio_copy(&self, p: &Project, item: ItemId, stream: usize, original: SharedSource, services: &dyn Services) -> Option<SharedSource> {
        let (media, m, _) = p.resolve_media(item)?;
        let d = m.interpret.dereverbed.as_ref()?;
        if d.stream as usize != stream || d.duration.0 <= 0 {
            return None;
        }
        let key = format!("{}|{}|{}|{}", d.path, d.start.0, d.duration.0, d.method);
        let kept = self.copies.read().unwrap_or_else(|e| e.into_inner()).get(&media).filter(|c| c.key == key).map(|c| c.source.clone());
        let copy = match kept {
            Some(c) => c,
            None => match self.follow_media(&d.path).and_then(|file| self.open_file(&file, services)) {
                Ok(c) if c.info().has_audio() => keep(&self.copies, media, key, c),
                Ok(_) => return None,
                Err(e) => {
                    log::warn!("the copy without the room's echo is offline: {}: {e}; the media plays as it is", d.path);
                    return None;
                }
            },
        };
        Some(Arc::new(EchoFreeSource { copy, original, info: m.info.clone(), start: d.start, end: d.start + d.duration }))
    }

    /// A render-side provider bound to a project snapshot (proxies when enabled).
    pub fn provider(self: &Arc<Self>, project: Arc<Project>, services: Arc<dyn Services>) -> PoolProvider {
        PoolProvider { pool: self.clone(), project, services, full_res: false, used: None }
    }

    /// A provider that always reads full-resolution media (export).
    pub fn full_res_provider(self: &Arc<Self>, project: Arc<Project>, services: Arc<dyn Services>) -> PoolProvider {
        PoolProvider { pool: self.clone(), project, services, full_res: true, used: None }
    }
}

/// Implements [`filmcraft_render::SourceProvider`] over the pool for one project snapshot.
pub struct PoolProvider {
    pub pool: Arc<MediaPool>,
    pub project: Arc<Project>,
    pub services: Arc<dyn Services>,
    /// Ignore proxies (export always renders full resolution).
    pub full_res: bool,
    /// Items asked for so far, and what became of their pictures, when recording
    /// ([`PoolProvider::recording`]).
    used: Option<Mutex<BTreeMap<ItemId, Arc<Mutex<Seen>>>>>,
}

impl PoolProvider {
    /// This provider, remembering the items it is asked for so [`PoolProvider::offline_used`] can
    /// tell which of them rendered offline, and [`PoolProvider::undecoded`] which are damaged.
    pub fn recording(mut self) -> Self {
        self.used = Some(Mutex::default());
        self
    }

    /// The offline items among those asked for since [`PoolProvider::recording`], once each, in
    /// item order (subclips count as their media). Empty when not recording.
    pub fn offline_used(&self) -> Vec<OfflineMedia> {
        let Some(used) = &self.used else { return Vec::new() };
        let used: Vec<ItemId> = used.lock().unwrap_or_else(|e| e.into_inner()).keys().copied().collect();
        let media: BTreeSet<ItemId> = used.into_iter().filter_map(|i| self.project.resolve_media(i).map(|(id, _, _)| id)).collect();
        media
            .into_iter()
            .filter_map(|id| {
                let st = self.pool.offline_status(id)?;
                let status = match st.reason {
                    OfflineReason::Missing => "missing",
                    OfflineReason::MadeOffline => "offline",
                    OfflineReason::Unreadable => "unreadable",
                };
                let name = self.project.item(id).map(|i| i.name.clone()).unwrap_or_default();
                Some(OfflineMedia { item: id.0, name, path: st.path, status, error: st.error })
            })
            .collect()
    }

    /// Per media item asked for since [`PoolProvider::recording`] that has pictures its decoder
    /// failed on (a damaged file): how many, from where on and why. The render has nothing in
    /// their place. Media without a decoder is not among them: it renders as the slate, and
    /// [`PoolProvider::offline_used`] names it.
    pub fn undecoded(&self) -> Vec<String> {
        let Some(used) = &self.used else { return Vec::new() };
        let used = used.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut media: BTreeMap<ItemId, Seen> = BTreeMap::new();
        for (item, seen) in used {
            // (subclips count as their media)
            let id = self.project.resolve_media(item).map_or(item, |(id, _, _)| id);
            media.entry(id).or_default().add(&seen.lock().unwrap_or_else(|e| e.into_inner()));
        }
        let name = |id| self.project.item(id).map(|i| i.name.clone()).unwrap_or_default();
        media
            .into_iter()
            .filter_map(|(id, seen)| seen.missing(&name(id), "export").unwrap_or_else(|e| Some(format!("{e}, so the export has nothing there"))))
            .collect()
    }
}

impl filmcraft_render::SourceProvider for PoolProvider {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        let seen = self.used.as_ref().map(|used| used.lock().unwrap_or_else(|e| e.into_inner()).entry(item).or_default().clone());
        let src = if self.full_res {
            self.pool.full_res_source(&self.project, item, &*self.services)
        } else {
            self.pool.source_for(&self.project, item, &*self.services)
        }?;
        Some(match seen {
            Some(seen) => Watched::new(src, seen),
            None => src,
        })
    }

    fn audio_copy(&self, item: ItemId, stream: usize) -> Option<SharedSource> {
        let original = self.source(item)?;
        self.pool.audio_copy(&self.project, item, stream, original, &*self.services)
    }
}

/// The offline slate as a media source: video frames are the slate at the requested scale of the
/// item's frame size; audio is silence.
pub struct SlateSource {
    info: MediaInfo,
    name: String,
    reason: OfflineReason,
    last: Mutex<Option<Arc<VideoFrame>>>,
}

impl SlateSource {
    pub fn new(info: MediaInfo, name: &str, reason: OfflineReason) -> Self {
        Self { info, name: name.to_string(), reason, last: Mutex::new(None) }
    }
    pub fn reason(&self) -> OfflineReason {
        self.reason
    }
}

impl MediaSource for SlateSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn is_offline_slate(&self) -> bool {
        true
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let v = self.info.video.as_ref().ok_or(MediaError::NoStream("video"))?;
        let s = req.scale.clamp(1.0 / 64.0, 1.0);
        let (w, h) = (((v.width as f32 * s).round() as u32).max(2), ((v.height as f32 * s).round() as u32).max(2));
        let last = self.last.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(f) = last.filter(|f| f.width == w && f.height == h) {
            return Ok(Arc::new((*f).clone().with_pts(req.time)));
        }
        // Drawn without the lock: a rayon worker waiting for its part of the drawing can pick up
        // another frame of the same job, which asks for this slate too, and an export with offline
        // media then waited for itself for good. Frames that miss together each draw it.
        let px = filmcraft_render::offline::slate_rgba8(w as usize, h as usize, &self.name, self.reason);
        let f = Arc::new(VideoFrame::rgba8(w, h, px));
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(f.clone());
        Ok(Arc::new((*f).clone().with_pts(req.time)))
    }
    fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        // the shape comes from the project's stored metadata (the media is offline)
        let channels = self.info.audio().map_or(2, |a| a.channels as usize);
        filmcraft_media::validate_audio_buffer_shape(channels, frames)?;
        Ok(AudioBuffer::silence(sample_rate, channels, frames))
    }
}

/// A file's source whose picture shows the unreadable slate for each frame its decoder reports as
/// unsupported (H.264 High 4:2:2, a codec without a decoder...), instead of no picture at all,
/// and marks the item unreadable with the reason, so the monitors and the Project panel say why
/// (#626). Its sound plays as before.
struct UnsupportedAsSlate {
    inner: SharedSource,
    slate: SlateSource,
    item: ItemId,
    path: String,
    offline: Arc<RwLock<HashMap<ItemId, OfflineStatus>>>,
}

impl UnsupportedAsSlate {
    fn new(inner: SharedSource, item: ItemId, path: &str, offline: Arc<RwLock<HashMap<ItemId, OfflineStatus>>>) -> Self {
        let slate = SlateSource::new(inner.info().clone(), &file_name(path), OfflineReason::Unreadable);
        Self { inner, slate, item, path: path.to_string(), offline }
    }
}

impl MediaSource for UnsupportedAsSlate {
    fn info(&self) -> &MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        match self.inner.video_frame(req) {
            Err(MediaError::Unsupported(why)) => {
                self.offline.write().unwrap_or_else(|e| e.into_inner()).entry(self.item).or_insert_with(|| {
                    log::warn!("media unreadable: {}: {why}", self.path);
                    OfflineStatus { reason: OfflineReason::Unreadable, path: self.path.clone(), error: why }
                });
                self.slate.video_frame(req)
            }
            r => r,
        }
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.inner.audio(start, frames, sample_rate)
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.inner.audio_stream(stream, start, frames, sample_rate)
    }
    fn reel(&self) -> Option<String> {
        self.inner.reel()
    }
    fn spherical(&self) -> Option<filmcraft_media::Spherical> {
        self.inner.spherical()
    }
    fn spherical_by(&self, lens: LensModel) -> Option<filmcraft_media::Spherical> {
        self.inner.spherical_by(lens)
    }
    fn raw_info(&self) -> Option<RawInfo> {
        self.inner.raw_info()
    }
    fn with_raw_settings(&self, settings: &RawSettings) -> Option<SharedSource> {
        let inner = self.inner.with_raw_settings(settings)?;
        Some(Arc::new(Self::new(inner, self.item, &self.path, self.offline.clone())))
    }
}

/// Consecutive failed video frames after which a monitor treats a source as damaged. A single
/// failure (one bad slice, a read hiccup) and the decoder's retry of it stay as they were; three
/// in a row (an eighth of a second at 24 fps) mean the file itself is damaged.
pub const DAMAGED_AFTER: u32 = 3;

/// See [`MediaPool::monitor_source`]. Counts `Decode` / `Io` failures per item; a successful frame
/// resets the count. Data still on its way (the web build's pending reads, see
/// [`filmcraft_media::pending`]) neither counts nor resets, and cancellation, absent video and
/// unsupported frames (already the slate, #762) pass through.
struct DamagedAsSlate {
    inner: SharedSource,
    slate: SlateSource,
    item: ItemId,
    failures: Arc<Mutex<HashMap<ItemId, u32>>>,
}

impl MediaSource for DamagedAsSlate {
    fn info(&self) -> &MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let r = self.inner.video_frame(req);
        let mut failures = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        match r {
            Ok(f) => {
                failures.remove(&self.item);
                Ok(f)
            }
            Err(MediaError::Decode(_) | MediaError::Io(_)) if !filmcraft_media::pending::is_set() => {
                let n = failures.entry(self.item).or_insert(0);
                *n = n.saturating_add(1);
                if *n >= DAMAGED_AFTER {
                    drop(failures);
                    return self.slate.video_frame(req);
                }
                r
            }
            r => r,
        }
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.inner.audio(start, frames, sample_rate)
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.inner.audio_stream(stream, start, frames, sample_rate)
    }
    fn reel(&self) -> Option<String> {
        self.inner.reel()
    }
    fn spherical(&self) -> Option<filmcraft_media::Spherical> {
        self.inner.spherical()
    }
    fn spherical_by(&self, lens: LensModel) -> Option<filmcraft_media::Spherical> {
        self.inner.spherical_by(lens)
    }
    fn raw_info(&self) -> Option<RawInfo> {
        self.inner.raw_info()
    }
    fn max_scale(&self) -> f32 {
        self.inner.max_scale()
    }
    fn time_detail(&self) -> u32 {
        self.inner.time_detail()
    }
    fn plain_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        self.inner.plain_frame(req)
    }
    fn audio_info(&self) -> Option<&filmcraft_media::AudioStreamInfo> {
        self.inner.audio_info()
    }
    fn is_offline_slate(&self) -> bool {
        self.inner.is_offline_slate()
    }
}

/// A proxy standing in for its full-resolution media: reports the full-resolution info and hands
/// out the proxy's (smaller) frames. A proxy whose aspect ratio differs from the original is
/// resampled to the original's aspect so it lines up exactly.
pub struct ProxySource {
    pub proxy: SharedSource,
    pub info: MediaInfo,
    /// Where audio comes from when the proxy has fewer audio streams than the original.
    pub audio_from: Option<SharedSource>,
}

impl MediaSource for ProxySource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let full = self.info.video.as_ref().ok_or(MediaError::NoStream("video"))?;
        let pv = self.proxy.info().video.as_ref().map(|v| (v.width, v.height)).unwrap_or((full.width, full.height));
        // ask the proxy for the scale relative to its own size
        let k = (full.width as f32 / pv.0.max(1) as f32).max(1.0);
        let f = self.proxy.video_frame(FrameRequest { time: req.time, scale: (req.scale * k).min(1.0) })?;
        let want_h = (f.width as f64 * full.height as f64 / full.width.max(1) as f64).round() as u32;
        if want_h.abs_diff(f.height) <= 1 {
            return Ok(f);
        }
        // different aspect: resample (nearest) to the original's aspect at the proxy's width
        let src = f.to_rgba8();
        let (w, h) = (f.width as usize, want_h.max(1) as usize);
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            let sy = ((y as f64 + 0.5) * f.height as f64 / h as f64) as usize;
            let row = &src[sy.min(f.height as usize - 1) * w * 4..][..w * 4];
            out[y * w * 4..(y + 1) * w * 4].copy_from_slice(row);
        }
        Ok(Arc::new(VideoFrame::rgba8(w as u32, h as u32, out).with_pts(f.pts)))
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.audio_from.as_ref().unwrap_or(&self.proxy).audio(start, frames, sample_rate)
    }
    fn audio_info(&self) -> Option<&filmcraft_media::AudioStreamInfo> {
        self.audio_from.as_ref().unwrap_or(&self.proxy).audio_info()
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.audio_from.as_ref().unwrap_or(&self.proxy).audio_stream(stream, start, frames, sample_rate)
    }
}

/// A media item's picture from its sharper copy (Upscale and Restore): the copy's frames, asked
/// for at the scale relative to its own size, so a request at 1 is the item's size and one at
/// up to [`MediaSource::max_scale`] (the copy's size over the item's) has the copy's detail; the
/// original's info (the item keeps its size), sound and sphere.
pub struct SharperSource {
    pub sharp: SharedSource,
    pub original: SharedSource,
    pub info: MediaInfo,
}

impl SharperSource {
    /// How many times as large as the item the copy is (at least 1).
    fn factor(&self) -> f32 {
        let item = self.info.video.as_ref().map_or(1, |v| v.width.max(1));
        let sharp = self.sharp.info().video.as_ref().map_or(item, |v| v.width);
        (sharp as f32 / item as f32).clamp(1.0, 8.0)
    }
    fn request(&self, req: FrameRequest) -> FrameRequest {
        let s = if req.scale.is_finite() { req.scale } else { 1.0 };
        FrameRequest { time: req.time, scale: (s / self.factor()).clamp(1.0 / 512.0, 1.0) }
    }
}

impl MediaSource for SharperSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        self.sharp.video_frame(self.request(req))
    }
    fn plain_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        self.sharp.plain_frame(self.request(req))
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.original.audio(start, frames, sample_rate)
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.original.audio_stream(stream, start, frames, sample_rate)
    }
    fn reel(&self) -> Option<String> {
        self.original.reel()
    }
    fn spherical(&self) -> Option<filmcraft_media::Spherical> {
        self.original.spherical()
    }
    fn spherical_by(&self, lens: LensModel) -> Option<filmcraft_media::Spherical> {
        self.original.spherical_by(lens)
    }
    fn max_scale(&self) -> f32 {
        self.factor()
    }
    fn raw_info(&self) -> Option<RawInfo> {
        self.original.raw_info()
    }
}

/// A media item's picture with frames made between its frames (Smooth Slow Motion): inside its
/// range the copy's frames (`factor` times as many, its time 0 at the media's `start`), outside it
/// the original's; the original's info (the item keeps its rate), sound and sphere.
pub struct FinerSource {
    pub fine: SharedSource,
    pub original: SharedSource,
    pub info: MediaInfo,
    pub start: Tick,
    pub end: Tick,
    pub factor: u32,
}

impl FinerSource {
    fn inside(&self, req: FrameRequest) -> Option<FrameRequest> {
        (req.time >= self.start && req.time < self.end).then(|| FrameRequest { time: req.time - self.start, scale: req.scale })
    }
}

impl MediaSource for FinerSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        match self.inside(req) {
            Some(r) => self.fine.video_frame(r).or_else(|_| self.original.video_frame(req)),
            None => self.original.video_frame(req),
        }
    }
    fn plain_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        match self.inside(req) {
            Some(r) => self.fine.plain_frame(r).or_else(|_| self.original.plain_frame(req)),
            None => self.original.plain_frame(req),
        }
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.original.audio(start, frames, sample_rate)
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.original.audio_stream(stream, start, frames, sample_rate)
    }
    fn reel(&self) -> Option<String> {
        self.original.reel()
    }
    fn spherical(&self) -> Option<filmcraft_media::Spherical> {
        self.original.spherical()
    }
    fn spherical_by(&self, lens: LensModel) -> Option<filmcraft_media::Spherical> {
        self.original.spherical_by(lens)
    }
    fn time_detail(&self) -> u32 {
        self.factor.clamp(1, 16)
    }
    fn raw_info(&self) -> Option<RawInfo> {
        self.original.raw_info()
    }
}

/// A media item's sound with the room's echo taken out (Remove Room Echo): inside its range the
/// copy's sound (its time 0 at the media's `start`), outside it the original's; the original's
/// info and picture.
pub struct EchoFreeSource {
    pub copy: SharedSource,
    pub original: SharedSource,
    pub info: MediaInfo,
    pub start: Tick,
    pub end: Tick,
}

impl MediaSource for EchoFreeSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        self.original.video_frame(req)
    }
    fn plain_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        self.original.plain_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.audio_stream(0, start, frames, sample_rate)
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        let rate = i64::from(sample_rate.max(1));
        let (s0, s1) = (self.start.to_units_floor(rate), self.end.to_units_floor(rate));
        let end = start.saturating_add(frames as i64);
        if end <= s0 || start >= s1 {
            return self.original.audio_stream(stream, start, frames, sample_rate);
        }
        // the copy where it covers the request, the original either side
        let (a, b) = (start.max(s0), end.min(s1));
        let inside = self.copy.audio(a - s0, (b - a) as usize, sample_rate)?;
        if a == start && b == end {
            return Ok(inside);
        }
        let mut out = self.original.audio_stream(stream, start, frames, sample_rate)?;
        let off = (a - start) as usize;
        for (o, c) in out.channels.iter_mut().zip(&inside.channels) {
            for (x, y) in o.iter_mut().skip(off).zip(c) {
                *x = *y;
            }
        }
        Ok(out)
    }
    fn reel(&self) -> Option<String> {
        self.original.reel()
    }
    fn spherical(&self) -> Option<filmcraft_media::Spherical> {
        self.original.spherical()
    }
    fn spherical_by(&self, lens: LensModel) -> Option<filmcraft_media::Spherical> {
        self.original.spherical_by(lens)
    }
    fn raw_info(&self) -> Option<RawInfo> {
        self.original.raw_info()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::ItemKind;

    /// A host whose whole-file read fails: opening must go through the reader.
    struct ReaderOnly(Arc<[u8]>);
    impl Services for ReaderOnly {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::Error::other(format!("{path}: read whole")))
        }
        fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
        fn reader(&self, _path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
            Some(Ok(Arc::new(filmcraft_media::reader::MemReader(self.0.clone()))))
        }
    }

    /// Runs `frame` as an export renders a batch (several frames at once on a rayon pool) in many
    /// rounds, and says whether they all came back.
    fn batches_finish<T: Send + Sync + 'static>(source: impl Fn() -> T + Send + 'static, frame: impl Fn(&T) + Send + Sync + 'static) -> bool {
        let (tx, rx) = std::sync::mpsc::channel();
        // left behind when the frames wait for each other, so the test fails instead of hanging
        std::thread::spawn(move || {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
            for _ in 0..64 {
                let source = source();
                pool.in_place_scope(|scope| {
                    for _ in 0..16 {
                        scope.spawn(|_| frame(&source));
                    }
                });
            }
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(120)).is_ok()
    }

    /// The slate of offline media is drawn on several threads: a job's frames that ask for it at the
    /// same moment never wait for each other for good (upstream FilmCraft #7166).
    #[test]
    fn frames_rendered_together_all_show_the_slate() {
        let mut info =
            GeneratorSource::new(filmcraft_media::Generator::ColorMatte { color: [0.0; 4] }, 640, 360, Default::default(), filmcraft_time::Tick(100))
                .info()
                .clone();
        info.name = "a.mov".into();
        let slate = move || SlateSource::new(info.clone(), "a.mov", OfflineReason::Missing);
        let finished = batches_finish(slate, |slate| {
            let f = slate.video_frame(FrameRequest { time: filmcraft_time::Tick::ZERO, scale: 1.0 }).unwrap();
            assert_eq!((f.width, f.height), (640, 360));
        });
        assert!(finished, "the frames wait for each other");
    }

    #[test]
    fn cyclic_subclips_do_not_recurse_in_media_or_rendering() {
        let mut project = Project::new("damaged references");
        let a = project.add_item(
            "A",
            filmcraft_project::Label::Iris,
            ItemKind::Subclip {
                parent: ItemId(999),
                range: filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, filmcraft_time::Tick(1000)),
                restrict_trims: false,
            },
            None,
        );
        let b = project.add_item(
            "B",
            filmcraft_project::Label::Iris,
            ItemKind::Subclip {
                parent: a,
                range: filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, filmcraft_time::Tick(1000)),
                restrict_trims: false,
            },
            None,
        );
        let pool = MediaPool::default();
        for parent in [a, b] {
            let ItemKind::Subclip { parent: reference, .. } = &mut project.item_mut(a).unwrap().kind else { panic!() };
            *reference = parent;
            assert!(pool.source_for(&project, a, &crate::FsServices).is_none());
            assert!(pool.full_res_source(&project, a, &crate::FsServices).is_none());
            assert!(crate::media_duration(&project, &pool, a).is_none());
            assert!(filmcraft_render::source_size(&project, a).is_none());
            assert!(project.resolve_media(a).is_none());
            assert!(filmcraft_render::colorman::override_of(&project, a).is_none());
            assert!(filmcraft_render::colorman::source_peak_nits(&project, a).is_none());
            assert!(crate::sync::project_clip(&project, a).is_none());
            let mut session = crate::Session { project: Arc::new(project.clone()), ..Default::default() };
            session.state.project_selection = vec![a];
            assert!(!session.is_enabled("file.mediaProperties"));
            assert!(session.execute("transcript.generate", serde_json::json!({"items":[a.0]})).is_err());
        }
    }

    /// A host that counts the files it opens and takes its time doing so (as a large file's index
    /// does), so that callers asking at once all arrive while the first is still opening.
    struct SlowFiles {
        bytes: Arc<[u8]>,
        opened: std::sync::atomic::AtomicUsize,
    }
    impl Services for SlowFiles {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::Error::other(format!("{path}: read whole")))
        }
        fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
        fn reader(&self, _path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
            self.opened.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(50));
            Some(Ok(Arc::new(filmcraft_media::reader::MemReader(self.bytes.clone()))))
        }
    }

    /// The frames of an export render in parallel: the first batch of a clip asked for its source
    /// sixteen times at once, and each caller went on with a source of its own (its own decoder
    /// and frame cache, a seek from the keyframe each). Callers asking at once share one source.
    #[test]
    fn callers_asking_at_once_share_one_source() {
        let wav: Arc<[u8]> = filmcraft_media::wav::write_wav16(&vec![0.25; 4800], 2, 48_000).into();
        let probe = MediaPool::default().open_file("a.wav", &ReaderOnly(wav.clone())).unwrap();
        let mut project = Project::new("parallel");
        let mut items = Vec::new();
        for name in ["a.wav", "b.wav"] {
            let clip = MediaClip {
                media: MediaRef::File { path: format!("/media/{name}") },
                info: probe.info().clone(),
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                identity: None,
            };
            items.push(project.add_item(name, filmcraft_project::Label::Iris, ItemKind::Media(clip), None));
        }
        let pool = MediaPool::default();
        let host = SlowFiles { bytes: wav, opened: Default::default() };
        let callers = 16;
        let barrier = std::sync::Barrier::new(callers);
        let got: Vec<(ItemId, SharedSource)> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..callers)
                .map(|n| {
                    let (pool, project, host, barrier) = (&pool, &project, &host, &barrier);
                    let item = items[n % 2];
                    s.spawn(move || {
                        barrier.wait();
                        (item, pool.full_res_source(project, item, host).expect("a source"))
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(host.opened.load(Ordering::SeqCst) >= 2);
        for item in items {
            let kept = pool.cached(item).unwrap();
            assert!(got.iter().filter(|(i, _)| *i == item).all(|(_, s)| Arc::ptr_eq(s, &kept)), "every caller got the kept source");
        }
        // asked again later: the kept source, nothing opened
        let opened = host.opened.load(Ordering::SeqCst);
        assert!(Arc::ptr_eq(&pool.full_res_source(&project, got[0].0, &host).unwrap(), &pool.cached(got[0].0).unwrap()));
        assert_eq!(host.opened.load(Ordering::SeqCst), opened);
    }

    /// The combined lookup hands back the very source the pool keeps for the item, with an origin
    /// naming the file that supplies its sound; a relink (to a file of the same size), a missing
    /// file, Make Offline and a proxy standing in each give another origin, so a waveform read
    /// from one is never shown for another (upstream 620899f6e, 3f3080fcc).
    #[test]
    fn source_and_origin_names_the_file_supplying_the_sound() {
        let dir = crate::media_test_util::tmp_dir("source-and-origin");
        let wav = filmcraft_media::wav::write_wav16(&[0.0, 0.5, -0.5, 0.25], 2, 48_000);
        let (a, b) = (dir.join("a.wav"), dir.join("b.wav"));
        std::fs::write(&a, &wav).unwrap();
        std::fs::write(&b, &wav).unwrap();
        let (a, b) = (a.to_string_lossy().into_owned(), b.to_string_lossy().into_owned());
        let mut s = crate::Session::default();
        let r = s.execute("file.import", serde_json::json!({"paths": [a]})).unwrap();
        let item = ItemId(r["items"][0].as_u64().unwrap());
        let origin_of = |s: &crate::Session| s.media.source_and_origin(&s.project, item, &*s.services);
        let (src, first) = origin_of(&s).expect("the imported file opens");
        assert!(Arc::ptr_eq(&src, &s.media.source_for(&s.project, item, &*s.services).unwrap()), "the pool's kept source");
        assert_eq!((first.root, first.read.as_str(), first.offline), (item, format!("file:{a}").as_str(), false));

        let set = |s: &mut crate::Session, f: &dyn Fn(&mut MediaClip)| f(Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap());
        set(&mut s, &|m| m.media = MediaRef::File { path: b.clone() });
        let relinked = origin_of(&s).unwrap().1;
        assert_eq!(relinked.read, format!("file:{b}"));
        assert!(!relinked.offline && relinked != first);

        let gone = dir.join("gone.wav").to_string_lossy().into_owned();
        set(&mut s, &|m| m.media = MediaRef::File { path: gone.clone() });
        assert!(origin_of(&s).unwrap().1.offline, "a missing file is offline: its source is a silent slate");

        set(&mut s, &|m| {
            m.media = MediaRef::File { path: a.clone() };
            m.offline = true;
        });
        assert!(origin_of(&s).unwrap().1.offline, "made offline");

        set(&mut s, &|m| {
            m.offline = false;
            m.proxy = Some(MediaRef::File { path: b.clone() });
        });
        assert_eq!(origin_of(&s).unwrap().1, first, "proxies off: the original again");
        s.media.set_use_proxies(true);
        let proxied = origin_of(&s).unwrap().1;
        assert_eq!(proxied.read, format!("proxy:{b}"));
        assert!(!proxied.offline);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_file_prefers_the_hosts_reader() {
        let wav = filmcraft_media::wav::write_wav16(&[0.0, 0.5, -0.5, 0.25], 2, 48_000);
        let s = MediaPool::default().open_file("a.wav", &ReaderOnly(wav.into())).unwrap();
        assert!(s.info().has_audio());
    }

    /// The desktop host reads media in place instead of loading every clip into memory.
    #[cfg(any(unix, windows))]
    #[test]
    fn fs_services_open_media_through_a_file_reader() {
        let dir = std::env::temp_dir().join(format!("filmcraft-pool-reader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.wav");
        let wav = filmcraft_media::wav::write_wav16(&[0.0, 0.5, -0.5, 0.25], 2, 48_000);
        std::fs::write(&path, &wav).unwrap();
        let p = path.to_string_lossy().to_string();
        let r = crate::FsServices.reader(&p).expect("a reader").unwrap();
        assert_eq!(r.len(), wav.len() as u64);
        assert!(MediaPool::default().open_file(&p, &crate::FsServices).unwrap().info().has_audio());
        let missing = dir.join("missing.wav").to_string_lossy().to_string();
        assert!(matches!(MediaPool::default().open_file(&missing, &crate::FsServices), Err(MediaError::Offline(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file whose first frame decodes and whose later frames need a decoder FilmCraft lacks.
    struct PartlyDecodable(MediaInfo);
    impl MediaSource for PartlyDecodable {
        fn info(&self) -> &MediaInfo {
            &self.0
        }
        fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
            match req.time.0 {
                0 => Ok(Arc::new(VideoFrame::rgba8(2, 2, vec![7; 16]))),
                1 => Err(MediaError::Decode("damaged slice".into())),
                _ => Err(MediaError::Unsupported("H.264: field pictures".into())),
            }
        }
        fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
            Ok(AudioBuffer::silence(sample_rate, 3, frames))
        }
    }

    /// #626: frames the decoder does not support show the unreadable slate (not nothing) and the
    /// item says why; decodable frames, damaged ones and the sound are left alone.
    #[test]
    fn undecodable_frames_show_the_unreadable_slate() {
        let info = GeneratorSource::new(filmcraft_media::Generator::ColorMatte { color: [0.0; 4] }, 16, 8, Default::default(), filmcraft_time::Tick(100))
            .info()
            .clone();
        let pool = MediaPool::default();
        let item = ItemId(1);
        pool.insert_file(item, "/media/cam/a.mov", Arc::new(PartlyDecodable(info)));
        let src = pool.cached(item).unwrap();
        let at = |t| src.video_frame(FrameRequest { time: filmcraft_time::Tick(t), scale: 1.0 });
        assert_eq!(at(0).unwrap().to_rgba8(), vec![7; 16]);
        assert!(matches!(at(1), Err(MediaError::Decode(_))));
        assert!(pool.offline_status(item).is_none(), "nothing unsupported yet");
        let f = at(2).unwrap();
        assert_eq!((f.width, f.height), (16, 8));
        assert_eq!(f.to_rgba8(), filmcraft_render::offline::slate_rgba8(16, 8, "a.mov", OfflineReason::Unreadable));
        let st = pool.offline_status(item).unwrap();
        assert_eq!((st.reason, st.path.as_str(), st.error.as_str()), (OfflineReason::Unreadable, "/media/cam/a.mov", "H.264: field pictures"));
        assert_eq!(src.audio(0, 4, 48_000).unwrap().channels.len(), 3);
        // linking the item to another file forgets the reason
        pool.insert_file(item, "/media/cam/b.mov", src.clone());
        assert!(pool.offline_status(item).is_none());
    }

    /// A source whose video decodes (`OK`) or fails as its mode says, switchable at run time.
    struct Flaky(MediaInfo, std::sync::atomic::AtomicU8);
    const OK: u8 = 0;
    const DAMAGED: u8 = 1;
    const IO: u8 = 2;
    const LOADING: u8 = 3;
    const CANCELLED: u8 = 4;
    const NO_VIDEO: u8 = 5;
    impl Flaky {
        fn set(&self, mode: u8) {
            self.1.store(mode, Ordering::Relaxed);
        }
    }
    impl MediaSource for Flaky {
        fn info(&self) -> &MediaInfo {
            &self.0
        }
        fn video_frame(&self, _: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
            Err(match self.1.load(Ordering::Relaxed) {
                OK => return Ok(Arc::new(VideoFrame::rgba8(2, 2, vec![7; 16]))),
                DAMAGED => MediaError::Decode("damaged slice".into()),
                IO => MediaError::Io("short read".into()),
                LOADING => {
                    // as the web build's WebCodecs / Blob sources do
                    filmcraft_media::pending::mark();
                    MediaError::Decode("still decoding".into())
                }
                CANCELLED => MediaError::Cancelled,
                _ => MediaError::NoStream("video"),
            })
        }
        fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
            Ok(AudioBuffer::silence(sample_rate, 1, frames))
        }
        fn reel(&self) -> Option<String> {
            Some("A001".into())
        }
    }

    fn flaky() -> (MediaPool, ItemId, Arc<Flaky>) {
        let info = GeneratorSource::new(filmcraft_media::Generator::ColorMatte { color: [0.0; 4] }, 16, 8, Default::default(), filmcraft_time::Tick(100))
            .info()
            .clone();
        (MediaPool::default(), ItemId(1), Arc::new(Flaky(info, Default::default())))
    }

    fn frame(src: &SharedSource) -> filmcraft_media::Result<Arc<VideoFrame>> {
        src.video_frame(FrameRequest { time: filmcraft_time::Tick(0), scale: 1.0 })
    }

    fn is_slate(r: &filmcraft_media::Result<Arc<VideoFrame>>, name: &str) -> bool {
        r.as_ref().is_ok_and(|f| f.to_rgba8() == filmcraft_render::offline::slate_rgba8(16, 8, name, OfflineReason::Unreadable))
    }

    /// #626 follow-up to #762: a damaged file (frames failing again and again) shows the
    /// unreadable slate in the monitors; one failure does not, and a decoded frame clears it.
    #[test]
    fn monitors_show_the_slate_for_persistently_failing_frames_only() {
        let (pool, item, src) = flaky();
        let name = src.info().name.clone();
        let mon = pool.monitor_source(item, src.clone());
        for mode in [DAMAGED, IO] {
            src.set(mode);
            for _ in 1..DAMAGED_AFTER {
                assert!(frame(&mon).is_err(), "a transient failure stays as it was");
            }
            assert!(is_slate(&frame(&mon), &name), "persistent failure shows the slate");
            assert!(is_slate(&frame(&mon), &name));
            // recovery clears it, and one failure after that is transient again
            src.set(OK);
            assert_eq!(frame(&mon).unwrap().to_rgba8(), vec![7; 16]);
            src.set(DAMAGED);
            assert!(frame(&mon).is_err());
            src.set(OK);
            assert!(frame(&mon).is_ok());
        }
        // cancellation and absent video never become the slate
        for mode in [CANCELLED, NO_VIDEO] {
            src.set(mode);
            for _ in 0..DAMAGED_AFTER * 2 {
                assert!(frame(&mon).is_err());
            }
        }
    }

    /// Pictures still on their way (the web build's pending reads) never count as damage.
    #[test]
    fn still_decoding_frames_never_show_the_slate() {
        let (pool, item, src) = flaky();
        let mon = pool.monitor_source(item, src.clone());
        src.set(LOADING);
        for _ in 0..DAMAGED_AFTER * 4 {
            assert!(frame(&mon).is_err());
            assert!(filmcraft_media::pending::take());
        }
        // and they do not interrupt a run of real failures either way: a following damaged frame
        // is still only the first
        src.set(DAMAGED);
        assert!(frame(&mon).is_err());
    }

    /// The monitors asked a media's upscaled copy for its pictures through a wrapper that said it
    /// had no more detail than the media.
    #[test]
    fn a_monitors_source_keeps_a_stand_ins_detail() {
        let (pool, item, src) = flaky();
        let small: SharedSource = src;
        let info = small.info().clone();
        let big = GeneratorSource::new(filmcraft_media::Generator::ColorMatte { color: [0.0; 4] }, 64, 32, Default::default(), filmcraft_time::Tick(100));
        let sharper = SharperSource { sharp: Arc::new(big), original: small.clone(), info: info.clone() };
        assert_eq!(pool.monitor_source(item, Arc::new(sharper)).max_scale(), 4.0);
        let finer = FinerSource { fine: small.clone(), original: small, info, start: Tick(0), end: Tick(100), factor: 3 };
        assert_eq!(pool.monitor_source(item, Arc::new(finer)).time_detail(), 3);
    }

    /// Whatever stands for a file names its reel as the file does.
    #[test]
    fn every_stand_in_names_the_files_reel() {
        let (pool, item, src) = flaky();
        pool.insert_file(item, "/media/a.mov", src.clone());
        let original: SharedSource = src;
        let info = original.info().clone();
        let (start, end) = (Tick(0), Tick(100));
        let stand_ins: [(&str, SharedSource); 6] = [
            ("the pool's", pool.cached(item).unwrap()),
            ("a monitor's", pool.monitor_source(item, original.clone())),
            ("an export's", Watched::new(original.clone(), Default::default())),
            ("a sharper", Arc::new(SharperSource { sharp: original.clone(), original: original.clone(), info: info.clone() })),
            ("a finer", Arc::new(FinerSource { fine: original.clone(), original: original.clone(), info: info.clone(), start, end, factor: 2 })),
            ("an echo-free", Arc::new(EchoFreeSource { copy: original.clone(), original: original.clone(), info, start, end })),
        ];
        for (what, s) in stand_ins {
            assert_eq!(s.reel().as_deref(), Some("A001"), "{what}");
        }
    }

    /// Exports read the pool's own sources: a damaged file never burns the slate into them,
    /// however often the monitors have shown it.
    #[test]
    fn export_sources_never_show_the_damaged_slate() {
        let (pool, item, src) = flaky();
        let name = src.info().name.clone();
        pool.insert(item, src.clone());
        let mon = pool.monitor_source(item, pool.cached(item).unwrap());
        src.set(DAMAGED);
        for _ in 0..DAMAGED_AFTER {
            let _ = frame(&mon);
        }
        assert!(is_slate(&frame(&mon), &name));
        let export = pool.cached(item).unwrap();
        for _ in 0..DAMAGED_AFTER * 2 {
            assert!(matches!(frame(&export), Err(MediaError::Decode(_))));
        }
    }

    /// #626 end to end: an H.264 profile FilmCraft does not decode yet (4:4:4) imports and shows
    /// the unreadable slate with the decoder's reason, instead of a black picture.
    #[test]
    fn ffmpeg_unsupported_h264_profile_shows_the_unreadable_slate() {
        let Some(ffmpeg) = filmcraft_testkit::oracle::ffmpeg_or_skip("media_pool") else { return };
        let path = filmcraft_testkit::fixtures_dir("engine/media_pool").join("h264_444_64x32.mp4");
        let Some(path) = filmcraft_testkit::fixtures::generate(&path, |tmp| {
            std::process::Command::new(&ffmpeg)
                .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=64x32:rate=24:duration=0.5"])
                .args(["-c:v", "libx264", "-preset", "fast", "-pix_fmt", "yuv444p"])
                .arg(tmp)
                .status()
                .is_ok_and(|s| s.success())
        }) else {
            return;
        };
        let mut s = crate::Session::default();
        let r = s.execute("file.import", serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
        let item = ItemId(r["items"][0].as_u64().unwrap());
        let src = s.media.source_for(&s.project, item, &*s.services).unwrap();
        let f = src.video_frame(FrameRequest { time: filmcraft_time::Tick::ZERO, scale: 1.0 }).unwrap();
        assert_eq!(f.to_rgba8(), filmcraft_render::offline::slate_rgba8(64, 32, "h264_444_64x32.mp4", OfflineReason::Unreadable));
        let st = s.media.offline_status(item).unwrap();
        assert_eq!(st.reason, OfflineReason::Unreadable);
        assert!(st.error.contains("H.264") && st.error.contains("chroma_format_idc 3"), "{}", st.error);
    }
}
