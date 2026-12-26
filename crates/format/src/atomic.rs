//! Crash-safe file replacement.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Most bytes of the target's file name kept in a temp name; the rest of the 255-byte limit is
/// left for the leading dot, pid, counter and `.tmp`.
const MAX_STEM_BYTES: usize = 200;

/// The temp file a save of `path` goes through (same directory, so the rename never crosses file
/// systems). Hidden, and unique per process and call.
fn temp_path(path: &Path) -> PathBuf {
    let dir = parent_dir(path);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "project".into());
    // Keep the whole temp name under the 255-byte file name limit, cutting at a char boundary.
    let mut end = name.len().min(MAX_STEM_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let name = &name[..end];
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".{name}.{}-{n}.tmp", std::process::id()))
}

fn parent_dir(path: &Path) -> PathBuf {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Replace `path` with `data` atomically and durably:
/// write `data` to a temp file in the same directory, `fsync` it, rename it over `path`, then
/// `fsync` the directory so the rename itself survives a power cut. If anything fails the temp file
/// is removed and `path` is untouched.
///
/// Some writable network file systems (macOS SMB shares) report that `fsync` is unsupported. The
/// save then still publishes by atomic rename, so the file stays whole, but nothing guarantees which
/// bytes survive a sudden power loss. Any other sync error still fails the save. See
/// `docs/project-files.md`.
///
/// A symlink at `path` is followed: the file it points to is the one replaced, with the temp file
/// in that file's folder, and the link stays as it was (#4005). A link to nothing is an error.
pub fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    atomic_write_with(path, |f| f.write_all(data))
}

/// [`atomic_write`] with the contents written by `write` straight into the temp file, so a large
/// file is never held in memory (wrap the file in a `BufWriter` for many small writes). The temp
/// file is synced and renamed over `path` only when `write` returns `Ok`; otherwise it is removed
/// and `path` is untouched (upstream FilmCraft d7e1c1605).
pub fn atomic_write_with(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let target = follow_links(path)?;
    let path = target.as_path();
    // `rename` replaces the inode, so a new staging file must inherit an existing project's
    // access mode instead of silently broadening a private file to the process default.
    let permissions = match fs::metadata(path) {
        Ok(meta) => Some(meta.permissions()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(with_stage(e, "reading destination metadata for", path)),
    };
    let tmp = temp_path(path);
    let r = (|| {
        {
            // closed before the rename
            let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|e| with_stage(e, "creating staging file", &tmp))?;
            if let Some(permissions) = permissions.as_ref() {
                f.set_permissions(permissions.clone()).map_err(|e| with_stage(e, "setting permissions on", &tmp))?;
            }
            write(&mut f).map_err(|e| with_stage(e, "writing staging file", &tmp))?;
            sync_file(&f, &tmp)?;
        }
        fs::rename(&tmp, path).map_err(|e| with_stage(e, "publishing project to", path))
    })();
    if let Err(e) = r {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    sync_dir(&parent_dir(path));
    Ok(())
}

/// Lock files [`SaveTurn`] spreads the saved files over: a fixed number, so they never pile up.
const TURN_SLOTS: u64 = 256;

/// How often a waiting [`SaveTurn::take`] tries again.
const TURN_POLL: Duration = Duration::from_millis(20);

/// One saver's turn at a file. Hold it from the check that the file still is what the saver
/// expects until its replacement is in place: two savers that checked at the same time would both
/// find the file unchanged, and the second would replace what the first had just saved.
///
/// The lock is the operating system's, on a small file in `lock_dir` (never beside the saved file,
/// nor on it: a save replaces the file, and a locked one can't be read by others on Windows or
/// replaced on some network drives). It ends with the guard or the process, so a crash leaves
/// nothing locked. It only orders savers. It never stops one: without a lock folder, where
/// locks are unsupported, and after `wait` behind a saver that hangs, the turn is given unlocked
/// ([`SaveTurn::is_locked`]) and the caller's own check still stands.
#[derive(Debug)]
pub struct SaveTurn {
    lock: Option<File>,
}

impl SaveTurn {
    /// Wait for the turn to save `path`, up to `wait`. Two names of one file (a symlink, another
    /// spelling) take turns too.
    pub fn take(lock_dir: Option<&Path>, path: &Path, wait: Duration) -> Self {
        Self { lock: if cfg!(target_arch = "wasm32") { None } else { lock_dir.and_then(|dir| lock_turn(dir, path, wait)) } }
    }

    /// Whether other savers of the file really wait for this one.
    pub fn is_locked(&self) -> bool {
        self.lock.is_some()
    }
}

/// The lock file of the turns to save `path`. The number of files is fixed, so two different files may
/// share one: their saves then wait for each other, which is short.
fn turn_file(lock_dir: &Path, path: &Path) -> PathBuf {
    let target = follow_links(path).unwrap_or_else(|_| path.to_path_buf());
    // the real path; of a file that isn't there (yet, or any more), its folder's
    let real = fs::canonicalize(&target).unwrap_or_else(|_| {
        let dir = fs::canonicalize(parent_dir(&target)).unwrap_or_else(|_| parent_dir(&target));
        target.file_name().map_or_else(|| target.clone(), |name| dir.join(name))
    });
    // FNV-1a: the app and the command line tool are separate builds and must agree
    let hash = real.to_string_lossy().bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3));
    lock_dir.join(format!("save-{:02x}.lock", hash % TURN_SLOTS))
}

