//! Files that are used again and again, of which only some are open at a time. The system
//! gives a program few handles, often 256 for all its files and sockets, and pages may have
//! any number of databases and storage areas. Whoever needs one that is closed by now opens
//! it again and closes the one that was not used for longest.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError, Weak};

/// Most that are open between two uses.
const MOST: usize = 64;

static SHELF: Shelf = Shelf::new(MOST);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Shelf {
    most: usize,
    files: Mutex<Vec<Weak<OpenFile>>>,
    /// Counts the uses.
    clock: AtomicU64,
}

/// A file for reading and writing, which may be closed while nobody uses it. It must stay
/// where it is, or [`moved`](Self::moved) has to be called.
pub(crate) struct OpenFile {
    shelf: Option<&'static Shelf>,
    state: Mutex<(PathBuf, Option<File>)>,
    /// When it was used last.
    used: AtomicU64,
}

impl Shelf {
    const fn new(most: usize) -> Shelf {
        Shelf { most, files: Mutex::new(Vec::new()), clock: AtomicU64::new(0) }
    }

    fn keep(&'static self, path: PathBuf, file: File) -> Arc<OpenFile> {
        self.make_room(1);
        let used = AtomicU64::new(self.clock.fetch_add(1, Ordering::Relaxed));
        let kept = Arc::new(OpenFile { shelf: Some(self), state: Mutex::new((path, Some(file))), used });
        lock(&self.files).push(Arc::downgrade(&kept));
        kept
    }

    /// Closes files until there is room for so many more. One that is in use stays open, so this
    /// never waits for anyone who reads or writes, and may be called by one who does.
    fn make_room(&self, for_new: usize) {
        let mut files = lock(&self.files);
        files.retain(|f| f.strong_count() > 0);
        let mut in_use = 0;
        let mut open: Vec<(u64, Arc<OpenFile>)> = Vec::new();
        for file in files.iter().filter_map(Weak::upgrade) {
            let is_open = match file.state.try_lock() {
                Ok(state) => state.1.is_some(),
                Err(TryLockError::Poisoned(state)) => state.into_inner().1.is_some(),
                Err(TryLockError::WouldBlock) => {
                    in_use += 1;
                    false
                }
            };
            if is_open {
                open.push((file.used.load(Ordering::Relaxed), file));
            }
        }
        open.sort_unstable_by_key(|(used, _)| *used);
        let more = (in_use + open.len() + for_new).saturating_sub(self.most);
        for (_, file) in open.iter().take(more) {
            if let Ok(mut state) = file.state.try_lock() {
                state.1 = None;
            }
        }
    }
}

impl OpenFile {
    /// One that is open, at this place.
    pub fn new(path: &Path, file: File) -> Arc<OpenFile> {
        SHELF.keep(path.to_owned(), file)
    }

    /// One that is only looked into, and stays open for that long.
    pub fn for_now(file: File) -> Arc<OpenFile> {
        Arc::new(OpenFile { shelf: None, state: Mutex::new((PathBuf::new(), Some(file))), used: AtomicU64::new(0) })
    }

    /// Does something with it. Where the file stands is not known.
    pub fn with<R>(&self, f: impl FnOnce(&mut File) -> io::Result<R>) -> io::Result<R> {
        let (path, file) = &mut *lock(&self.state);
        if let Some(shelf) = self.shelf {
            self.used.store(shelf.clock.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
            if file.is_none() {
                // This one counts already, as it is in use.
                shelf.make_room(0);
            }
        }
        let file = match file {
            Some(file) => file,
            None => file.insert(OpenOptions::new().read(true).write(true).open(&*path)?),
        };
        f(file)
    }

    /// It has another name now.
    pub fn moved(&self, to: &Path) {
        lock(&self.state).0 = to.to_owned();
    }

    #[cfg(test)]
    pub fn close(&self) {
        lock(&self.state).1 = None;
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Seek, SeekFrom, Write};

    use super::*;

    fn is_open(file: &OpenFile) -> bool {
        lock(&file.state).1.is_some()
    }

    #[test]
    fn only_some_are_open_and_all_can_be_used() {
        let dir = std::env::temp_dir().join(format!("lean_shell-open-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shelf: &'static Shelf = Box::leak(Box::new(Shelf::new(3)));
        let files: Vec<_> = (0..10u8)
            .map(|i| {
                let path = dir.join(i.to_string());
                let file = OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
                shelf.keep(path, file)
            })
            .collect();
        let count = || files.iter().filter(|f| is_open(f)).count();
        assert_eq!(count(), 3);
        for round in 0..3u8 {
            for (i, file) in files.iter().enumerate() {
                file.with(|f| {
                    f.seek(SeekFrom::End(0))?;
                    f.write_all(&[i as u8 + round])
                })
                .unwrap();
                assert!(count() <= 3 && is_open(file));
            }
        }
        for (i, file) in files.iter().enumerate() {
            let mut all = Vec::new();
            file.with(|f| {
                f.seek(SeekFrom::Start(0))?;
                f.read_to_end(&mut all)
            })
            .unwrap();
            assert_eq!(all, [i as u8, i as u8 + 1, i as u8 + 2]);
        }
        // One that is in use stays, also if there are too many.
        files[0].with(|_| files[1].with(|_| files[2].with(|_| files[3].with(|_| Ok(()))))).unwrap();
        // The one that was used last is the last to go.
        files[4].with(|_| Ok(())).unwrap();
        files[5].with(|_| Ok(())).unwrap();
        files[6].with(|_| Ok(())).unwrap();
        assert!(count() == 3 && is_open(&files[4]) && is_open(&files[5]) && is_open(&files[6]));
        // Another name, and none at all.
        std::fs::rename(dir.join("0"), dir.join("new")).unwrap();
        files[0].moved(&dir.join("new"));
        assert!(files[0].with(|_| Ok(())).is_ok());
        files[1].close();
        std::fs::remove_file(dir.join("1")).unwrap();
        assert!(files[1].with(|_| Ok(())).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
