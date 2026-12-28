//! Keep the writable name inside a private directory on the destination volume.
//! Pin both directories across checks, publication and cleanup.
use super::identity;
use nix::fcntl::{openat, AtFlags, OFlag};
use nix::sys::stat::{fstatat, mkdirat, Mode, SFlag};
use nix::unistd::{geteuid, unlinkat, UnlinkatFlags};
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const DATA: &str = "data.part";
const PREFIX: &str = ".leanium-";

pub(super) struct Folder {
    root: File,
    private: File,
    name: String,
}

impl Folder {
    fn open(root: File, name: String) -> io::Result<Self> {
        let flags = OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        let private = File::from(openat(&root, name.as_str(), flags, Mode::empty())?);
        let m = private.metadata()?;
        if m.uid() != geteuid().as_raw() || m.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self {
            root,
            private,
            name,
        })
    }

    fn remove_folder(&self) {
        let Ok(current) = fstatat(&self.root, self.name.as_str(), AtFlags::AT_SYMLINK_NOFOLLOW)
        else {
            return;
        };
        let Ok(original) = self.private.metadata() else {
            return;
        };
        if current.st_dev as u64 == original.dev() && current.st_ino as u64 == original.ino() {
            let _ = unlinkat(&self.root, self.name.as_str(), UnlinkatFlags::RemoveDir);
        }
    }

    pub(super) fn discard(&self) {
        if unlinkat(&self.private, DATA, UnlinkatFlags::NoRemoveDir).is_ok() {
            self.remove_folder();
        }
    }

    pub(super) fn publish(&self, dir: &Path, name: &str) -> io::Result<PathBuf> {
        let (path, ()) = lean_net::with_unique_name(dir, name, |path| {
            let target = Path::new(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
            #[cfg(target_os = "macos")]
            return lean_sys::download::publish(&self.private, c"data.part", &self.root, target);
            #[cfg(not(target_os = "macos"))]
            nix::unistd::linkat(&self.private, DATA, &self.root, target, AtFlags::empty())
                .map_err(Into::into)
        })?;
        #[cfg(target_os = "macos")]
        self.remove_folder();
        #[cfg(not(target_os = "macos"))]
        self.discard();
        Ok(path)
    }
}

pub(super) fn mark(file: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    lean_sys::download::quarantine(file, &super::quarantine())?;
    #[cfg(not(target_os = "macos"))]
    let _ = file;
    Ok(())
}

pub(super) fn new_part(dir: &Path) -> io::Result<(PathBuf, File, String)> {
    let dir = dir.canonicalize()?;
    let root = File::open(&dir)?;
    let name = format!("{PREFIX}{}", crate::session::random_name());
    mkdirat(&root, name.as_str(), Mode::S_IRWXU)?;
    let folder = Folder::open(root, name)?;
    let flags = OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_CLOEXEC;
    let file = match openat(&folder.private, DATA, flags, Mode::S_IRUSR | Mode::S_IWUSR) {
        Ok(fd) => File::from(fd),
        Err(e) => {
            folder.remove_folder();
            return Err(e.into());
        }
    };
    let id = (|| {
        mark(&file)?;
        identity(&file.metadata()?).ok_or_else(|| io::Error::other("invalid download file"))
    })()
    .inspect_err(|_| folder.discard())?;
    Ok((dir.join(folder.name).join(DATA), file, id))
}

// Only a confirmed mismatch or missing part permits starting over.
pub(super) fn verified(
    part: Option<&Path>,
    expected: Option<&str>,
) -> io::Result<Option<(Folder, File, u64)>> {
    let (Some(part), Some(expected)) = (part, expected) else {
        return Ok(None);
    };
    let Some(parent) = part.parent() else {
        return Ok(None);
    };
    let Some(name) = parent.file_name().and_then(|n| n.to_str()) else {
        return Ok(None);
    };
    // Never claim a legacy .part in a public directory.
    if !name.starts_with(PREFIX) || part.file_name() != Some(std::ffi::OsStr::new(DATA)) {
        return Ok(None);
    }
    let root = File::open(parent.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let check = || -> io::Result<_> {
        let folder = Folder::open(root, name.into())?;
        let stat = fstatat(&folder.private, DATA, AtFlags::AT_SYMLINK_NOFOLLOW)?;
        if SFlag::from_bits_truncate(stat.st_mode) != SFlag::S_IFREG || stat.st_nlink != 1 {
            return Ok(None);
        }
        let flags = OFlag::O_WRONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
        let file = File::from(openat(&folder.private, DATA, flags, Mode::empty())?);
        let meta = file.metadata()?;
        Ok((identity(&meta).as_deref() == Some(expected)).then_some((folder, file, meta.len())))
    };
    match check() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result,
    }
}
