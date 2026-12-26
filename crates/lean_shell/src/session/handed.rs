//! Files that the user has chosen, in a process that can open none: the
//! browser keeps where they are, and gives their bytes when it is asked for a
//! number.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::files::{PickedFile, Stamp};

/// Fills a piece with the bytes of a file from a place on; false if it cannot.
type Fetch = Box<dyn Fn(u64, u64, &mut [u8]) -> bool + Send + Sync>;

/// One process has one browser.
static FETCH: OnceLock<Fetch> = OnceLock::new();

/// In a page process: how the bytes of [`PickedFile::handed`] are had. It gets
/// the number, the first byte, and what is to be filled.
pub fn read_handed_through(fetch: impl Fn(u64, u64, &mut [u8]) -> bool + Send + Sync + 'static) {
    // The first one stays.
    let _ = FETCH.set(Box::new(fetch));
}

/// Reads from the file with this number.
pub(super) fn read(number: u64, start: u64, into: &mut [u8]) -> std::io::Result<()> {
    let done = FETCH.get().is_some_and(|fetch| fetch(number, start, into));
    if done { Ok(()) } else { Err(std::io::Error::other("the browser does not have the file")) }
}

impl PickedFile {
    /// In a page process: a file that the browser knows by this number.
    /// `modified` is in milliseconds since 1970. The name can be a way, see [`PickedFile::within`].
    pub fn handed(number: u64, name: String, size: u64, modified: Option<u64>) -> PickedFile {
        let modified: Option<SystemTime> = modified.and_then(|ms| UNIX_EPOCH.checked_add(Duration::from_millis(ms)));
        // Only what is in a folder has more than a name.
        let within = name.contains('/').then(|| name.clone());
        PickedFile { path: PathBuf::from(name), stamp: Some(Stamp { size, modified, place: (0, 0) }), number: Some(number), within }
    }

    /// The number that the browser has given it, if it is one of those.
    pub fn number(&self) -> Option<u64> {
        self.number
    }

    /// When it was last changed, in milliseconds since 1970.
    pub fn modified_ms(&self) -> Option<u64> {
        let since = self.stamp?.modified?.duration_since(UNIX_EPOCH).ok()?;
        u64::try_from(since.as_millis()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_come_from_the_browser() {
        read_handed_through(|number, start, into| {
            into.iter_mut().zip(start..).for_each(|(b, at)| *b = at as u8);
            number == 7
        });
        let file = PickedFile::handed(7, "a.txt".into(), 10, Some(5000));
        assert_eq!((file.name(), file.size().unwrap(), file.modified_ms()), ("a.txt".to_owned(), 10, Some(5000)));
        let mut two = [0; 2];
        file.read_at(3, &mut two).unwrap();
        assert_eq!(two, [3, 4]);
        // Its name is no path here.
        assert!(file.reader().is_err());
        assert!(PickedFile::handed(8, "/etc/hosts".into(), 10, None).read_at(0, &mut two).is_err());
    }
}