fn lock_turn(lock_dir: &Path, path: &Path, wait: Duration) -> Option<File> {
    let unlocked = |e: io::Error| log::warn!("saving {} without a lock: {e}", path.display());
    let file = turn_file(lock_dir, path);
    let opened = fs::create_dir_all(lock_dir).and_then(|()| OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&file));
    let lock = opened.map_err(unlocked).ok()?;
    let start = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Some(lock),
            Err(fs::TryLockError::WouldBlock) if start.elapsed() < wait => std::thread::sleep(TURN_POLL),
            Err(fs::TryLockError::WouldBlock) => {
                unlocked(io::Error::new(io::ErrorKind::TimedOut, "another save has held it too long"));
                return None;
            }
            Err(fs::TryLockError::Error(e)) => {
                unlocked(e);
                return None;
            }
        }
    }
}

/// Preserve an I/O error's category while adding the save stage and affected path.
fn with_stage(error: io::Error, action: &str, path: &Path) -> io::Error {
    io::Error::new(error.kind(), format!("{action} {}: {error}", path.display()))
}

/// Publish a complete new file without replacing an occupied final path, including a symlink.
/// Bytes are staged and synced in the destination directory before no-clobber publication, except
/// on a file system that reports `fsync` as unsupported (macOS SMB shares): there the file is still
/// published whole, but its bytes are not guaranteed to survive a sudden power loss. Any other sync
/// error fails the write. A write failure leaves no partial final file; temporary-file cleanup is
/// best effort. Where the file system can't rename without replacing (exFAT on macOS), a crash while
/// publishing can leave an empty final file.
#[cfg(not(target_arch = "wasm32"))]
pub fn atomic_write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    atomic_write_new_with(path, |file| file.write_all(data))
}

#[cfg(target_arch = "wasm32")]
pub fn atomic_write_new(_path: &Path, _data: &[u8]) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "native exclusive file creation is unavailable in the browser"))
}

/// [`atomic_write_new`] for a copy of the file `original`: the new file has its permissions before
/// it has any content, so the copy of a private file is private too.
#[cfg(not(target_arch = "wasm32"))]
pub fn atomic_write_new_copy(path: &Path, data: &[u8], original: &Path) -> io::Result<()> {
    let permissions = fs::metadata(original)?.permissions();
    atomic_write_new_with(path, |file| {
        file.set_permissions(permissions)?;
        file.write_all(data)
    })
}

#[cfg(target_arch = "wasm32")]
pub fn atomic_write_new_copy(_path: &Path, _data: &[u8], _original: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "native exclusive file creation is unavailable in the browser"))
}

