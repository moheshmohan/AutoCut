//! The font database: bundled fonts (always available, also on the web), the optional
//! [`CRAFT_FONTS`] (present when built with `CRAFT_FONTS_DIR`, also on the web) plus fonts
//! discovered by [`FontSource`]s (system font folders on native platforms).
//!
//! Faces are addressed by [`FaceId`] (an index that never changes for the life of the process).
//! [`resolve`] maps a family + style name (as stored in projects) to a face and the synthetic
//! bold/italic needed when the family lacks that style. Unknown families fall back to Inter.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};

use skrifa::instance::{LocationRef, Size};
use skrifa::{FontRef, MetadataProvider};

use crate::sfnt::{FaceNames, read_faces, read_faces_bytes};

/// Bundled fonts (SIL OFL 1.1; see `assets/fonts/*.attribution` and ATTRIBUTION.md).
pub static INTER_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
pub static INTER_MEDIUM: &[u8] = include_bytes!("../../../assets/fonts/Inter-Medium.ttf");
pub static INTER_SEMIBOLD: &[u8] = include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf");
pub static INTER_BOLD: &[u8] = include_bytes!("../../../assets/fonts/Inter-Bold.ttf");
pub static INTER_ITALIC: &[u8] = include_bytes!("../../../assets/fonts/Inter-Italic.ttf");
pub static JETBRAINS_MONO_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");
pub static NOTO_SERIF_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/NotoSerif-Regular.ttf");

/// A font from the optional craft-fonts build input (empty unless built with `CRAFT_FONTS_DIR`; see
/// `build.rs` and storytold/craft-fonts `docs/integration.md`).
pub struct CraftFont {
    pub family: &'static str,
    pub style: &'static str,
    /// ISO 15924 scripts the font is for, e.g. `"Jpan"`.
    pub scripts: &'static [&'static str],
    pub bytes: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/craft_fonts.rs"));

/// The craft-fonts entries for Japanese (`Jpan`), in [`CRAFT_FONTS`] order. Empty when the app was
/// built without craft-fonts.
pub fn craft_japanese() -> impl Iterator<Item = &'static CraftFont> {
    CRAFT_FONTS.iter().filter(|f| f.scripts.contains(&"Jpan"))
}

/// Origin of faces registered from [`CRAFT_FONTS`].
pub const CRAFT_ORIGIN: &str = "craft-fonts";

/// The default family for new text.
pub const DEFAULT_FAMILY: &str = "Inter";

/// Index of a face in the database.
pub type FaceId = usize;

/// Where a face's bytes come from.
#[derive(Clone, Debug)]
pub enum FaceData {
    Static(&'static [u8]),
    Shared(Arc<Vec<u8>>),
    /// A file read on first use.
    File(PathBuf),
}

/// Description of a face offered by a [`FontSource`].
#[derive(Clone, Debug)]
pub struct FaceInfo {
    pub family: String,
    pub style: String,
    pub weight: u16,
    pub italic: bool,
    pub index: u32,
    pub data: FaceData,
    /// "bundled", "system", …
    pub origin: &'static str,
}

/// Something that can list fonts (system folders, a web font picker, a project's font folder…).
pub trait FontSource: Send + Sync {
    fn faces(&self) -> Vec<FaceInfo>;
}

/// Scans font folders on disk (reading only name tables). Native only; on the web there are no
/// folders and the scan finds nothing.
pub struct DirectorySource {
    pub dirs: Vec<PathBuf>,
}

impl DirectorySource {
    /// The platform's standard font folders.
    pub fn system() -> Self {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if cfg!(target_os = "macos") {
            dirs.extend(["/System/Library/Fonts", "/Library/Fonts"].map(PathBuf::from));
            if let Some(h) = &home {
                dirs.push(h.join("Library/Fonts"));
            }
        } else if cfg!(windows) {
            let win = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
            dirs.push(win.join("Fonts"));
            if let Some(l) = std::env::var_os("LOCALAPPDATA") {
                dirs.push(PathBuf::from(l).join("Microsoft\\Windows\\Fonts"));
            }
        } else if cfg!(unix) && !cfg!(target_arch = "wasm32") {
            dirs.extend(["/usr/share/fonts", "/usr/local/share/fonts"].map(PathBuf::from));
            if let Some(h) = &home {
                dirs.push(h.join(".local/share/fonts"));
                dirs.push(h.join(".fonts"));
            }
        }
        Self { dirs }
    }
}

fn walk(dir: &std::path::Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(file_type) = e.file_type() else { continue };
        // Font discovery is bounded to the configured folders: never follow a symlinked folder
        // into a loop or an unrelated tree. Symlinked font files (NixOS, home-manager, Debian
        // alternatives) still count.
        let is_file = if file_type.is_symlink() { std::fs::metadata(&p).is_ok_and(|m| m.is_file()) } else { file_type.is_file() };
        if file_type.is_dir() {
            if depth < 4 {
                walk(&p, depth + 1, out);
            }
        } else if is_file && p.extension().and_then(|x| x.to_str()).is_some_and(|x| matches!(x.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc")) {
            out.push(p);
        }
    }
}

#[cfg(all(test, unix))]
mod directory_tests {
    use super::walk;

