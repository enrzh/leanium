//! The list of tabs in the profile, which is there after a power cut, too: a new file is forced
//! to the device before it takes the place of the old one. That takes as long as the device
//! wants, so a thread does it, and not more often than every few seconds; only when a house ends
//! somebody waits for it.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use lean_net::Profile;

const SESSION: &str = "session";
/// The file that is there while the windows are.
pub(super) const RUNS: &str = "running";
/// At least so long from one write to the next.
pub(super) const REST: Duration = Duration::from_secs(5);
/// Then it is known what has become of one.
const SOON: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Disk {
    /// What was written last, and whether that went well.
    last: Vec<u8>,
    good: bool,
    /// What the thread is to write.
    wanted: Option<Vec<u8>>,
    /// The mark has been forced to the device, too.
    marked: bool,
}

impl Disk {
    fn write(&mut self, profile: &Profile, bytes: Vec<u8>) {
        self.good = profile.write_own_through(SESSION, &bytes).is_ok();
        self.last = bytes;
    }
}

#[derive(Default)]
pub(super) struct List {
    /// Whoever writes holds it, so nobody but the last one waits for it.
    disk: Arc<Mutex<Disk>>,
    begun: Option<Instant>,
}

fn lock(disk: &Mutex<Disk>) -> MutexGuard<'_, Disk> {
    disk.lock().unwrap_or_else(PoisonError::into_inner)
}

impl List {
    /// Has the list written if it is another one. Returns when to come with it again.
    pub fn put(&mut self, profile: &Profile, bytes: Vec<u8>, now: Instant) -> Option<Instant> {
        let mut disk = match self.disk.try_lock() {
            Ok(disk) => disk,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return Some(now + SOON),
        };
        if disk.last == bytes {
            return None;
        }
        if let Some(at) = self.begun.map(|t| t + REST).filter(|at| now < *at) {
            return Some(at);
        }
        disk.wanted = Some(bytes);
        drop(disk);
        self.begun = Some(now);
        let (disk, profile) = (self.disk.clone(), profile.clone());
        let _ = std::thread::Builder::new().name("tabs".into()).spawn(move || {
            let mut disk = lock(&disk);
            // Somebody may have been faster, or have ended it.
            let Some(bytes) = disk.wanted.take() else { return };
            disk.write(&profile, bytes);
            if !disk.marked {
                disk.marked = profile.write_own_through(RUNS, b"1").is_ok();
            }
        });
        Some(now + SOON)
    }

    /// Writes the last one, if there is one, and waits for that. Nothing is under way then.
    pub fn end(&mut self, profile: &Profile, bytes: Option<Vec<u8>>) {
        let mut disk = lock(&self.disk);
        (disk.wanted, disk.marked) = (None, false);
        if let Some(bytes) = bytes.filter(|b| !disk.good || disk.last != *b) {
            disk.write(profile, bytes);
        }
    }

    /// What to call once somebody else has deleted the file, on whatever thread: it is written
    /// anew then, whoever has written it in the meantime.
    pub fn lost(&self) -> impl FnOnce() + Send + 'static {
        let disk = self.disk.clone();
        move || lock(&disk).last.clear()
    }

    /// Takes it out of the profile.
    pub fn remove(&self, profile: &Profile) {
        let mut disk = lock(&self.disk);
        (disk.wanted, disk.last) = (None, Vec::new());
        let _ = profile.remove_own(SESSION);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_net::ProfileOptions;

    pub(super) struct Dir(pub std::path::PathBuf);

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(super) fn profile(name: &str) -> (Profile, Dir) {
        let dir = Dir(std::env::temp_dir().join(format!("lean_window-list-{name}-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        (Profile::open_with(&dir.0, ProfileOptions::default()).unwrap(), dir)
    }

    pub(super) fn wait_for(profile: &Profile, bytes: &[u8]) {
        let start = Instant::now();
        while profile.read_own(SESSION, 100).as_deref() != Some(bytes) {
            assert!(start.elapsed() < Duration::from_secs(20), "it is not written");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn it_is_written_now_and_then_and_at_the_end() {
        let (profile, _dir) = profile("rest");
        let (mut list, now) = (List::default(), Instant::now());
        assert_eq!(list.put(&profile, b"one".to_vec(), now), Some(now + SOON));
        wait_for(&profile, b"one");
        // Wait until the thread has let go of it, with the mark.
        drop(lock(&list.disk));
        assert_eq!(profile.read_own(RUNS, 16).as_deref(), Some(&b"1"[..]));
        assert_eq!(list.put(&profile, b"one".to_vec(), now), None);
        assert_eq!(list.put(&profile, b"two".to_vec(), now + SOON), Some(now + REST));
        assert_eq!(profile.read_own(SESSION, 100).unwrap(), b"one");
        assert!(list.put(&profile, b"two".to_vec(), now + REST).is_some());
        wait_for(&profile, b"two");
        // The end does not wait for its time, and nothing comes after it.
        list.end(&profile, Some(b"end".to_vec()));
        assert_eq!(profile.read_own(SESSION, 100).unwrap(), b"end");
        assert!(!lock(&list.disk).marked);
        list.remove(&profile);
        assert!(profile.read_own(SESSION, 100).is_none());
        list.end(&profile, None);
        assert!(profile.read_own(SESSION, 100).is_none());
    }

    #[test]
    fn what_was_written_while_all_is_deleted_is_written_again() {
        let (profile, _dir) = profile("lost");
        let (mut list, now) = (List::default(), Instant::now());
        // Another window writes before the file is deleted, which it does not know of.
        let lost = list.lost();
        list.put(&profile, b"one".to_vec(), now);
        wait_for(&profile, b"one");
        drop(lock(&list.disk));
        profile.remove_own(SESSION).unwrap();
        assert_eq!(list.put(&profile, b"one".to_vec(), now + REST), None);
        std::thread::spawn(lost).join().unwrap();
        assert!(list.put(&profile, b"one".to_vec(), now + REST).is_some());
        wait_for(&profile, b"one");
    }

    #[test]
    fn what_cannot_be_written_is_not_tried_for_ever() {
        let profile = Profile::ephemeral();
        let (mut list, now) = (List::default(), Instant::now());
        list.put(&profile, b"one".to_vec(), now);
        let start = Instant::now();
        while list.put(&profile, b"one".to_vec(), now).is_some() {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
