//! Files and folders for pages, see `crate::handles`: the dialogs, the question whether a page may
//! change what it has been given, and the thread for each page that does the rest.
//!
//! A dialog comes only for the page in front, just after the user has done something there, and
//! one at a time. All ends with the page. There is no thread before a page has got something.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lean_shell::session::{Command, FOR_HANDLE};

use super::asks::PATIENCE;
use super::permissions::{About, Question};
use super::{Browser, ACTIVATION};
use crate::handles::{home, Choice, Reply, Shelf, Worker};
use crate::page::PageId;
use crate::permissions::Kind;

/// So long after a dialog the page can ask whether it may change what was chosen there.
const FRESH: Duration = Duration::from_secs(5);
/// Longest name in a question.
const MAX_SHOWN: usize = 40;

/// Asks the user for a folder, with a sentence that says what for, and waits for the answer.
#[derive(Clone)]
pub struct FolderChooser(pub Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>);

impl std::fmt::Debug for FolderChooser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FolderChooser")
    }
}

impl FolderChooser {
    /// The dialog of the system.
    pub fn of_system() -> Option<FolderChooser> {
        const SCRIPT: &str = "on run argv
return POSIX path of (choose folder with prompt (item 1 of argv)) & character id 0
end run";
        cfg!(target_os = "macos").then(|| {
            FolderChooser(Arc::new(|prompt| {
                let out = std::process::Command::new("/usr/bin/osascript").args(["-e", SCRIPT, prompt]).output().ok()?;
                let text = String::from_utf8(out.stdout).ok().filter(|_| out.status.success())?;
                text.split_once('\0').map(|(path, _)| path).filter(|p| p.starts_with('/')).map(PathBuf::from)
            }))
        })
    }
}

/// What one page has.
pub(super) struct Drawer {
    page: PageId,
    shelf: Arc<Mutex<Shelf>>,
    /// Orders for its thread, once there is one.
    orders: Option<Sender<(u32, String)>>,
    /// Answers, and whether they are those of a dialog.
    back: Sender<(u32, Reply, bool)>,
    answers: Receiver<(u32, Reply, bool)>,
    /// When the user has chosen something for it.
    chosen: Option<Instant>,
}

impl Drop for Drawer {
    fn drop(&mut self) {
        self.shelf.lock().unwrap_or_else(PoisonError::into_inner).close();
    }
}

#[derive(Default)]
pub(super) struct State {
    drawers: Vec<Drawer>,
    /// A dialog is open.
    asks: Arc<AtomicBool>,
}

impl Browser {
    /// What this page has, for another window.
    pub(super) fn take_drawer(&mut self, page: PageId) -> Option<Drawer> {
        let all = &mut self.handles.drawers;
        all.iter().position(|d| d.page == page).map(|at| all.swap_remove(at))
    }

    /// That comes from another window, with all that is under way: the threads answer to it.
    pub(super) fn put_drawer(&mut self, drawer: Drawer) {
        self.handles.drawers.push(drawer);
    }

    fn drawer(&mut self, page: PageId) -> &mut Drawer {
        // A private window has none of its own, but there is that of the others.
        let profile = self.home_profile().path().map(Path::to_owned);
        let all = &mut self.handles.drawers;
        let at = all.iter().position(|d| d.page == page).unwrap_or_else(|| {
            let (back, answers) = channel();
            let shelf = Shelf::new(home().as_deref(), profile.as_deref());
            all.push(Drawer { page, shelf: Arc::new(Mutex::new(shelf)), orders: None, back, answers, chosen: None });
            all.len() - 1
        });
        &mut all[at]
    }