    /// A font file swapped for a FIFO after the folder walk checked it (craft-libs 721402eb09,
    /// e62cbd08de): the scan and a face's load opened it with a blocking open, which waits for a
    /// writer forever. Both now skip it at once. The work runs on a thread with a deadline, so
    /// without the fix the test fails at the deadline instead of hanging.
    #[test]
    fn a_font_file_swapped_for_a_fifo_does_not_hang_the_scan_or_a_load() {
        use std::sync::mpsc;
        use std::time::Duration;

        let root = tempfile::tempdir().unwrap();
        let fifo = root.path().join("swapped.ttf");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success());
        assert!(made, "mkfifo made the FIFO");
        let (tx, rx) = mpsc::channel();
        let path = fifo.clone();
        // (A thread still blocked at the deadline is left behind; the test has failed by then.)
        std::thread::spawn(move || {
            let faces = super::faces_of_files(vec![path.clone()]).len();
            let loaded = super::read_capped(&path, 1 << 20).is_ok();
            let _ = tx.send((faces, loaded));
        });
        let got = rx.recv_timeout(Duration::from_secs(20));
        assert_eq!(got, Ok((0, false)), "the scan and the load skip the FIFO without waiting for a writer");
        // a regular font file next to it still opens
        let font = root.path().join("inter.ttf");
        std::fs::write(&font, super::INTER_REGULAR).unwrap();
        assert!(!super::faces_of_files(vec![font.clone()]).is_empty());
        assert!(super::read_capped(&font, super::MAX_FONT_FILE_BYTES).is_ok());
    }

    #[test]
    fn directory_source_does_not_follow_symlinked_font_trees() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let configured = root.path().join("configured");
        let foreign = root.path().join("foreign");
        std::fs::create_dir_all(&configured).unwrap();
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(configured.join("inside.ttf"), b"").unwrap();
        std::fs::write(foreign.join("outside.ttf"), b"").unwrap();
        symlink(&foreign, configured.join("loop")).unwrap();
        symlink(foreign.join("outside.ttf"), configured.join("linked.ttf")).unwrap();

        let mut found = Vec::new();
        walk(&configured, 0, &mut found);
        found.sort();
        assert_eq!(found, vec![configured.join("inside.ttf"), configured.join("linked.ttf")]);
    }
}

impl FontSource for DirectorySource {
    fn faces(&self) -> Vec<FaceInfo> {
        let mut files = Vec::new();
        for d in &self.dirs {
            walk(d, 0, &mut files);
        }
        files.sort();
        faces_of_files(files)
    }
}

/// The faces of the font files a walk found. A path that names something other than a regular
/// file by now (a FIFO swapped in after the walk's check) is skipped without waiting for a writer.
fn faces_of_files(files: Vec<PathBuf>) -> Vec<FaceInfo> {
    let mut out = Vec::new();
    for f in files {
        let Ok(mut file) = open_font_file(&f) else { continue };
        for n in read_faces(&mut file) {
            out.push(info_from(n, FaceData::File(f.clone()), "system"));
        }
    }
    out
}

/// Opens `path` for reading when it names a regular file. Anything else (a FIFO swapped in for a
/// font file after the folder walk checked it, a device) is not a font: the open does not wait
/// for a writer, and the result is an error.
fn open_font_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let file = open_nonblocking(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(file)
}

/// Opens `path` for reading without blocking on a FIFO (`O_NONBLOCK`; it changes nothing for a
/// regular file). `O_NONBLOCK` has no std constant (no libc dependency here): it is 0o4000 on most
/// Linux targets, 0x80 on Linux MIPS and on Haiku, 0x4000 on Linux SPARC and 4 on the BSD family,
/// and the open stays a plain one on any other target.
fn open_nonblocking(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(all(
            any(target_os = "linux", target_os = "android"),
            any(target_arch = "mips", target_arch = "mips32r6", target_arch = "mips64", target_arch = "mips64r6")
        ))]
        o.custom_flags(0x80);
        #[cfg(target_os = "haiku")]
        o.custom_flags(0x80);
        #[cfg(all(any(target_os = "linux", target_os = "android"), any(target_arch = "sparc", target_arch = "sparc64")))]
        o.custom_flags(0x4000);
        #[cfg(all(
            any(target_os = "linux", target_os = "android"),
            not(any(
                target_arch = "mips",
                target_arch = "mips32r6",
                target_arch = "mips64",
                target_arch = "mips64r6",
                target_arch = "sparc",
                target_arch = "sparc64"
            ))
        ))]
        o.custom_flags(0o4000);
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd", target_os = "netbsd", target_os = "openbsd", target_os = "dragonfly"))]
        o.custom_flags(0x4);
    }
    o.open(path)
}

fn info_from(n: FaceNames, data: FaceData, origin: &'static str) -> FaceInfo {
    FaceInfo { family: n.family, style: n.style, weight: n.weight, italic: n.italic, index: n.index, data, origin }
}

/// A loaded (or loadable) face.
pub struct Face {
    pub id: FaceId,
    pub info: FaceInfo,
    bytes: OnceLock<Option<FaceBytes>>,
    shaper: OnceLock<harfrust::ShaperData>,
    /// Shaping plans built for this face, reused across runs with the same properties.
    pub(crate) plans: crate::plan_cache::ShapePlanCache,
}

