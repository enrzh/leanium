//! The window's end of the recovery after a crash; the other one is in
//! [`recover`](crate::recover).

use std::ffi::OsString;
use std::io::Write;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use lean_sys::KEY;

use crate::recover::Saved;

/// Time between two looks at what has changed in the tabs. Pages that come or
/// go are told at once.
const LOOK: Duration = Duration::from_millis(250);

/// How the window comes back after a crash.
#[derive(Clone, Debug)]
pub struct Recovery {
    /// `leanium-watch`.
    pub watcher: PathBuf,
    /// What it starts after a crash, and with which arguments.
    pub window: PathBuf,
    /// See `window`.
    pub args: Vec<OsString>,
}

/// Keeps a watcher up to date. Nothing of it is on the way of the user: another
/// thread starts the watcher, after the first frame, and writes to it.
pub(crate) struct Keeper {
    how: Option<Recovery>,
    lists: Option<Sender<Vec<u8>>>,
    /// What was sent last.
    sent: Saved,
    /// The pages in it.
    pages: Vec<[u64; 2]>,
    looked: Option<Instant>,
    /// Something may have changed since.
    pending: bool,
    pub crashes: Vec<u64>,
}

impl Keeper {
    pub fn new(how: Recovery, crashes: Vec<u64>) -> Keeper {
        Keeper { how: Some(how), lists: None, sent: Saved::default(), pages: Vec::new(), looked: None, pending: true, crashes }
    }

    /// Starts the watcher, unless that was done. Without one, all goes on as if
    /// there were no recovery.
    pub fn start(&mut self) {
        let Some(how) = self.how.take() else { return };
        let (lists, all) = channel();
        let thread = std::thread::Builder::new().name("watched".into()).stack_size(128 << 10);
        if thread.spawn(move || serve(&how, &all)).is_ok() {
            self.lists = Some(lists);
        }
    }

    /// When to look again although nothing happens.
    pub fn wake_at(&self) -> Option<Instant> {
        self.looked.filter(|_| self.pending && self.lists.is_some()).map(|t| t + LOOK)
    }

    /// Sends what has changed. `pages` are those there are, `save` tells the rest.
    pub fn look(&mut self, now: Instant, pages: impl Iterator<Item = [u64; 2]> + Clone, save: impl FnOnce() -> Saved) {
        let Some(lists) = &self.lists else { return };
        let same = pages.clone().eq(self.pages.iter().copied());
        if same && self.looked.is_some_and(|t| now < t + LOOK) {
            self.pending = true;
            return;
        }
        if !same {
            self.pages = pages.collect();
        }
        self.looked = Some(now);
        self.pending = false;
        let saved = Saved { crashes: self.crashes.clone(), ..save() };
        if saved != self.sent {
            if lists.send(saved.to_bytes()).is_err() {
                // The watcher is gone.
                self.lists = None;
            }
            self.sent = saved;
        }
    }
}

/// Starts the watcher and writes to it until one of both ends.
fn serve(how: &Recovery, lists: &Receiver<Vec<u8>>) {
    // Against chance only: titles and addresses are up to pages, and one of
    // them must not look like the record of a crash.
    let mut key = [0; KEY];
    for half in key.chunks_exact_mut(8) {
        use std::hash::{BuildHasher, Hasher};
        let random = std::collections::hash_map::RandomState::new().build_hasher().finish();
        half.copy_from_slice(&random.to_ne_bytes());
    }
    let child = Command::new(&how.watcher)
        .arg(key.iter().map(|b| format!("{b:02x}")).collect::<String>())
        .arg(&how.window)
        .args(&how.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return };
    let Some(mut pipe) = child.stdin.take() else { return };
    let told = pipe.as_fd().try_clone_to_owned().and_then(|p| lean_sys::tell_crashes(p, &key));
    // Whenever it ends, it is not to stay in the table of processes. Nothing
    // else would notice that before the list changes.
    let end = move || {
        let _ = child.wait();
        lean_sys::keep_crashes_quiet();
    };
    let _ = std::thread::Builder::new().name("watcher".into()).stack_size(64 << 10).spawn(end);
    while let (true, Ok(mut list)) = (told.is_ok(), lists.recv()) {
        // Only the last one counts.
        while let Ok(newer) = lists.try_recv() {
            list = newer;
        }
        if pipe.write_all(&list).is_err() {
            // It has ended.
            return;
        }
    }
}