    /// The page at this place wants something with files. `None`: it gets an answer later, or a
    /// question has come up.
    pub(super) fn heed_files(&mut self, index: usize, number: u32, origin: String, words: String, now: Instant) -> Option<String> {
        let refused = || Some("-NotAllowedError:the page may not do this now".to_owned());
        let Some(page) = self.tabs.get(index).and_then(|t| t.shown.as_ref()).map(|s| s.page.id) else { return refused() };
        let (verb, rest) = words.split_once('\n').unwrap_or((&words, ""));
        let how = match verb {
            "open" => Choice::Open,
            "save" => Choice::Save,
            "folder" => Choice::Folder,
            "allow" => return self.ask_about(index, page, (number, origin, rest), false, now),
            "show" => return self.ask_about(index, page, (number, origin, rest), true, now),
            "keep" => return Some(self.keep_handle(page, &origin, rest)),
            "take" => {
                let found = self.store().shelved.get(&origin, rest);
                let reply = match found {
                    Some((path, is_folder)) => self.drawer(page).shelf.lock().unwrap_or_else(PoisonError::into_inner).recall(path, is_folder),
                    None => Reply::Failed("NotFoundError", "the browser does not know this file any more"),
                };
                return reply.text();
            }
            _ => {
                // Before a dialog there is nothing to do anything with.
                if self.handles.drawers.iter().all(|d| d.page != page) {
                    return refused();
                }
                let waker = self.waker.clone();
                let drawer = self.drawer(page);
                let orders = drawer.orders.get_or_insert_with(|| {
                    let (orders, wants) = channel::<(u32, String)>();
                    let (shelf, back) = (drawer.shelf.clone(), drawer.back.clone());
                    // Without a thread nobody listens, which is seen below.
                    let _ = std::thread::Builder::new().name("handles".into()).spawn(move || {
                        let mut worker = Worker::default();
                        for (number, words) in wants {
                            if back.send((number, worker.work(&shelf, &words), false)).is_err() {
                                break;
                            }
                            waker();
                        }
                    });
                    orders
                });
                return if orders.send((number, words)).is_ok() { None } else { refused() };
            }
        };
        if !self.just_used(index, now) || self.handles.asks.load(Ordering::Acquire) {
            return refused();
        }
        let (chooser, saver, folders) = (self.options.chooser.clone(), self.options.saver.clone(), self.options.folders.clone());
        let is_there = match how {
            Choice::Open => chooser.is_some(),
            Choice::Save => saver.is_some(),
            Choice::Folder => folders.is_some(),
        };
        if !is_there {
            return refused();
        }
        self.leave_fullscreen();
        let (waker, asks) = (self.waker.clone(), self.handles.asks.clone());
        let drawer = self.drawer(page);
        let (shelf, back) = (drawer.shelf.clone(), drawer.back.clone());
        let rest = rest.to_owned();
        asks.store(true, Ordering::Release);
        let still = asks.clone();
        let begun = std::thread::Builder::new().name("handles-dialog".into()).spawn(move || {
            let paths = match how {
                Choice::Open => chooser.map(|c| (c.0)(rest == "1")).unwrap_or_default(),
                Choice::Save => saver.and_then(|s| (s.0)(&lean_net::safe_file_name(&rest))).into_iter().collect(),
                Choice::Folder => {
                    let prompt = format!("{origin} gets to see all that is in this folder");
                    folders.and_then(|f| (f.0)(&prompt)).into_iter().collect()
                }
            };
            let reply = shelf.lock().unwrap_or_else(PoisonError::into_inner).choose(paths, how);
            asks.store(false, Ordering::Release);
            let _ = back.send((number, reply, true));
            waker();
        });
        if begun.is_err() {
            still.store(false, Ordering::Release);
            return refused();
        }
        None
    }

    /// The page has put one into a database, by a name of its own.
    fn keep_handle(&mut self, page: PageId, origin: &str, words: &str) -> String {
        let drawer = self.handles.drawers.iter().find(|d| d.page == page);
        let place = words.split_once('\n').zip(drawer).and_then(|((handle, name), d)| {
            let (path, is_folder) = d.shelf.lock().unwrap_or_else(PoisonError::into_inner).place(handle)?;
            Some((name, path, is_folder))
        });
        let mut store = self.store();
        let kept = place.is_some_and(|(name, path, is_folder)| store.shelved.put(origin, name, &path, is_folder));
        if kept {
            // A private window has it as long as it is open.
            store.shelved.keep(self.shared.client.profile());
            "+".into()
        } else {
            "-NotAllowedError:this cannot be kept".into()
        }
    }