#[derive(Clone)]
enum FaceBytes {
    Static(&'static [u8]),
    Shared(Arc<Vec<u8>>),
}

impl FaceBytes {
    fn get(&self) -> &[u8] {
        match self {
            FaceBytes::Static(b) => b,
            FaceBytes::Shared(b) => b,
        }
    }
}

/// Vertical metrics at a pixel size (all positive distances, y down from the baseline for the
/// underline position).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
    pub cap_height: f32,
    pub x_height: f32,
    pub underline_pos: f32,
    pub underline_thickness: f32,
}

/// Largest font file loaded: the biggest real font collections are a few hundred MB.
const MAX_FONT_FILE_BYTES: u64 = 512 << 20;

/// The bytes of the file at `path`, at most `max`. A size checked earlier can be stale (the file
/// may have grown since, or never been checked), so the read itself stops one byte past the limit,
/// and a longer file is an error. A path that names something other than a regular file now (a
/// FIFO) is an error too, and the open does not wait for a writer.
fn read_capped(path: &std::path::Path, max: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    open_font_file(path)?.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(std::io::Error::other(format!("font file is larger than {max} bytes")));
    }
    Ok(bytes)
}

impl Face {
    fn bytes(&self) -> Option<&[u8]> {
        self.bytes
            .get_or_init(|| match &self.info.data {
                FaceData::Static(b) => Some(FaceBytes::Static(b)),
                FaceData::Shared(b) => Some(FaceBytes::Shared(b.clone())),
                FaceData::File(p) => read_capped(p, MAX_FONT_FILE_BYTES).ok().map(|v| FaceBytes::Shared(Arc::new(v))),
            })
            .as_ref()
            .map(FaceBytes::get)
    }
    /// A copy of the font file's bytes (None if it is missing or unreadable).
    pub fn data(&self) -> Option<Vec<u8>> {
        self.bytes().map(<[u8]>::to_vec)
    }
    /// The parsed font (None if the file is missing or unreadable).
    pub fn font(&self) -> Option<FontRef<'_>> {
        FontRef::from_index(self.bytes()?, self.info.index).ok()
    }
    pub(crate) fn shaper_data(&self) -> Option<&harfrust::ShaperData> {
        let f = self.font()?;
        Some(self.shaper.get_or_init(|| harfrust::ShaperData::new(&f)))
    }
    pub fn units_per_em(&self) -> f32 {
        self.font().map(|f| f.metrics(Size::unscaled(), LocationRef::default()).units_per_em as f32).filter(|u| *u > 0.0).unwrap_or(1000.0)
    }
    /// Glyph for a character (None when the face does not cover it).
    pub fn glyph(&self, c: char) -> Option<u32> {
        self.font()?.charmap().map(c).map(|g| g.to_u32()).filter(|g| *g != 0)
    }
    pub fn has_char(&self, c: char) -> bool {
        self.glyph(c).is_some()
    }
    /// Whether the face covers every character of `text`. Unlike [`Face::has_char`], a face whose
    /// file is not loaded yet is read into a temporary buffer that is dropped afterwards, so
    /// probing many system faces does not keep every font file in memory.
    pub fn covers_text(&self, text: &str) -> bool {
        self.covers_text_within(text, MAX_FONT_FILE_BYTES)
    }
    /// [`Face::covers_text`], reading at most `max` bytes of a file not loaded yet (a longer file
    /// covers nothing).
    fn covers_text_within(&self, text: &str, max: u64) -> bool {
        if let (FaceData::File(p), None) = (&self.info.data, self.bytes.get()) {
            let Ok(data) = read_capped(p, max) else { return false };
            let Ok(font) = FontRef::from_index(&data, self.info.index) else { return false };
            let charmap = font.charmap();
            return text.chars().all(|c| charmap.map(c).is_some_and(|g| g.to_u32() != 0));
        }
        text.chars().all(|c| self.has_char(c))
    }
    /// Height of the glyph's vertical origin above its baseline, in pixels.
    /// OpenType VORG takes precedence; TrueType uses the ink top plus vmtx's top bearing.
    pub(crate) fn vertical_origin(&self, gid: u32, px: f32) -> Option<f32> {
        use skrifa::raw::TableProvider;
        let font = self.font()?;
        let glyph = skrifa::GlyphId::new(gid);
        let units = match font.vorg() {
            Ok(table) => f32::from(table.vertical_origin_y(glyph)),
            Err(_) => {
                let bounds = font.glyph_metrics(Size::unscaled(), LocationRef::default()).bounds(glyph)?;
                bounds.y_max + f32::from(font.vmtx().ok()?.side_bearing(glyph)?)
            }
        };
        let origin = units * px / self.units_per_em();
        (origin.is_finite() && origin.abs() < px * 4.0).then_some(origin)
    }

    pub fn metrics(&self, px: f32) -> VMetrics {
        let Some(f) = self.font() else {
            return VMetrics {
                ascent: px * 0.8,
                descent: px * 0.2,
                cap_height: px * 0.7,
                x_height: px * 0.5,
                underline_pos: px * 0.1,
                underline_thickness: px * 0.06,
                ..Default::default()
            };
        };
        let m = f.metrics(Size::new(px), LocationRef::default());
        VMetrics {
            ascent: m.ascent,
            descent: -m.descent,
            line_gap: m.leading,
            cap_height: m.cap_height.unwrap_or(m.ascent * 0.7),
            x_height: m.x_height.unwrap_or(m.ascent * 0.5),
            underline_pos: m.underline.map_or(px * 0.1, |u| -u.offset),
            underline_thickness: m.underline.map_or(px * 0.06, |u| u.thickness.max(px * 0.03)),
        }
    }
    /// Whether the face's GSUB offers an OpenType feature (e.g. `smcp`).
    pub fn has_feature(&self, tag: &[u8; 4]) -> bool {
        use skrifa::raw::TableProvider;
        let Some(f) = self.font() else { return false };
        let Ok(gsub) = f.gsub() else { return false };
        let Ok(list) = gsub.feature_list() else { return false };
        list.feature_records().iter().any(|r| r.feature_tag().to_be_bytes() == *tag)
    }
}

