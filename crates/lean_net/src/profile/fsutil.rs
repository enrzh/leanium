//! File-system helpers: private directories and files, atomic replacement, fsync.
//!
//! Everything a profile creates is readable by its owner only (directories `0700`, files
//! `0600`; the process umask can only tighten that). Files are never modified in place: they
//! are written under a temporary name in the same directory and renamed over the target, so a
//! reader sees the old or the new file, never half of one.

use lean_mem::PageVec;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

/// Creates `path` and missing parents with mode `0700` (new directories only).
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    b.mode(0o700);
    b.create(path)
}

/// Tightens an existing directory to `0700`. Errors are ignored: the directory may belong to
/// somebody else, in which case opening the files will fail with a clear error anyway.
pub(crate) fn tighten_dir(path: &Path) {
    #[cfg(unix)]
    {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Opens (creating if needed) a `0600` file for reading and writing.
pub(crate) fn open_private_rw(path: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    o.mode(0o600);
    o.open(path)
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Prefix of temporary files, so that leftovers of a crash are recognisable.
pub(crate) const TMP_PREFIX: &str = ".tmp-";

/// Writes `data` to `path` atomically. With `sync` the data is flushed to the device before the
/// rename and the directory entry afterwards (use it for files whose loss hurts: cookies,
/// HSTS); without it the file may be empty or short after a power failure, which every reader
/// of these files detects through its checksum.
#[cfg(test)]
pub(crate) fn atomic_write(path: &Path, data: &[u8], sync: bool) -> io::Result<()> {
    atomic_write_parts(path, &[data], sync)
}

/// [`atomic_write`] of several slices one after the other (a head and a body that live apart),
/// so that nobody has to copy them into one buffer first.
pub(crate) fn atomic_write_parts(path: &Path, parts: &[&[u8]], sync: bool) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("no parent directory"))?;
    let name = format!("{TMP_PREFIX}{}-{}", std::process::id(), TMP_COUNTER.fetch_add(1, Ordering::Relaxed));
    let tmp = dir.join(name);
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    o.mode(0o600);
    let mut f = o.open(&tmp)?;
    let res = (|| {
        for data in parts {
            f.write_all(data)?;
        }
        if sync {
            f.sync_all()?;
        }
        drop(f);
        fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
        return res;
    }
    if sync {
        sync_dir(dir);
    }
    Ok(())
}

/// Flushes a directory's entries to the device (best effort).
pub(crate) fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Like [`atomic_write`] but the target's directory is created (private) if it is missing.
pub(crate) fn atomic_write_mkdir(path: &Path, data: &[u8], sync: bool) -> io::Result<()> {
    atomic_write_parts_mkdir(path, &[data], sync)
}

/// [`atomic_write_mkdir`] of several slices.
pub(crate) fn atomic_write_parts_mkdir(path: &Path, parts: &[&[u8]], sync: bool) -> io::Result<()> {
    match atomic_write_parts(path, parts, sync) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(p) = path.parent() {
                create_private_dir(p)?;
            }
            atomic_write_parts(path, parts, sync)
        }
        r => r,
    }
}

/// Reads a whole file, at most `max` bytes (larger files give `None`).
pub(crate) fn read_capped(path: &Path, max: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len > max {
        return None;
    }
    let mut v = Vec::with_capacity(len as usize);
    f.take(max + 1).read_to_end(&mut v).ok()?;
    Some(v)
}

/// Like [`read_capped`], straight into pages that go back to the system when they are dropped.
pub(crate) fn read_capped_pages(path: &Path, max: u64) -> Option<PageVec<u8>> {
    use std::io::Read;
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len > max {
        return None;
    }
    let mut v = PageVec::<u8>::zeroed(usize::try_from(len).ok()?);
    // Files are replaced, never changed; one that shrank is damaged.
    f.read_exact(&mut v).ok()?;
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn tmpdir(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("lean-net-fs-{tag}-{}-{}", std::process::id(), TMP_COUNTER.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&p);
        create_private_dir(&p).unwrap();
        p
    }

    #[test]
    fn atomic_write_replaces_and_is_private() {
        let d = tmpdir("aw");
        let f = d.join("x");
        atomic_write(&f, b"one", true).unwrap();
        atomic_write(&f, b"two", false).unwrap();
        assert_eq!(fs::read(&f).unwrap(), b"two");
        #[cfg(unix)]
        {
            assert_eq!(fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        }
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "no temporary file is left");
        assert!(read_capped(&f, 2).is_none());
        assert_eq!(read_capped(&f, 3).unwrap(), b"two");
        fs::remove_dir_all(&d).unwrap();
    }
}
