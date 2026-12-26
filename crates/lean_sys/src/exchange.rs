//! Two folders that take the place of each other in one step.

use std::io;
use std::path::Path;

/// Exchanges what is at `a` and at `b`, which have to be on one volume. There is no moment at
/// which one of the names leads nowhere, whatever happens.
///
/// # Errors
///
/// Those of the system; [`io::ErrorKind::Unsupported`] where there is no such thing. Then
/// everything is as it was.
#[cfg(target_os = "macos")]
pub fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let name = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput));
    let (a, b) = (name(a)?, name(b)?);
    // SAFETY: both are strings that end with a zero and live until the call is over.
    let done = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) };
    if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Not on this system.
///
/// # Errors
///
/// Always.
#[cfg(not(target_os = "macos"))]
pub fn exchange(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn folders_change_places_or_stay() {
        let dir = std::env::temp_dir().join(format!("lean_sys-exchange-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (a, b) = (dir.join("a"), dir.join("b"));
        for d in [&a, &b] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("name"), d.file_name().unwrap().as_encoded_bytes()).unwrap();
        }
        exchange(&a, &b).unwrap();
        assert_eq!((std::fs::read(a.join("name")).unwrap(), std::fs::read(b.join("name")).unwrap()), (b"b".to_vec(), b"a".to_vec()));
        assert_eq!(exchange(&a, &dir.join("none")).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(std::fs::read(a.join("name")).unwrap(), b"b");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