/// Stage, sync and exclusively publish a streaming writer; failures leave the target untouched.
/// The sync has [`atomic_write_new`]'s exception for file systems that can't sync (macOS SMB).
#[cfg(not(target_arch = "wasm32"))]
pub fn atomic_write_new_with(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let dir = parent_dir(path);
    #[cfg(unix)]
    let mut staged = {
        use std::os::unix::fs::PermissionsExt;
        // Like an ordinary file creation: request 0666 and let the process umask decide the
        // effective mode (0644 with the usual 022, 0664 with 002).
        tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o666)).tempfile_in(&dir)? // NOSONAR
    };
    #[cfg(not(unix))]
    let mut staged = tempfile::NamedTempFile::new_in(&dir)?;
    write(staged.as_file_mut())?;
    sync_file(staged.as_file(), path)?;
    publish_new(staged, path, |staged, path| staged.persist_noclobber(path))?;
    sync_dir(&dir);
    Ok(())
}

/// Move a complete staged file to the unoccupied name `path`, through `exclusive` where the file
/// system has that operation.
#[cfg(not(target_arch = "wasm32"))]
fn publish_new(
    staged: tempfile::NamedTempFile,
    path: &Path,
    exclusive: impl FnOnce(tempfile::NamedTempFile, &Path) -> Result<File, tempfile::PersistError>,
) -> io::Result<()> {
    match exclusive(staged, path) {
        Ok(_) => Ok(()),
        Err(e) if is_unsupported(&e.error) => publish_claimed(e.file, path),
        Err(e) => Err(e.error),
    }
}

/// Whether the file system lacks the operation, rather than refusing this use of it.
#[cfg(not(target_arch = "wasm32"))]
fn is_unsupported(error: &io::Error) -> bool {
    // Rust doesn't count macOS's ENOTSUP (45) as `Unsupported`.
    error.kind() == io::ErrorKind::Unsupported || (cfg!(target_os = "macos") && error.raw_os_error() == Some(45))
}

/// [`publish_new`] without an exclusive rename or hard links (exFAT on macOS): create an empty file
/// at `path`, which fails if the name is taken, then rename the staged file over it. A crash
/// between the two leaves the empty file. What another program puts there meanwhile is left alone
/// (`AlreadyExists`), but for bytes it writes between the last look and the rename.
#[cfg(not(target_arch = "wasm32"))]
fn publish_claimed(staged: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    publish_claimed_with(staged, path, || {})
}

/// [`publish_claimed`]; `claimed` runs once the empty file holds the name (the tests' other program).
#[cfg(not(target_arch = "wasm32"))]
fn publish_claimed_with(staged: tempfile::NamedTempFile, path: &Path, claimed: impl FnOnce()) -> io::Result<()> {
    // Never follows a link: `create_new` counts one as taken.
    OpenOptions::new().write(true).create_new(true).open(path)?;
    claimed();
    let still_empty = || fs::symlink_metadata(path).map(|m| m.is_file() && m.len() == 0);
    // An empty file that is gone, or can't be looked at, is the rename's to report.
    if matches!(still_empty(), Ok(false)) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("another program has written {}", path.display())));
    }
    staged.persist(path).map(|_| ()).map_err(|e| {
        // Give the name back, unless another program has put something there since.
        if matches!(still_empty(), Ok(true)) {
            let _ = fs::remove_file(path);
        }
        e.error
    })
}

/// Streaming counterpart of [`atomic_write_new`]. A failed writer leaves no partial target.
#[cfg(target_arch = "wasm32")]
pub fn atomic_write_new_with(_path: &Path, _write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "native exclusive file creation is unavailable in the browser"))
}

/// Flush a staged file when the filesystem supports durable sync. macOS SMB shares can write and
/// atomically rename files but return `ENOTSUP` from `fsync`; refusing the save in that case loses
/// the filesystem's available atomicity without gaining durability. Other sync errors still abort
/// the save so full disks and I/O failures remain visible.
fn sync_file(file: &File, path: &Path) -> io::Result<()> {
    tolerate_unsupported_sync(file.sync_all(), path).map_err(|e| with_stage(e, "syncing staging file", path))
}

