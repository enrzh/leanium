//! Files that are being saved, and the list of them.
//!
//! Each has a thread that writes it while it arrives. The list shows how far it
//! is, and offers what can be done: to cancel, to go on, to save what a page has
//! started without the user, and to open the folder. No file is ever opened.
//!
//! A page may start one download for each click or key press. All others wait
//! in the list until the user agrees.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_net::{CancelHandle, Client, DownloadProgress};
use lean_shell::download::{Answer, Offer, Partial, Save, Stopped};
use lean_shell::session::{Arrived, Navigation, Reply, SessionOptions};

use crate::page::Waker;

/// Files at the same time.
const MAX_RUNNING: usize = 8;
/// Entries of the list. The oldest that have ended go first.
const MAX_LISTED: usize = 50;
/// Entries that wait for the user; more are dropped without a word.
const MAX_WAITING: usize = 5;
/// Entries of files that will not come. More are dropped, so that a page cannot
/// push out others with them.
const MAX_FAILED: usize = 5;
/// Time between two reports of a transfer.
const REPORT: Duration = Duration::from_millis(100);

/// What a thread works on.
enum Source {
    Save(Save),
    Partial(Partial),
}

/// How a download is.
enum Stage {
    /// The user has not agreed yet.
    Waiting(Source),
    Running(DownloadProgress),
    Stopped(String, Option<Partial>),
    /// It has never begun.
    Failed(String),
    Done,
}

struct State {
    name: String,
    stage: Stage,
    cancel: CancelHandle,
}

/// One entry.
#[derive(Clone)]
struct Item(Arc<Mutex<State>>);

impl Item {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_running(&self) -> bool {
        matches!(self.lock().stage, Stage::Running(_))
    }
}

/// What can be done with an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Save it after all.
    Save,
    /// End the transfer.
    Cancel,
    /// Go on where it has ended.
    Resume,
    /// Take it off the list. What there is of an unfinished file goes too.
    Remove,
}

impl Act {
    /// What is on the button.
    pub fn label(self) -> &'static str {
        match self {
            Act::Save => "Save",
            Act::Cancel => "Cancel",
            Act::Resume => "Resume",
            Act::Remove => "Remove",
        }
    }
}

/// A line of the list.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// The name of the file.
    pub name: String,
    /// How it is.
    pub state: String,
    /// How much of it is there, from 0 to 1, if that is known.
    pub part: Option<f32>,
    /// What can be done.
    pub acts: Vec<Act>,
}

/// All downloads of a profile. A clone is the same list, for another window.
#[derive(Clone)]
pub struct Downloads {
    dir: Option<PathBuf>,
    list: Rc<RefCell<List>>,
    client: Arc<Client>,
    session: SessionOptions,
    waker: Waker,
    /// How often something has changed,
    news: Arc<AtomicU64>,
    /// and how much of that this window knows.
    known: Cell<u64>,
}

#[derive(Default)]
struct List {
    items: Vec<Item>,
    /// The clicks and key presses that have started one each.
    used: Vec<Instant>,
}