struct Db {
    faces: Vec<Arc<Face>>,
    scanned: bool,
}

fn db() -> &'static RwLock<Db> {
    static DB: OnceLock<RwLock<Db>> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = Db { faces: Vec::new(), scanned: false };
        for b in [INTER_REGULAR, INTER_MEDIUM, INTER_SEMIBOLD, INTER_BOLD, INTER_ITALIC, JETBRAINS_MONO_REGULAR, NOTO_SERIF_REGULAR] {
            for n in read_faces_bytes(b) {
                push(&mut db, info_from(n, FaceData::Static(b), "bundled"));
            }
        }
        // after the bundled faces, before anything a FontSource finds (a system copy of the same
        // family + style is then skipped as a duplicate)
        for f in CRAFT_FONTS {
            for n in read_faces_bytes(f.bytes) {
                push(&mut db, info_from(n, FaceData::Static(f.bytes), CRAFT_ORIGIN));
            }
        }
        RwLock::new(db)
    })
}

fn push(db: &mut Db, info: FaceInfo) -> FaceId {
    let id = db.faces.len();
    db.faces.push(Arc::new(Face { id, info, bytes: OnceLock::new(), shaper: OnceLock::new(), plans: Default::default() }));
    id
}

/// Add faces from a source (skipping family+style pairs already present). Returns how many were
/// added.
pub fn add_source(src: &dyn FontSource) -> usize {
    let faces = src.faces();
    let mut d = db().write().unwrap_or_else(|e| e.into_inner());
    let mut n = 0;
    for f in faces {
        let dup = d.faces.iter().any(|g| g.info.family.eq_ignore_ascii_case(&f.family) && g.info.style.eq_ignore_ascii_case(&f.style));
        if !dup {
            push(&mut d, f);
            n += 1;
        }
    }
    n
}

/// Register a font from memory (e.g. a font file the user picked on the web). Returns its faces.
pub fn add_font_data(data: Vec<u8>) -> Vec<FaceId> {
    let data = Arc::new(data);
    let names = read_faces_bytes(&data);
    let mut d = db().write().unwrap_or_else(|e| e.into_inner());
    names.into_iter().map(|n| push(&mut d, info_from(n, FaceData::Shared(data.clone()), "user"))).collect()
}

/// Scan the system font folders once (native only; a no-op on wasm). Returns the number of faces
/// added by this call.
pub fn scan_system() -> usize {
    // Held for the whole scan: a concurrent caller waits for the complete list instead of
    // returning early and resolving against a half-filled database.
    static SCAN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _scan = SCAN.lock().unwrap_or_else(|e| e.into_inner());
    if system_scanned() {
        return 0;
    }
    let n = if cfg!(target_arch = "wasm32") { 0 } else { add_source(&DirectorySource::system()) };
    db().write().unwrap_or_else(|e| e.into_inner()).scanned = true;
    n
}

pub fn system_scanned() -> bool {
    db().read().unwrap_or_else(|e| e.into_inner()).scanned
}

/// A face by id (unknown ids give the default face).
// The bundled faces are compiled in (`include_bytes!`) and registered when the database is
// created, so `faces` is never empty.
#[allow(clippy::expect_used)]
pub fn face(id: FaceId) -> Arc<Face> {
    let d = db().read().unwrap_or_else(|e| e.into_inner());
    d.faces.get(id).or_else(|| d.faces.first()).cloned().expect("bundled fonts present")
}

/// All faces (bundled first).
pub fn all_faces() -> Vec<Arc<Face>> {
    db().read().unwrap_or_else(|e| e.into_inner()).faces.clone()
}

/// Families with their style names, sorted by family; styles in weight order.
pub fn families() -> Vec<(String, Vec<String>)> {
    let mut m: std::collections::BTreeMap<String, Vec<(bool, u16, String)>> = Default::default();
    for f in all_faces() {
        let v = m.entry(f.info.family.clone()).or_default();
        if !v.iter().any(|(_, _, s)| s == &f.info.style) {
            v.push((f.info.italic, f.info.weight, f.info.style.clone()));
        }
    }
    m.into_iter()
        .map(|(k, mut v)| {
            v.sort();
            (k, v.into_iter().map(|(_, _, s)| s).collect())
        })
        .collect()
}

/// [`families`] for a font picker: scans the system fonts first (once), so the list taken on the
/// first opening already holds the installed families.
pub fn picker_families() -> Vec<(String, Vec<String>)> {
    scan_system();
    families()
}