    /// Whether the user has just done something in the page in front. It counts once.
    pub(super) fn just_used(&mut self, index: usize, now: Instant) -> bool {
        let (front, since) = (index == self.active && self.in_front, self.in_front_since);
        let touched = self.tabs.get_mut(index).and_then(|t| t.shown.as_mut()).filter(|_| front).and_then(|s| s.touched.take());
        touched.is_some_and(|at| at >= since && now.saturating_duration_since(at) < ACTIVATION)
    }

    /// Asks the user whether the page may change this, or only see it.
    fn ask_about(&mut self, index: usize, page: PageId, (number, origin, handle): (u32, String, &str), sees: bool, now: Instant) -> Option<String> {
        let refused = || Some("-NotAllowedError:the page may not ask for this now".to_owned());
        let drawer = self.handles.drawers.iter_mut().find(|d| d.page == page);
        let Some(drawer) = drawer else { return refused() };
        let (about, seen) = {
            let shelf = drawer.shelf.lock().unwrap_or_else(PoisonError::into_inner);
            (shelf.about(handle), shelf.sees(handle))
        };
        let Some((name, is_folder, may)) = about else { return refused() };
        let may = if sees { seen } else { may && seen };
        if may {
            return Some("+granted".into());
        }
        // What he has just chosen he may be asked about at once.
        let fresh = drawer.chosen.take().is_some_and(|at| now.saturating_duration_since(at) < FRESH) && index == self.active && self.in_front;
        let waits = self.tabs.get(index).and_then(|t| t.wish.as_ref()).is_some_and(|q| q.page == page);
        if waits || !fresh && !self.just_used(index, now) {
            return refused();
        }
        self.leave_fullscreen();
        // Without what would make it read as another one.
        let mut name: String = lean_net::safe_file_name(&name);
        if name.chars().count() > MAX_SHOWN {
            let end = name.chars().rev().take(MAX_SHOWN / 2).collect::<Vec<_>>();
            name = name.chars().take(MAX_SHOWN / 2 - 1).chain(['\u{2026}']).chain(end.into_iter().rev()).collect();
        }
        let question = Question { version: None, rich: false, page, numbers: vec![number], kind: Kind::Files, origin, until: now + PATIENCE, since: None, about: Some(About { name, is_folder, sees, handle: handle.to_owned() }), more: None };
        self.tabs.get_mut(index)?.wish = Some(question);
        self.toolbar_dirty = true;
        None
    }

    /// The user has said whether the page may change this, or see it. Returns the answer for the
    /// page.
    pub(super) fn let_have(&mut self, page: PageId, about: &About, allowed: bool) -> String {
        if allowed {
            let mut shelf = self.drawer(page).shelf.lock().unwrap_or_else(PoisonError::into_inner);
            if about.sees { shelf.wake(&about.handle) } else { shelf.allow(&about.handle) }
        }
        if allowed { "+granted".into() } else { "+denied".into() }
    }

    /// Hands on what has been done, and forgets the pages that are gone.
    pub(super) fn tend_handles(&mut self, now: Instant) {
        if self.handles.drawers.is_empty() {
            return;
        }
        let tabs = &self.tabs;
        self.handles.drawers.retain_mut(|d| {
            let Some(shown) = tabs.iter().filter_map(|t| t.shown.as_ref()).find(|s| s.page.id == d.page) else { return false };
            for (number, reply, is_chosen) in d.answers.try_iter() {
                if let Reply::File(path) = reply {
                    shown.page.send(Command::Files { ask: FOR_HANDLE | u64::from(number), paths: vec![path] });
                    continue;
                }
                if is_chosen && matches!(reply, Reply::Done(_)) {
                    d.chosen = Some(now);
                }
                shown.page.send(Command::Permission { number, answer: reply.text() });
            }
            true
        });
    }
}