/// Accept only the filesystem's explicit "durable sync unsupported" result; every real I/O or
/// storage error still aborts publication.
fn tolerate_unsupported_sync(result: io::Result<()>, path: &Path) -> io::Result<()> {
    match result {
        Err(error) if unsupported_sync(&error) => {
            log::warn!("{}: filesystem does not support durable file sync; continuing with atomic rename", path.display());
            Ok(())
        }
        other => other,
    }
}

/// Whether this platform reports that the writable filesystem cannot provide durable file sync.
fn unsupported_sync(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Unsupported
        // macOS reports ENOTSUP from fsync on writable SMB shares but classifies it as
        // Uncategorized rather than ErrorKind::Unsupported.
        || (cfg!(target_os = "macos") && error.raw_os_error() == Some(45))
}

/// Best-effort directory sync; directory handles are not uniformly readable or syncable.
fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Most symlinks followed from one path, the limit Linux uses.
const MAX_LINKS: usize = 40;

/// The file a write to `path` replaces: `path` itself, or the file at the end of the chain of
/// symlinks that starts there. Renaming over a link would replace the link and leave the file it
/// points to as it was. A link to nothing is an error: the save would land wherever it points, in
/// the empty mount point of a drive that isn't plugged in, for one.
fn follow_links(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_path_buf();
    let mut followed = 0;
    loop {
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if followed == MAX_LINKS {
                    return Err(io::Error::other(format!("{}: too many levels of symbolic links", path.display())));
                }
                followed += 1;
                // a relative target is relative to the link's folder; `join` keeps an absolute one
                let next = parent_dir(&path).join(fs::read_link(&path)?);
                if matches!(fs::symlink_metadata(&next), Err(e) if e.kind() == io::ErrorKind::NotFound) {
                    return Err(io::Error::new(io::ErrorKind::NotFound, format!("the symbolic link points to {}, which doesn't exist", next.display())));
                }
                path = next;
            }
            // not a link (or nothing there yet: a new file); the write itself reports any other problem
            _ => return Ok(path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("filmcraft-atomic-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn long_file_name_still_saves() {
        let d = tmpdir("longname");
        let p = d.join(format!("{}.fcproj", "a".repeat(245)));
        fs::write(&p, b"old").unwrap();
        atomic_write(&p, b"new").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"new");
        let multi = d.join(format!("{}.fcproj", "é".repeat(120)));
        assert!(temp_path(&multi).file_name().unwrap().len() <= 255);
        fs::remove_dir_all(&d).unwrap();
    }

    /// A streamed write replaces the file only when the writer succeeds; a failing one keeps the
    /// old file and leaves no temp file behind (upstream FilmCraft d7e1c1605).
    #[test]
    fn streamed_write_replaces_or_keeps_the_old_file() {
        let d = tmpdir("streamed");
        let p = d.join("cc.mcc");
        atomic_write(&p, b"old").unwrap();
        let ok: fn(&mut File) -> io::Result<()> = |f| (0..3).try_for_each(|i| writeln!(f, "line {i}"));
        let failed: fn(&mut File) -> io::Result<()> = |f| f.write_all(b"half").and(Err(io::Error::other("disk full")));
        // (writer, published, the file afterwards)
        for (write, published, after) in [(failed, false, "old"), (ok, true, "line 0\nline 1\nline 2\n")] {
            assert_eq!(atomic_write_with(&p, write).is_ok(), published);
            assert_eq!(fs::read_to_string(&p).unwrap(), after);
            assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "temp file left behind");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn replaces_and_leaves_no_temp_files() {
        let d = tmpdir("replace");
        let p = d.join("a.fcproj");
        atomic_write(&p, b"one").unwrap();
        atomic_write(&p, b"two").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        let names: Vec<_> = fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 1, "{names:?}");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn failed_write_keeps_old_file() {
        let d = tmpdir("fail");
        let p = d.join("a.fcproj");
        atomic_write(&p, b"good").unwrap();
        // Renaming a file over a non-empty directory fails: the original target must survive.
        let dir_target = d.join("sub");
        fs::create_dir_all(dir_target.join("x")).unwrap();
        assert!(atomic_write(&dir_target, b"bad").is_err());
        assert_eq!(fs::read(&p).unwrap(), b"good");
        let tmp_left = fs::read_dir(&d).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".tmp")).count();
        assert_eq!(tmp_left, 0);
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn replacement_preserves_existing_file_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let d = tmpdir("permissions");
        let p = d.join("private.fcproj");
        fs::write(&p, b"before").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        atomic_write(&p, b"after").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"after");
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(&d).unwrap();
    }

    /// No `.tmp` file is left anywhere under `dir`.
    #[cfg(unix)]
    fn no_temp_files(dir: &Path) -> bool {
        fs::read_dir(dir).unwrap().flatten().all(|e| {
            let p = e.path();
            !e.file_name().to_string_lossy().ends_with(".tmp") && (p.is_symlink() || !p.is_dir() || no_temp_files(&p))
        })
    }

    #[cfg(unix)]
    #[test]
    fn a_save_through_a_symlink_replaces_the_file_it_points_to() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let d = tmpdir("symlink");
        fs::create_dir_all(d.join("links")).unwrap();
        let real = d.join("real.fcproj");
        fs::write(&real, b"before").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        // relative and in another folder, then a chain with an absolute link at the end
        let relative = d.join("links/relative.fcproj");
        symlink("../real.fcproj", &relative).unwrap();
        let chained = d.join("links/chained.fcproj");
        symlink(&relative, &chained).unwrap();
        for (link, data) in [(&relative, &b"one"[..]), (&chained, b"two")] {
            atomic_write(link, data).unwrap();
            assert!(fs::symlink_metadata(&relative).unwrap().file_type().is_symlink(), "{link:?} replaced the link");
            assert!(fs::symlink_metadata(&chained).unwrap().file_type().is_symlink(), "{link:?} replaced the link");
            assert_eq!(fs::read(&real).unwrap(), data, "{link:?}");
            assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600, "{link:?}");
        }
        assert_eq!(fs::read_link(&relative).unwrap(), Path::new("../real.fcproj"));
        assert!(no_temp_files(&d));
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_or_a_loop_is_an_error_and_writes_nothing() {
        use std::os::unix::fs::symlink;

        let d = tmpdir("symlink-ends");
        let dangling = d.join("dangling.fcproj");
        symlink("new.fcproj", &dangling).unwrap();
        assert_eq!(atomic_write(&dangling, b"new").unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(fs::symlink_metadata(&dangling).unwrap().file_type().is_symlink());
        assert!(!d.join("new.fcproj").exists());
        let (a, b) = (d.join("a.fcproj"), d.join("b.fcproj"));
        symlink(&b, &a).unwrap();
        symlink(&a, &b).unwrap();
        assert!(atomic_write(&a, b"x").is_err());
        assert!(fs::symlink_metadata(&a).unwrap().file_type().is_symlink());
        assert!(fs::symlink_metadata(&b).unwrap().file_type().is_symlink());
        assert!(no_temp_files(&d));
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_chain_of_forty_symlinks_is_followed_and_one_of_forty_one_is_not() {
        let d = tmpdir("symlink-chain");
        let real = d.join("real.fcproj");
        fs::write(&real, b"before").unwrap();
        // link-1 points to the file, and each next one to the one before
        let mut previous = real.clone();
        for n in 1..=41 {
            let link = d.join(format!("link-{n}"));
            std::os::unix::fs::symlink(&previous, &link).unwrap();
            previous = link;
        }
        atomic_write(&d.join("link-40"), b"after").unwrap();
        assert_eq!(fs::read(&real).unwrap(), b"after");
        assert!(atomic_write(&d.join("link-41"), b"x").is_err());
        assert_eq!(fs::read(&real).unwrap(), b"after");
        assert!(no_temp_files(&d));
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn new_file_is_published_complete_without_clobbering_or_temp_leaks() {
        let d = tmpdir("new");
        let p = d.join("audio.wav");
        atomic_write_new(&p, b"complete").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"complete");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let reference = d.join("normal-create");
            OpenOptions::new().write(true).create_new(true).open(&reference).unwrap();
            assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, fs::metadata(&reference).unwrap().permissions().mode() & 0o777);
            fs::remove_file(reference).unwrap();
        }
        assert_eq!(atomic_write_new(&p, b"replacement").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&p).unwrap(), b"complete");
        #[cfg(unix)]
        {
            let link = d.join("link.wav");
            std::os::unix::fs::symlink(&p, &link).unwrap();
            assert_eq!(atomic_write_new(&link, b"replacement").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read(&p).unwrap(), b"complete");
        }
        let expected = if cfg!(unix) { 2 } else { 1 };
        assert_eq!(fs::read_dir(&d).unwrap().count(), expected, "staging file remained after publication");
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn new_file_can_publish_in_a_directory_without_read_permission() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmpdir("write-only-directory");
        let original_permissions = fs::metadata(&d).unwrap().permissions();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o300)).unwrap();
        let p = d.join("audio.wav");
        let result = atomic_write_new(&p, b"complete");
        fs::set_permissions(&d, original_permissions).unwrap();
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(fs::read(&p).unwrap(), b"complete");
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn failed_staging_leaves_no_partial_destination() {
        let d = tmpdir("failed-new");
        let p = d.join("audio.wav");
        let error = atomic_write_new_with(&p, |file| {
            file.write_all(b"partial")?;
            Err(io::Error::other("simulated full disk"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "simulated full disk");
        assert!(!p.exists());
        assert_eq!(fs::read_dir(&d).unwrap().count(), 0);
        fs::remove_dir_all(&d).unwrap();
    }

    /// Publish `bytes` at `path` as on a file system with no exclusive rename or hard links.
    /// `meanwhile` runs after the bytes are staged.
    #[cfg(not(target_arch = "wasm32"))]
    fn publish_on_exfat(path: &Path, bytes: &[u8], meanwhile: impl FnOnce(&Path)) -> io::Result<()> {
        let mut staged = tempfile::NamedTempFile::new_in(parent_dir(path)).unwrap();
        staged.write_all(bytes).unwrap();
        publish_new(staged, path, |file, _| {
            meanwhile(file.path());
            // macOS's ENOTSUP
            let error = if cfg!(target_os = "macos") { io::Error::from_raw_os_error(45) } else { io::ErrorKind::Unsupported.into() };
            Err(tempfile::PersistError { error, file })
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_new_file_is_published_without_an_exclusive_rename_and_still_replaces_nothing() {
        let d = tmpdir("claimed");
        let p = d.join("auto-save.fcproj");
        publish_on_exfat(&p, b"complete", |_| {}).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"complete");
        assert_eq!(publish_on_exfat(&p, b"replacement", |_| {}).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&p).unwrap(), b"complete");
        // Bytes another program writes into the empty file before the rename stay.
        let (taken, staged) = (d.join("taken.fcproj"), tempfile::NamedTempFile::new_in(&d).unwrap());
        assert_eq!(publish_claimed_with(staged, &taken, || fs::write(&taken, b"theirs").unwrap()).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&taken).unwrap(), b"theirs");
        #[cfg(unix)]
        for target in [p.clone(), d.join("missing")] {
            let link = d.join("link.fcproj");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert_eq!(publish_on_exfat(&link, b"replacement", |_| {}).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read_link(&link).unwrap(), target);
            fs::remove_file(link).unwrap();
        }
        assert_eq!(fs::read(&p).unwrap(), b"complete");
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_failed_publication_gives_the_claimed_name_back() {
        let d = tmpdir("claim-failed");
        let p = d.join("auto-save.fcproj");
        // Without its staged file, the rename over the claim fails.
        let error = publish_on_exfat(&p, b"complete", |staged| fs::remove_file(staged).unwrap()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(fs::read_dir(&d).unwrap().count(), 0);
        fs::remove_dir_all(&d).unwrap();
    }

    /// Two savers of one file take turns whatever they call it; the turn ends with its guard, and
    /// nothing is left beside the file.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn savers_of_one_file_take_turns() {
        let (d, locks) = (tmpdir("turn"), tmpdir("turn-locks"));
        let p = d.join("film.fcproj");
        fs::write(&p, b"one").unwrap();
        let long = Duration::from_secs(30);
        let first = SaveTurn::take(Some(&locks), &p, long);
        assert!(first.is_locked());
        let mut names = vec![p.clone(), d.join("./film.fcproj")];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&p, d.join("link.fcproj")).unwrap();
            names.push(d.join("link.fcproj"));
        }
        for name in names {
            assert!(!SaveTurn::take(Some(&locks), &name, Duration::from_millis(40)).is_locked(), "{name:?} did not wait");
        }
        let (locks2, p2) = (locks.clone(), p.clone());
        let waiting = std::thread::spawn(move || {
            let turn = SaveTurn::take(Some(&locks2), &p2, long);
            (turn.is_locked(), fs::read(&p2).unwrap())
        });
        std::thread::sleep(Duration::from_millis(60));
        atomic_write(&p, b"two").unwrap();
        drop(first);
        assert_eq!(waiting.join().unwrap(), (true, b"two".to_vec()), "the next saver sees what the first one saved");
        let beside: Vec<_> = fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).filter(|n| !n.to_string_lossy().ends_with(".fcproj")).collect();
        assert!(beside.is_empty(), "{beside:?}");
        fs::remove_dir_all(&d).unwrap();
        fs::remove_dir_all(&locks).unwrap();
    }

    /// Without a usable lock the turn still comes: a lock never stops a save for good.
    #[test]
    fn a_missing_or_stuck_lock_never_blocks_a_save() {
        let d = tmpdir("turn-none");
        let p = d.join("film.fcproj");
        let start = Instant::now();
        assert!(!SaveTurn::take(None, &p, Duration::from_secs(30)).is_locked(), "no lock folder");
        let not_a_folder = d.join("file");
        fs::write(&not_a_folder, b"").unwrap();
        assert!(!SaveTurn::take(Some(&not_a_folder), &p, Duration::from_secs(30)).is_locked(), "a lock folder that can't be made");
        assert!(start.elapsed() < Duration::from_secs(20), "neither waits");
        #[cfg(not(target_arch = "wasm32"))]
        {
            let locks = d.join("locks");
            let stuck = SaveTurn::take(Some(&locks), &p, Duration::ZERO);
            assert!(stuck.is_locked());
            assert!(!SaveTurn::take(Some(&locks), &p, Duration::from_millis(50)).is_locked(), "a saver that hangs");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    /// Any number of files share a fixed number of lock files.
    #[test]
    fn lock_files_do_not_pile_up() {
        let locks = Path::new("locks");
        let names: std::collections::BTreeSet<_> = (0..5000).map(|i| turn_file(locks, Path::new(&format!("/nowhere/{i}.fcproj")))).collect();
        assert!(names.len() as u64 <= TURN_SLOTS, "{}", names.len());
    }

    #[test]
    fn missing_directory_is_an_error() {
        let d = tmpdir("missing");
        assert!(atomic_write(&d.join("nope/a.fcproj"), b"x").is_err());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn unsupported_file_sync_does_not_block_atomic_publication() {
        let path = Path::new("network-share.fcproj");
        let unsupported = io::Error::from(io::ErrorKind::Unsupported);
        assert!(tolerate_unsupported_sync(Err(unsupported), path).is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_smb_enotsup_does_not_block_atomic_publication() {
        let path = Path::new("smb-share.fcproj");
        assert!(tolerate_unsupported_sync(Err(io::Error::from_raw_os_error(45)), path).is_ok());
    }

    #[test]
    fn real_file_sync_errors_still_abort_publication() {
        let path = Path::new("full-disk.fcproj");
        let full = io::Error::from(io::ErrorKind::StorageFull);
        assert_eq!(tolerate_unsupported_sync(Err(full), path).unwrap_err().kind(), io::ErrorKind::StorageFull);
    }

    /// A failed save says which step failed and where, and keeps the error's kind.
    #[test]
    fn a_failed_save_names_its_stage_and_keeps_the_kind() {
        let d = tmpdir("stage");
        let e = atomic_write(&d.join("nope/a.fcproj"), b"x").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        assert!(e.to_string().contains("creating staging file"), "{e}");
        fs::remove_dir_all(&d).unwrap();
    }
}