/// The face chosen for a family/style request, plus synthetic emboldening / slant when the family
/// lacks a real bold / italic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Resolved {
    pub face: FaceId,
    pub synth_bold: bool,
    pub synth_italic: bool,
    /// The requested family was not found (Premiere shows such fonts as missing).
    pub missing: bool,
}

fn style_wants(style: &str) -> (u16, bool) {
    let s = style.to_ascii_lowercase().replace([' ', '-'], "");
    let italic = s.contains("italic") || s.contains("oblique");
    let w = if s.contains("thin") || s.contains("hairline") {
        100
    } else if s.contains("extralight") || s.contains("ultralight") {
        200
    } else if s.contains("light") {
        300
    } else if s.contains("medium") {
        500
    } else if s.contains("semibold") || s.contains("demibold") {
        600
    } else if s.contains("extrabold") || s.contains("ultrabold") {
        800
    } else if s.contains("black") || s.contains("heavy") {
        900
    } else if s.contains("bold") {
        700
    } else {
        400
    };
    (w, italic)
}

/// Resolve a family + style name. Family matching is case-insensitive; a style that the family
/// lacks picks the nearest weight and synthesises bold (≥ 600 requested, ≤ 500 found) or italic.
pub fn resolve(family: &str, style: &str) -> Resolved {
    resolve_with(family, style, system_scanned(), || {
        scan_system();
    })
}

/// [`resolve`] with the system scan's state and the scan itself passed in. A bundled (or
/// craft-fonts) family that lacks the style asked for scans the system before settling for the
/// nearest weight with a synthetic bold or italic: the system may have the real face installed.
fn resolve_with(family: &str, style: &str, scanned: bool, scan: impl FnOnce()) -> Resolved {
    if let Some((r, exact)) = resolve_in(family, style) {
        if exact || scanned || family.is_empty() {
            return r;
        }
        // A bundled family may ship only a subset of weights while the system has more installed.
        scan();
        return resolve_in(family, style).map_or(r, |(r2, _)| r2);
    }
    if !scanned && !family.is_empty() && !family.eq_ignore_ascii_case(DEFAULT_FAMILY) {
        scan();
        if let Some((r, _)) = resolve_in(family, style) {
            return r;
        }
    }
    let mut r = resolve_in(DEFAULT_FAMILY, style).map_or(Resolved { face: 0, synth_bold: false, synth_italic: false, missing: true }, |(r, _)| r);
    r.missing = !family.is_empty() && !family.eq_ignore_ascii_case(DEFAULT_FAMILY);
    r
}

/// The face of `family` for `style`, and whether it is the style itself (by name, or by weight and
/// slant) rather than the nearest one.
fn resolve_in(family: &str, style: &str) -> Option<(Resolved, bool)> {
    let faces = all_faces();
    let fam: Vec<&Arc<Face>> = faces.iter().filter(|f| f.info.family.eq_ignore_ascii_case(family)).collect();
    if fam.is_empty() {
        return None;
    }
    if let Some(f) = fam.iter().find(|f| f.info.style.eq_ignore_ascii_case(style)) {
        return Some((Resolved { face: f.id, synth_bold: false, synth_italic: false, missing: false }, true));
    }
    let (w, it) = style_wants(style);
    let best = fam.iter().min_by_key(|f| {
        let italic_pen = if f.info.italic == it { 0 } else { 1000 };
        italic_pen + (f.info.weight as i32 - w as i32).unsigned_abs()
    })?;
    let exact = best.info.italic == it && best.info.weight == w;
    Some((Resolved { face: best.id, synth_bold: w >= 600 && best.info.weight <= 500, synth_italic: it && !best.info.italic, missing: false }, exact))
}

/// Whether a family name reads as a serif face (Noto Serif, Shippori Mincho, …), to pick a Mincho
/// fallback for serif text and a Gothic one otherwise.
fn is_serif(family: &str) -> bool {
    let f = family.to_ascii_lowercase();
    (f.contains("serif") && !f.contains("sans")) || f.contains("mincho")
}

/// A face that covers `c`, preferring `prefer`; bundled, craft-fonts and already-registered faces
/// are searched, in that order.
pub fn fallback_for(c: char, prefer: FaceId) -> FaceId {
    let p = face(prefer);
    if p.has_char(c) || c.is_control() {
        return prefer;
    }
    let faces = all_faces();
    // prefer a face of the same italic-ness that is bundled (cheap), then anything loaded already
    for f in faces.iter().filter(|f| f.info.origin == "bundled") {
        if f.has_char(c) {
            return f.id;
        }
    }
    // then the craft-fonts faces (Japanese): Mincho for serif text, Gothic otherwise, nearest weight
    let serif = is_serif(&p.info.family);
    let mut craft: Vec<&Arc<Face>> = faces.iter().filter(|f| f.info.origin == CRAFT_ORIGIN).collect();
    craft.sort_by_key(|f| (is_serif(&f.info.family) != serif, f.info.italic != p.info.italic, f.info.weight.abs_diff(p.info.weight)));
    for f in craft {
        if f.has_char(c) {
            return f.id;
        }
    }
    // then the installed fonts (a face made for the character's script before any other)
    if let Some(id) = system_fallback(c, &p) {
        return id;
    }
    for f in faces.iter().filter(|f| f.info.origin != "bundled" && f.bytes.get().is_some()) {
        if f.has_char(c) {
            return f.id;
        }
    }
    prefer
}