/// They end with the last window.
impl Drop for List {
    fn drop(&mut self) {
        let running: Vec<Item> = self.items.drain(..).filter(Item::is_running).collect();
        running.iter().for_each(|i| i.lock().cancel.cancel());
        // They delete what is not complete.
        let end = Instant::now() + Duration::from_millis(200);
        while running.iter().any(Item::is_running) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// How many clicks are remembered. Answers may come long after their click, and
/// out of order.
const MAX_USED: usize = 64;

/// Whether two instants are of one click or key press: a frame and the page
/// around it hear of it one after the other.
fn same_touch(a: Instant, b: Instant) -> bool {
    a.max(b) - a.min(b) < Duration::from_millis(50)
}

impl Downloads {
    /// Files go to `dir`; without one, nothing is saved.
    pub fn new(dir: Option<PathBuf>, client: Arc<Client>, session: SessionOptions, waker: Waker) -> Downloads {
        Downloads { dir, list: Rc::default(), client, session, waker, news: Arc::default(), known: Cell::new(0) }
    }

    /// Whether the list looks different than when this was last asked.
    pub fn has_news(&self) -> bool {
        let now = self.news.load(Ordering::Acquire);
        self.known.replace(now) != now
    }

    /// Whether there is anything on the list.
    pub fn is_empty(&self) -> bool {
        self.list.borrow().items.is_empty()
    }

    /// How many are under way.
    pub fn running(&self) -> usize {
        self.list.borrow().items.iter().filter(|i| i.is_running()).count()
    }

    /// Where the files go.
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Something is to be saved.
    pub fn add(&mut self, save: Save) {
        let (mut name, by_user, touched) = match &save {
            Save::Fetch(to) => (name_of(to), to.initiator.is_none(), to.touched),
            Save::Take(offer) => {
                let Some(answer) = offer.take() else { return };
                let about = (answer.name().to_owned(), answer.typed(), answer.touched());
                return self.put(Source::Save(Save::Take(Offer::from(answer))), about);
            }
            Save::Failed { name, why } => return self.note(name, why),
        };
        if name.is_empty() {
            name = "download".into();
        }
        self.put(Source::Save(save), (name, by_user, touched));
    }

    /// Lists a file that will not come.
    fn note(&mut self, name: &str, why: &str) {
        let failed = self.list.borrow().items.iter().filter(|i| matches!(i.lock().stage, Stage::Failed(_))).count();
        if failed >= MAX_FAILED || !self.make_room() {
            return;
        }
        let name = match name.trim() {
            "" => "download".to_owned(),
            name => lean_net::safe_file_name(name),
        };
        let state = State { name, stage: Stage::Failed(why.to_owned()), cancel: CancelHandle::new() };
        self.list.borrow_mut().items.push(Item(Arc::new(Mutex::new(state))));
        self.news.fetch_add(1, Ordering::AcqRel);
    }

    /// Takes an old entry off a full list. `false` if none is over.
    fn make_room(&mut self) -> bool {
        let items = &mut self.list.borrow_mut().items;
        if items.len() < MAX_LISTED {
            return true;
        }
        let over = |i: &Item| matches!(i.lock().stage, Stage::Done | Stage::Stopped(..) | Stage::Failed(_));
        let old = items.iter().position(over).map(|old| items.remove(old));
        old.is_some()
    }

    fn put(&mut self, source: Source, (name, by_user, touched): (String, bool, Option<Instant>)) {
        let agreed = by_user || touched.is_some_and(|at| !self.list.borrow().used.iter().any(|&u| same_touch(u, at)));
        if agreed {
            let used = &mut self.list.borrow_mut().used;
            used.extend(touched);
            if used.len() > MAX_USED {
                used.remove(0);
            }
        } else {
            let waiting = self.list.borrow().items.iter().filter(|i| matches!(i.lock().stage, Stage::Waiting(_))).count();
            if waiting >= MAX_WAITING {
                return;
            }
        }
        // Nobody holds a connection for the user's answer, if it can be had
        // again.
        let source = match source {
            Source::Save(Save::Take(offer)) if !agreed => match offer.take().map(Answer::later) {
                Some(Ok(partial)) => Source::Partial(partial),
                Some(Err(answer)) => Source::Save(Save::Take(Offer::from(*answer))),
                None => return,
            },
            source => source,
        };
        if !self.make_room() {
            return;
        }
        let item = Item(Arc::new(Mutex::new(State { name, stage: Stage::Waiting(source), cancel: CancelHandle::new() })));
        self.list.borrow_mut().items.push(item.clone());
        self.news.fetch_add(1, Ordering::AcqRel);
        if agreed {
            self.start(&item);
        }
    }

    /// Starts what waits, or goes on with what has ended.
    fn start(&mut self, item: &Item) {
        let running = self.running();
        let mut state = item.lock();
        let empty = Stage::Running(DownloadProgress { received: 0, total: None });
        let source = match std::mem::replace(&mut state.stage, empty) {
            Stage::Waiting(source) => source,
            Stage::Stopped(_, Some(partial)) => Source::Partial(partial),
            other => {
                state.stage = other;
                return;
            }
        };
        let why = match &self.dir {
            None => Some("there is no folder for downloads"),
            Some(_) if running >= MAX_RUNNING => Some("too many files at the same time"),
            Some(_) => None,
        };
        let (Some(dir), None) = (self.dir.clone(), why) else {
            let partial = match source {
                Source::Partial(partial) => Some(partial),
                Source::Save(_) => None,
            };
            state.stage = Stage::Stopped(why.unwrap_or_default().into(), partial);
            return;
        };
        state.cancel = match &source {
            Source::Save(Save::Take(offer)) => offer.cancel_handle(),
            _ => CancelHandle::new(),
        };
        let cancel = state.cancel.clone();
        drop(state);
        let (client, session, news, waker, theirs) =
            (self.client.clone(), self.session.clone(), self.news.clone(), self.waker.clone(), item.clone());
        let begun = std::thread::Builder::new().name("download".into()).spawn(move || {
            let mut told = Instant::now();
            let progress = |p: &DownloadProgress| {
                let mut state = theirs.lock();
                let first = matches!(&state.stage, Stage::Running(old) if old.total != p.total);
                state.stage = Stage::Running(*p);
                let go = !state.cancel.is_cancelled();
                drop(state);
                if first || told.elapsed() >= REPORT {
                    told = Instant::now();
                    news.fetch_add(1, Ordering::AcqRel);
                    waker();
                }
                go
            };
            let done = match source {
                Source::Partial(partial) => partial.go_on(&client, &dir, cancel, progress),
                Source::Save(Save::Take(offer)) => match offer.take() {
                    Some(answer) => answer.save(&dir, progress),
                    None => Err(Stopped { why: "it is gone".into(), partial: None }),
                },
                // It is on the list only, see `note`.
                Source::Save(Save::Failed { why, .. }) => Err(Stopped { why, partial: None }),
                Source::Save(Save::Fetch(to)) => match Arrived::ask(&client, &to, session, cancel) {
                    Ok(Reply::File(answer)) => {
                        theirs.lock().name = answer.name().to_owned();
                        answer.save(&dir, progress)
                    }
                    Ok(_) => Err(Stopped { why: "there is nothing to save".into(), partial: None }),
                    Err(e) => Err(Stopped { why: e.to_string(), partial: None }),
                },
            };
            let mut state = theirs.lock();
            state.stage = match done {
                Ok(path) => {
                    if let Some(name) = path.file_name() {
                        state.name = name.to_string_lossy().into_owned();
                    }
                    Stage::Done
                }
                Err(Stopped { why, partial }) if !state.cancel.is_cancelled() => Stage::Stopped(why, partial),
                Err(Stopped { partial, .. }) => Stage::Stopped("Cancelled".into(), partial),
            };
            drop(state);
            news.fetch_add(1, Ordering::AcqRel);
            waker();
        });
        if begun.is_err() {
            item.lock().stage = Stage::Stopped("there are too many threads".into(), None);
        }
        self.news.fetch_add(1, Ordering::AcqRel);
    }

    /// Does what a button says. The newest entry is number 0.
    pub fn act(&mut self, row: usize, act: Act) {
        let found = {
            let items = &self.list.borrow().items;
            items.len().checked_sub(row + 1).and_then(|at| Some((at, items.get(at)?.clone())))
        };
        let Some((at, item)) = found else { return };
        match act {
            // The user has said so.
            Act::Save | Act::Resume => self.start(&item),
            Act::Cancel => item.lock().cancel.cancel(),
            Act::Remove => {
                item.lock().cancel.cancel();
                drop(self.list.borrow_mut().items.remove(at));
            }
        }
        self.news.fetch_add(1, Ordering::AcqRel);
    }

    /// The list, newest first.
    pub fn rows(&self) -> Vec<Row> {
        self.list.borrow().items.iter().rev().map(|i| row(&i.lock())).collect()
    }

    /// Shows the folder in the file manager of the system.
    pub fn open_folder(&self) {
        let Some(dir) = self.dir.as_ref().and_then(|d| d.canonicalize().ok()).filter(|d| d.is_dir()) else { return };
        let tool = if cfg!(target_os = "macos") { "/usr/bin/open" } else { "xdg-open" };
        // Somebody has to wait for it, or it stays as a zombie.
        let _ = std::thread::Builder::new().name("folder".into()).spawn(move || {
            let _ = std::process::Command::new(tool).arg(dir).status();
        });
    }
}

/// What a file is called before its answer is here.
fn name_of(to: &Navigation) -> String {
    let named = to.download.as_deref().map(str::trim).filter(|n| !n.is_empty());
    named.map_or_else(|| lean_net::suggested_file_name(None, &to.url, ""), lean_net::safe_file_name)
}

fn row(state: &State) -> Row {
    let (text, part, acts) = match &state.stage {
        Stage::Waiting(_) => ("A page wants to save this".to_owned(), None, vec![Act::Save, Act::Remove]),
        Stage::Running(DownloadProgress { received, total: Some(total) }) => {
            let part = *received as f32 / (*total).max(1) as f32;
            (format!("{} of {}", size(*received), size(*total)), Some(part.min(1.0)), vec![Act::Cancel])
        }
        Stage::Running(p) => (size(p.received), None, vec![Act::Cancel]),
        Stage::Stopped(why, partial) => {
            let again = partial.as_ref().is_some_and(Partial::can_go_on);
            (why.clone(), None, if again { vec![Act::Resume, Act::Remove] } else { vec![Act::Remove] })
        }
        Stage::Failed(why) => (why.clone(), None, vec![Act::Remove]),
        Stage::Done => ("Saved".to_owned(), None, vec![Act::Remove]),
    };
    Row { name: state.name.clone(), state: text, part, acts }
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} bytes"),
        1_000..1_000_000 => format!("{} KB", bytes / 1_000),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.2} GB", bytes as f64 / 1e9),
    }
}

/// The user's folder for downloads.
pub fn default_dir() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let home = || var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|h| h.join("Downloads"));
    var("XDG_DOWNLOAD_DIR").filter(|_| cfg!(target_os = "linux")).or_else(home).filter(|d| d.is_dir())
}