/// Family-name words of system fonts for the scripts the bundled fonts lack, by code point range:
/// the first faces tried for a character in the range.
const SCRIPT_HINTS: &[(u32, u32, &[&str])] = &[
    (0x0D00, 0x0D7F, &["Malayalam"]),
    (0x0B80, 0x0BFF, &["Tamil"]),
    (0x0900, 0x097F, &["Devanagari", "Hindi"]),
    (0x0980, 0x09FF, &["Bangla", "Bengali"]),
    (0x0A00, 0x0A7F, &["Gurmukhi"]),
    (0x0A80, 0x0AFF, &["Gujarati"]),
    (0x0B00, 0x0B7F, &["Oriya", "Odia"]),
    (0x0C00, 0x0C7F, &["Telugu"]),
    (0x0C80, 0x0CFF, &["Kannada"]),
    (0x0D80, 0x0DFF, &["Sinhala"]),
    (0x0E00, 0x0E7F, &["Thai"]),
    (0x0E80, 0x0EFF, &["Lao"]),
    (0x0F00, 0x0FFF, &["Tibetan", "Kailasa"]),
    (0x1000, 0x109F, &["Myanmar"]),
    (0x1780, 0x17FF, &["Khmer"]),
    (0x1200, 0x139F, &["Ethiopic", "Kefa"]),
    (0x0530, 0x058F, &["Armenian"]),
    (0x10A0, 0x10FF, &["Georgian"]),
    (0x0590, 0x05FF, &["Hebrew"]),
    (0x0600, 0x06FF, &["Arabic", "Geeza", "Nastaliq"]),
    (0xAC00, 0xD7AF, &["Gothic", "Hangul", "Gulim", "Myungjo"]),
    (0x3040, 0x30FF, &["Hiragino", "Gothic", "Mincho", "PingFang"]),
    (0x4E00, 0x9FFF, &["PingFang", "Hiragino", "Heiti", "Song", "CJK"]),
    // emoji: colour fonts (drawn from their pictures, `render::color_glyph`)
    (0x2600, 0x27BF, &["Emoji", "Symbol"]),
    (0x1F000, 0x1FAFF, &["Emoji"]),
];

/// Largest font file probed for coverage when no face is known to cover a character.
const MAX_PROBE_BYTES: u64 = 64 << 20;
/// Most Unicode blocks every system face is probed for in one run.
const MAX_FULL_PROBES: usize = 24;

/// Faces found for characters by [`system_fallback`] (None = nothing installed covers it) by
/// character, slant and weight (hundreds), and the Unicode blocks (128 code points) every system
/// face was already probed for.
struct FallbackCache {
    chars: std::collections::HashMap<(char, bool, u16), Option<FaceId>>,
    blocks: std::collections::HashMap<u32, Vec<FaceId>>,
    probed: std::collections::HashSet<u32>,
}

fn fallback_cache() -> &'static std::sync::Mutex<FallbackCache> {
    static C: OnceLock<std::sync::Mutex<FallbackCache>> = OnceLock::new();
    C.get_or_init(|| std::sync::Mutex::new(FallbackCache { chars: Default::default(), blocks: Default::default(), probed: Default::default() }))
}

/// An installed face for `c` when no bundled or craft-fonts face covers it (Malayalam,
/// Devanagari, Thai… with the fonts the system has): the font folders are scanned once; faces
/// named for the character's script are tried first (nearest weight and slant to `prefer`; a
/// font made for the script shapes it, a pan-Unicode one may not), then faces already in use, then
/// faces that covered other characters of its block, then — once per block — every system face
/// (files up to 64 MB, read and dropped). Answers are cached.
fn system_fallback(c: char, prefer: &Face) -> Option<FaceId> {
    if c.is_control() || c.is_whitespace() || cfg!(target_arch = "wasm32") {
        return None;
    }
    let key = (c, prefer.info.italic, prefer.info.weight / 100);
    if let Some(v) = fallback_cache().lock().unwrap_or_else(|e| e.into_inner()).chars.get(&key) {
        return *v;
    }
    scan_system();
    let faces = all_faces();
    let system: Vec<&Arc<Face>> = faces.iter().filter(|f| f.info.origin == "system").collect();
    // hidden system faces (".SF …") last: they are the system UI's own
    let near = |f: &&Arc<Face>| (f.info.family.starts_with('.'), f.info.italic != prefer.info.italic, f.info.weight.abs_diff(prefer.info.weight));
    let code = c as u32;
    let block = code >> 7;
    // a face not loaded yet is read for the probe and dropped, at most `max` bytes of it
    let covers = |f: &Arc<Face>, max: u64| if f.bytes.get().is_some() { f.has_char(c) } else { f.covers_text_within(&c.to_string(), max) };
    let mut found: Option<FaceId> = None;
    // faces named for the script
    if let Some((_, _, hints)) = SCRIPT_HINTS.iter().find(|(a, b, _)| (*a..=*b).contains(&code)) {
        let mut named: Vec<&Arc<Face>> = system.iter().copied().filter(|f| hints.iter().any(|h| f.info.family.contains(h))).collect();
        named.sort_by_key(near);
        found = named.into_iter().find(|f| covers(f, MAX_FONT_FILE_BYTES)).map(|f| f.id);
    }
    // faces in use already (a font the user picked, one found before)
    if found.is_none() {
        found = faces.iter().filter(|f| f.info.origin != "bundled" && f.bytes.get().is_some()).find(|f| f.has_char(c)).map(|f| f.id);
    }
    // faces that covered this block before
    if found.is_none() {
        let known = fallback_cache().lock().unwrap_or_else(|e| e.into_inner()).blocks.get(&block).cloned().unwrap_or_default();
        found = known.into_iter().find(|id| face(*id).has_char(c));
    }
    // every face, once per block (not for symbols and emoji, which colour-bitmap fonts cover and
    // outlines cannot draw; at most MAX_FULL_PROBES blocks a run)
    let symbol = (0x2190..=0x2BFF).contains(&code) || code >= 0x1F000;
    let first_probe = found.is_none() && !symbol && {
        let mut cache = fallback_cache().lock().unwrap_or_else(|e| e.into_inner());
        cache.probed.len() < MAX_FULL_PROBES && cache.probed.insert(block)
    };
    if first_probe {
        let small = |f: &&Arc<Face>| match &f.info.data {
            FaceData::File(p) => std::fs::metadata(p).is_ok_and(|m| m.len() <= MAX_PROBE_BYTES),
            _ => true,
        };
        let mut all: Vec<&Arc<Face>> = system.iter().copied().filter(small).collect();
        all.sort_by_key(near);
        // the size was checked above, but a file can grow before it is read
        found = all.into_iter().find(|f| covers(f, MAX_PROBE_BYTES)).map(|f| f.id);
    }
    // the face is used now: keep its bytes, and remember it for the block
    let found = found.filter(|id| face(*id).has_char(c));
    let mut cache = fallback_cache().lock().unwrap_or_else(|e| e.into_inner());
    if cache.chars.len() > 50_000 {
        cache.chars.clear();
    }
    cache.chars.insert(key, found);
    if let Some(id) = found {
        let v = cache.blocks.entry(block).or_default();
        if !v.contains(&id) && v.len() < 8 {
            v.push(id);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_families_and_resolution() {
        let fams = families();
        let inter = fams.iter().find(|(f, _)| f == "Inter").expect("Inter");
        for s in ["Regular", "Medium", "SemiBold", "Bold", "Italic"] {
            assert!(inter.1.iter().any(|x| x == s), "{s} in {:?}", inter.1);
        }
        assert!(fams.iter().any(|(f, _)| f == "Noto Serif"));
        assert!(fams.iter().any(|(f, _)| f == "JetBrains Mono"));
        let b = resolve("inter", "bold");
        assert_eq!(face(b.face).info.style, "Bold");
        assert!(!b.synth_bold);
        // Noto Serif has only Regular: Bold Italic is synthesised
        let s = resolve("Noto Serif", "Bold Italic");
        assert_eq!(face(s.face).info.family, "Noto Serif");
        assert!(s.synth_bold && s.synth_italic);
        // Inter Bold Italic: nearest is Italic (400) → synth bold
        let bi = resolve("Inter", "Bold Italic");
        assert!(face(bi.face).info.italic && bi.synth_bold && !bi.synth_italic);
    }

    #[test]
    fn bundled_family_scans_system_before_synthesising() {
        // Exact bundled match must stay lazy and not scan.
        let mut scanned = false;
        let exact = resolve_with("Inter", "Bold", false, || scanned = true);
        assert!(!scanned);
        assert!(!exact.synth_bold);
        // A missing style on a bundled family scans before falling back to synthetic weights.
        let mut scanned = false;
        let _ = resolve_with("Noto Serif", "Black Italic", false, || scanned = true);
        assert!(scanned);
        // Once the system has been scanned, nothing scans again.
        let mut scanned = false;
        let _ = resolve_with("Noto Serif", "Black Italic", true, || scanned = true);
        assert!(!scanned);
    }

    /// A picker's list is taken after the system scan, so it holds every family [`families`] has
    /// then, the bundled ones included.
    #[test]
    fn picker_families_scan_the_system_first() {
        let picked = picker_families();
        assert!(system_scanned() || cfg!(target_arch = "wasm32"));
        assert!(picked.iter().any(|(f, _)| f == "Inter"));
        let all = families();
        assert!(picked.iter().all(|(f, _)| all.iter().any(|(a, _)| a == f)), "a family the picker shows is in the database");
    }

    #[test]
    fn missing_family_falls_back_to_inter() {
        let r = resolve("No Such Font Family 123", "Regular");
        assert_eq!(face(r.face).info.family, "Inter");
        assert!(r.missing);
    }

    /// Native: the system scan reads name tables only and resolves families installed there.
    #[test]
    fn system_scan_finds_fonts() {
        let t = std::time::Instant::now();
        scan_system(); // (another test may have triggered the scan already)
        let n = all_faces().iter().filter(|f| f.info.origin == "system").count();
        eprintln!("system fonts: {n} faces in {:?}", t.elapsed());
        assert_eq!(scan_system(), 0, "scans once");
        if cfg!(target_os = "macos") {
            assert!(n > 20, "{n}");
            let r = resolve("Helvetica", "Bold");
            assert_eq!(face(r.face).info.family, "Helvetica");
            let l = crate::layout("Helvetica", &crate::TextStyle { family: "Helvetica".into(), size: 30.0, ..Default::default() }, &Default::default());
            assert!(!l.missing_font && l.glyphs.iter().all(|g| g.id != 0));
        }
    }

    /// craft-fonts faces are registered after the bundled ones and serve Japanese characters the
    /// requested face lacks: Gothic for sans text, Mincho for serif text.
    #[test]
    fn japanese_falls_back_to_craft_fonts() {
        let craft: Vec<_> = all_faces().into_iter().filter(|f| f.info.origin == CRAFT_ORIGIN).collect();
        if craft_japanese().next().is_none() {
            eprintln!("SKIPPED: built without craft-fonts (set CRAFT_FONTS_DIR to run)");
            assert!(craft.is_empty());
            return;
        }
        assert!(craft.len() >= craft_japanese().count(), "{} faces", craft.len());
        let bundled = all_faces().iter().take_while(|f| f.info.origin == "bundled").count();
        assert!(craft.iter().all(|f| f.id >= bundled), "craft-fonts faces come after the bundled faces");
        let sans = resolve("Inter", "Regular").face;
        let serif = resolve("Noto Serif", "Regular").face;
        for c in "日本語の文字".chars() {
            let g = face(fallback_for(c, sans));
            assert_eq!(g.info.origin, CRAFT_ORIGIN, "{c}");
            assert!(g.has_char(c) && !is_serif(&g.info.family), "{c}: {}", g.info.family);
            let m = face(fallback_for(c, serif));
            assert!(m.has_char(c) && is_serif(&m.info.family), "{c}: {}", m.info.family);
        }
        // the bold UI face for bold text
        let bold = face(fallback_for('日', resolve("Inter", "Bold").face));
        assert!(bold.info.weight >= 600, "{} {}", bold.info.family, bold.info.style);
        // and laid out with real glyphs (no tofu)
        let l = crate::layout("日本語の文字", &crate::TextStyle { size: 40.0, ..Default::default() }, &Default::default());
        assert_eq!(l.glyphs.len(), 6);
        assert!(l.glyphs.iter().all(|g| g.id != 0), "{:?}", l.glyphs);
    }

    #[test]
    fn metrics_and_coverage() {
        let f = face(resolve("Inter", "Regular").face);
        let m = f.metrics(100.0);
        assert!(m.ascent > 80.0 && m.ascent < 110.0, "{m:?}");
        assert!(m.descent > 10.0 && m.descent < 40.0);
        assert!(m.cap_height > 60.0 && m.cap_height < 80.0);
        assert!(f.has_char('A') && f.has_char('Ж'));
        assert!(!f.has_char('\u{5d0}'), "Inter has no Hebrew");
        assert!(f.has_feature(b"liga") || f.has_feature(b"calt"));
    }

    /// A read stops at its cap, whatever the file has grown to since its size was checked.
    #[test]
    fn a_read_is_capped_where_the_file_has_grown() {
        let path = std::env::temp_dir().join(format!("filmcraft-font-cap-{}", std::process::id()));
        std::fs::write(&path, b"0123456789").expect("write temp file");
        assert_eq!(read_capped(&path, 10).expect("ten bytes fit"), b"0123456789");
        assert!(read_capped(&path, 9).is_err());
        assert!(read_capped(&path.with_extension("missing"), 9).is_err());
        let _ = std::fs::remove_file(&path);
    }

    /// A coverage probe does not read a file past its cap, whatever size the file had when it
    /// was checked: one grown past the cap covers nothing (and is not kept).
    #[test]
    fn coverage_probes_do_not_read_past_their_cap() {
        let path = std::env::temp_dir().join(format!("filmcraft-covers-text-cap-{}.ttf", std::process::id()));
        std::fs::write(&path, INTER_REGULAR).expect("write temp font");
        let cap = INTER_REGULAR.len() as u64 - 1;
        let info = FaceInfo {
            family: "Inter".into(),
            style: "Regular".into(),
            weight: 400,
            italic: false,
            index: 0,
            data: FaceData::File(path.clone()),
            origin: "system",
        };
        let f = Face { id: 0, info, bytes: OnceLock::new(), shaper: OnceLock::new(), plans: Default::default() };
        assert!(!f.covers_text_within("A", cap), "a file past the probe cap is not read");
        assert!(f.bytes.get().is_none());
        assert!(f.covers_text_within("A", cap + 1));
        assert!(f.covers_text("A"), "the public probe has the load cap");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn covers_text_does_not_keep_file_bytes() {
        let path = std::env::temp_dir().join(format!("filmcraft-covers-text-{}.ttf", std::process::id()));
        std::fs::write(&path, INTER_REGULAR).expect("write temp font");
        let info = FaceInfo {
            family: "Inter".into(),
            style: "Regular".into(),
            weight: 400,
            italic: false,
            index: 0,
            data: FaceData::File(path.clone()),
            origin: "system",
        };
        let f = Face { id: 0, info, bytes: OnceLock::new(), shaper: OnceLock::new(), plans: Default::default() };
        assert!(f.covers_text("A\u{416}"));
        assert!(!f.covers_text("A\u{5d0}"));
        assert!(f.bytes.get().is_none(), "probing coverage must not cache the file");
        assert!(f.data().is_some());
        assert!(f.bytes.get().is_some());
        let _ = std::fs::remove_file(&path);
    }
}
