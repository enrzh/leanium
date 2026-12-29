//! Files that are being saved, and the list of them.
//!
//! Each has a thread that writes it while it arrives. The list shows how far it
//! is, and offers what can be done: to cancel, to go on, to save what a page has
//! started without the user, to open the folder, and to open a file that is there. That
//! is only ever done when the user says so; the system then asks what it always asks for
//! files from the web, as they have its mark.
//!
//! The list is kept in the profile, and so is what there is of a file that has not come
//! whole; one that still comes is on it as well, for the case that the program dies. A private
//! window has no profile and keeps neither.
//!
//! A page may start one download for each click or key press. All others wait
//! in the list until the user agrees.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_net::{CancelHandle, Client, DownloadProgress, ProfileMode};
use lean_shell::download::{Answer, Kept, Offer, Partial, Save, Stopped};
use lean_shell::session::{Arrived, Navigation, Reply, SessionOptions};

use crate::page::Waker;

mod kept;

/// Removes the saved download history without opening any listed file.
///
/// # Errors
/// Returns the profile error if the list cannot be removed.
pub fn forget_saved(profile: &lean_net::Profile) -> Result<(), lean_net::ProfileError> {
    profile.remove_own(kept::NAME)
}

use kept::{Line, INTERRUPTED};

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
/// A file is not opened by a click that comes so soon after the list has changed: it was for
/// something else.
const CALM: Duration = Duration::from_millis(500);

/// Opens a file with the program that is for it. Called on the thread of the window.
#[derive(Clone)]
pub struct FileOpener(pub Arc<dyn Fn(&Path) + Send + Sync>);

impl std::fmt::Debug for FileOpener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FileOpener")
    }
}

impl FileOpener {
    /// The one of the system.
    pub fn of_system() -> FileOpener {
        FileOpener(Arc::new(|path| open(path.to_owned(), false)))
    }
}

fn open_command(path: &Path, reveal: bool) -> std::process::Command {
    let tool = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    let mut command = std::process::Command::new(tool);
    if reveal {
        command.arg("-R");
    }
    command.arg(path);
    command
}

/// Has the system open a file or a folder.
fn open(path: PathBuf, reveal: bool) {
    // Somebody has to wait for it, or it stays as a zombie.
    let _ = std::thread::Builder::new().name("open".into()).spawn(move || {
        let _ = open_command(&path, reveal).status();
    });
}

#[cfg(target_os = "macos")]
#[test]
fn finder_selects_the_file_without_launching_it() {
    let path = Path::new("/Downloads/a (1).bin");
    let command = open_command(path, true);
    assert_eq!(command.get_program(), "/usr/bin/open");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        [std::ffi::OsStr::new("-R"), path.as_os_str()]
    );
}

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
    /// It is there.
    Done(PathBuf),
}

struct State {
    /// By this the list of the keyboard knows it.
    number: u64,
    name: String,
    /// When it was put on the list or became whole.
    since: Instant,
    started: u64,
    stage: Stage,
    paused: bool,
    cancel: CancelHandle,
    /// How it could go on if the program died while it runs.
    noted: Option<Kept>,
}

/// One entry.
#[derive(Clone)]
struct Item(Arc<Mutex<State>>, Arc<Condvar>);

impl Item {
    fn new(number: u64, name: String, since: Instant, started: u64, stage: Stage) -> Self {
        let state = State {
            number,
            name,
            since,
            started,
            stage,
            paused: false,
            cancel: CancelHandle::new(),
            noted: None,
        };
        Item(Arc::new(Mutex::new(state)), Arc::default())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cancel(&self) {
        self.lock().cancel.cancel();
        self.1.notify_all();
    }

    fn is_running(&self) -> bool {
        matches!(self.lock().stage, Stage::Running(_))
    }
}

/// What can be done with an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Open the file with the program for it.
    Open,
    /// Select the completed file in Finder.
    Reveal,
    /// Suspend writing at the next chunk.
    Pause,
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
    pub(crate) fn localized(self, german: bool) -> &'static str {
        if !german {
            return self.label();
        }
        match self {
            Act::Open => "Öffnen",
            Act::Pause => "Pause",
            Act::Reveal => "Im Finder zeigen",
            Act::Save => "Speichern",
            Act::Cancel => "Abbrechen",
            Act::Resume => "Fortsetzen",
            Act::Remove => "Entfernen",
        }
    }

    /// What is on the button.
    pub fn label(self) -> &'static str {
        match self {
            Act::Open => "Open",
            Act::Pause => "Pause",
            Act::Reveal => "Show in Finder",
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

impl Row {
    pub(crate) fn status(&self, german: bool) -> &str {
        match (german, self.state.as_str()) {
            (true, "Paused") => "Pausiert",
            (true, "Saved") => "Gespeichert",
            (true, "Cancelled") => "Abgebrochen",
            _ => &self.state,
        }
    }
}

/// All downloads of a profile. A clone is the same list, for another window.
#[derive(Clone)]
pub struct Downloads {
    dir: Option<PathBuf>,
    list: Rc<RefCell<List>>,
    client: Arc<Client>,
    session: SessionOptions,
    waker: Waker,
    opener: Option<FileOpener>,
    /// How often something has changed,
    news: Arc<AtomicU64>,
    /// and how much of that this window knows.
    known: Cell<u64>,
}

struct List {
    items: Vec<Item>,
    last_number: u64,
    /// When something was put on it or taken off.
    moved: Instant,
    /// Whose profile it is kept in, and what is written there.
    client: Arc<Client>,
    written: Vec<u8>,
    /// The clicks and key presses that have started one each.
    used: Vec<Instant>,
}

impl List {
    /// What there is to be written down.
    fn lines(&self) -> Vec<(u64, Line)> {
        let line = |i: &Item| {
            let s = i.lock();
            match &s.stage {
                Stage::Done(path) => Some(Line::Done(s.name.clone(), path.clone())),
                Stage::Failed(why) => Some(Line::Stopped(s.name.clone(), why.clone(), None)),
                Stage::Stopped(_, Some(p)) if p.needs_recovery() => Some(Line::Running(s.name.clone(), p.kept())),
                Stage::Stopped(why, partial) => Some(Line::Stopped(s.name.clone(), why.clone(), partial.as_ref().and_then(Partial::kept))),
                Stage::Running(_) => Some(Line::Running(s.name.clone(), s.noted.clone())),
                Stage::Waiting(_) => None,
            }
            .map(|line| (s.started, line))
        };
        self.items.iter().filter_map(line).collect()
    }

    /// Writes it down if it has changed. False if it cannot be kept.
    fn keep(&mut self) -> bool {
        let lines = self.lines();
        let bytes = if lines.is_empty() { Vec::new() } else { kept::to_bytes(&lines) };
        if bytes == self.written {
            return true;
        }
        let profile = self.client.profile();
        let done = if bytes.is_empty() { forget_saved(profile) } else { profile.write_own(kept::NAME, &bytes) };
        // It is tried again with the next change, not all the time.
        self.written = bytes;
        done.is_ok()
    }
}

/// They end with the last window.
impl Drop for List {
    fn drop(&mut self) {
        let running: Vec<Item> = self.items.iter().filter(|i| i.is_running()).cloned().collect();
        running.iter().for_each(Item::cancel);
        // They let go of their files.
        let end = Instant::now() + Duration::from_millis(200);
        while running.iter().any(Item::is_running) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
        for i in &running {
            if let Stage::Stopped(why, _) = &mut i.lock().stage {
                *why = INTERRUPTED.into();
            }
        }
        // What could not be written before may be now.
        if !self.lines().is_empty() {
            self.written.clear();
        }
        if !self.keep() {
            // What is not complete is deleted.
            return;
        }
        for i in &self.items {
            let mut state = i.lock();
            if let Stage::Stopped(_, partial) = &mut state.stage {
                if partial.as_ref().is_some_and(|p| p.kept().is_some()) {
                    partial.take().into_iter().for_each(Partial::leave);
                }
            }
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
    /// Files go to `dir`; without one, nothing is saved. Without an opener none is opened.
    pub fn new(dir: Option<PathBuf>, client: Arc<Client>, session: SessionOptions, opener: Option<FileOpener>, waker: Waker) -> Downloads {
        let profile = client.profile();
        // One that another program has is not ours to go on with.
        let mine = profile.mode() == ProfileMode::ReadWrite;
        let written = profile.read_own(kept::NAME, kept::MAX_FILE).filter(|_| mine).unwrap_or_default();
        let now = Instant::now();
        let item = |(at, (started, line)): (usize, (u64, Line))| {
            let (name, stage) = match line {
                Line::Done(name, path) => (name, Stage::Done(path)),
                Line::Stopped(name, why, kept) => (name, Stage::Stopped(why, kept.map(Partial::again))),
                Line::Running(name, kept) => (name, Stage::Stopped(INTERRUPTED.into(), kept.map(Partial::interrupted))),
            };
            Item::new(at as u64 + 1, name, now, started, stage)
        };
        let items: Vec<Item> = kept::parse(&written, MAX_LISTED).into_iter().enumerate().map(item).collect();
        let list = List { last_number: items.len() as u64, items, moved: now, client: client.clone(), written, used: Vec::new() };
        Downloads { dir, list: Rc::new(RefCell::new(list)), client, session, waker, opener, news: Arc::default(), known: Cell::new(0) }
    }

    /// Takes everything off the list that is over. Files that are there stay.
    pub fn forget(&mut self) {
        self.forget_since(0);
    }

    pub(crate) fn forget_since(&mut self, since: u64) {
        let mut list = self.list.borrow_mut();
        list.items.retain(|i| {
            let item = i.lock();
            item.started < since || matches!(item.stage, Stage::Running(_))
        });
        list.moved = Instant::now();
        list.keep();
        self.news.fetch_add(1, Ordering::AcqRel);
    }

    fn list(&self, name: String, stage: Stage) -> Item {
        let mut list = self.list.borrow_mut();
        list.last_number += 1;
        list.moved = Instant::now();
        let item = Item::new(
            list.last_number,
            name,
            list.moved,
            crate::settings::timestamp(),
            stage,
        );
        list.items.push(item.clone());
        item
    }

    /// Whether the list looks different than when this was last asked.
    pub fn has_news(&self) -> bool {
        let now = self.news.load(Ordering::Acquire);
        let is_new = self.known.replace(now) != now;
        if is_new {
            self.list.borrow_mut().keep();
        }
        is_new
    }

    /// Whether there is anything on the list.
    pub fn is_empty(&self) -> bool {
        self.list.borrow().items.is_empty()
    }

    /// Count rows for hit testing without building labels or locking transfers.
    pub(crate) fn row_count(&self) -> usize {
        self.list.borrow().items.len()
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
        self.list(name, Stage::Failed(why.to_owned()));
        self.news.fetch_add(1, Ordering::AcqRel);
    }

    /// Takes an old entry off a full list. `false` if none is over.
    fn make_room(&mut self) -> bool {
        let items = &mut self.list.borrow_mut().items;
        if items.len() < MAX_LISTED {
            return true;
        }
        let over = |i: &Item| matches!(i.lock().stage, Stage::Done(_) | Stage::Stopped(..) | Stage::Failed(_));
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
        let item = self.list(name, Stage::Waiting(source));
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
        state.noted = match &source {
            Source::Partial(p) => p.kept(),
            _ => None,
        };
        drop(state);
        let (client, session, news, waker, theirs) =
            (self.client.clone(), self.session.clone(), self.news.clone(), self.waker.clone(), item.clone());
        let begun = std::thread::Builder::new().name("download".into()).spawn(move || {
            let mut told = Instant::now();
            let progress = |p: &DownloadProgress| {
                let mut state = theirs.lock();
                let first = matches!(&state.stage, Stage::Running(old) if old.total != p.total);
                state.stage = Stage::Running(*p);
                // Keep the stream and file, even for POSTs and servers without ranges.
                while state.paused && !state.cancel.is_cancelled() {
                    state = theirs.1.wait(state).unwrap_or_else(PoisonError::into_inner);
                }
                let go = !state.cancel.is_cancelled();
                drop(state);
                if first || told.elapsed() >= REPORT {
                    told = Instant::now();
                    news.fetch_add(1, Ordering::AcqRel);
                    waker();
                }
                go
            };
            let note = |kept: Kept| {
                theirs.lock().noted = Some(kept);
                news.fetch_add(1, Ordering::AcqRel);
                waker();
            };
            let done = match source {
                Source::Partial(partial) => partial.go_on(&client, &dir, cancel, note, progress),
                Source::Save(Save::Take(offer)) => match offer.take() {
                    Some(answer) => answer.save(&dir, note, progress),
                    None => Err(Stopped { why: "it is gone".into(), partial: None }),
                },
                // It is on the list only, see `note`.
                Source::Save(Save::Failed { why, .. }) => Err(Stopped { why, partial: None }),
                Source::Save(Save::Fetch(to)) => match Arrived::ask(&client, &to, session, cancel) {
                    Ok(Reply::File(answer)) => {
                        theirs.lock().name = answer.name().to_owned();
                        answer.save(&dir, note, progress)
                    }
                    Ok(_) => Err(Stopped { why: "there is nothing to save".into(), partial: None }),
                    Err(e) => Err(Stopped { why: e.to_string(), partial: None }),
                },
            };
            let mut state = theirs.lock();
            state.paused = false;
            state.stage = match done {
                Ok(path) => {
                    if let Some(name) = path.file_name() {
                        state.name = name.to_string_lossy().into_owned();
                    }
                    state.since = Instant::now();
                    Stage::Done(path)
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
            items
                .len()
                .checked_sub(row.saturating_add(1))
                .and_then(|at| Some((at, items.get(at)?.clone())))
        };
        let Some((at, item)) = found else { return };
        match act {
            Act::Open | Act::Reveal => self.open(&item, act == Act::Reveal),
            Act::Pause | Act::Resume => {
                let mut state = item.lock();
                if matches!(state.stage, Stage::Running(_)) {
                    state.paused = act == Act::Pause;
                    item.1.notify_all();
                } else if act == Act::Resume && matches!(state.stage, Stage::Stopped(_, Some(_))) {
                    drop(state);
                    self.start(&item);
                }
            }
            Act::Save => self.start(&item),
            Act::Cancel => item.cancel(),
            Act::Remove => {
                item.cancel();
                let mut list = self.list.borrow_mut();
                list.moved = Instant::now();
                drop(list.items.remove(at));
            }
        }
        self.news.fetch_add(1, Ordering::AcqRel);
    }

    /// The same for an entry by its number, wherever it is by now.
    pub(crate) fn act_on(&mut self, number: u64, act: Act) {
        let row = self.list.borrow().items.iter().rev().position(|i| i.lock().number == number);
        if let Some(row) = row {
            self.act(row, act);
        }
    }

    /// One snapshot for display and actions. At most MAX_RUNNING transfers
    /// occupy workers, so all of them fit in the visible list.
    pub(crate) fn panel(&self) -> (Vec<u64>, Vec<Row>) {
        panel(&self.list.borrow().items, self.opener.is_some())
    }

    fn open(&self, item: &Item, reveal: bool) {
        let mut state = item.lock();
        let (Stage::Done(path), Some(opener)) = (&state.stage, &self.opener) else { return };
        if state.since.max(self.list.borrow().moved).elapsed() < CALM {
            return;
        }
        // A link in its place could lead to what has no mark.
        if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
            if reveal {
                if cfg!(target_os = "macos") && path.is_absolute() {
                    open(path.clone(), true);
                }
            } else {
                (opener.0)(path);
            }
        } else {
            state.stage = Stage::Stopped("The file is not there any more".into(), None);
        }
    }

    /// The list, newest first.
    pub fn rows(&self) -> Vec<Row> {
        self.list.borrow().items.iter().rev().map(|i| row(&i.lock(), self.opener.is_some())).collect()
    }

    /// Shows the folder in the file manager of the system.
    pub fn open_folder(&self) {
        let Some(dir) = self.dir.as_ref().and_then(|d| d.canonicalize().ok()).filter(|d| d.is_dir()) else { return };
        open(dir, false);
    }
}

/// What a file is called before its answer is here.
fn name_of(to: &Navigation) -> String {
    let named = to.download.as_deref().map(str::trim).filter(|n| !n.is_empty());
    named.map_or_else(|| lean_net::suggested_file_name(None, &to.url, ""), lean_net::safe_file_name)
}

fn panel(items: &[Item], opens: bool) -> (Vec<u64>, Vec<Row>) {
    let mut lines: Vec<_> = items.iter().rev().map(|item| {
        let state = item.lock();
        (state.number, row(&state, opens))
    }).collect();
    lines.sort_by_key(|(_, r)| !r.acts.contains(&Act::Cancel));
    lines.into_iter().unzip()
}

#[test]
fn paused_transfers_stay_reachable_by_number() {
    let item = |n, stage| Item::new(n, n.to_string(), Instant::now(), 0, stage);
    let mut items = vec![item(1, Stage::Running(DownloadProgress { received: 0, total: None }))];
    items[0].lock().paused = true;
    items.extend((2..20).map(|n| item(n, Stage::Failed(String::new()))));
    let (ids, rows) = panel(&items, false);
    assert_eq!(ids[0], 1);
    assert_eq!(rows[0].acts, [Act::Resume, Act::Cancel]);
    assert!(MAX_RUNNING <= crate::ui::LISTED);
}

fn row(state: &State, opens: bool) -> Row {
    let running = || {
        vec![
            if state.paused {
                Act::Resume
            } else {
                Act::Pause
            },
            Act::Cancel,
        ]
    };
    let (text, part, acts) = match &state.stage {
        Stage::Waiting(_) => ("A page wants to save this".to_owned(), None, vec![Act::Save, Act::Remove]),
        Stage::Running(DownloadProgress { received, total: Some(total) }) => {
            let part = *received as f32 / (*total).max(1) as f32;
            (
                format!("{} of {}", size(*received), size(*total)),
                Some(part.min(1.0)),
                running(),
            )
        }
        Stage::Running(p) => (size(p.received), None, running()),
        Stage::Stopped(why, partial) => {
            let again = partial.as_ref().is_some_and(Partial::can_go_on);
            (why.clone(), None, if again { vec![Act::Resume, Act::Remove] } else { vec![Act::Remove] })
        }
        Stage::Failed(why) => (why.clone(), None, vec![Act::Remove]),
        Stage::Done(_) if opens => (
            "Saved".to_owned(),
            None,
            if cfg!(target_os = "macos") {
                vec![Act::Open, Act::Reveal, Act::Remove]
            } else {
                vec![Act::Open, Act::Remove]
            },
        ),
        Stage::Done(_) => ("Saved".to_owned(), None, vec![Act::Remove]),
    };
    Row {
        name: state.name.clone(),
        state: if state.paused { "Paused".into() } else { text },
        part,
        acts,
    }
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

#[test]
fn forgetting_saved_downloads_leaves_the_files() {
    let dir = std::env::temp_dir().join(format!("leanium-download-clear-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("finished");
    std::fs::write(&file, "here").unwrap();
    let profile = lean_net::Profile::open(dir.join("profile")).unwrap();
    let bytes = kept::to_bytes(&[(1, Line::Done("finished".into(), file.clone()))]);
    profile.write_own(kept::NAME, &bytes).unwrap();
    forget_saved(&profile).unwrap();
    assert!(!profile.has_own(kept::NAME));
    assert_eq!(std::fs::read(file).unwrap(), b"here");
    drop(profile);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
impl Downloads {
    // Real list and actions, no workers, file accesses or system opener.
    pub(crate) fn sample_waiting(&self) {
        let save = Save::Fetch(Navigation::to("about:blank"));
        self.list("Entwurf.pdf".into(), Stage::Waiting(Source::Save(save)));
    }

    pub(crate) fn sample_transfers(&mut self) {
        self.list("Archiv.zip".into(), Stage::Done(PathBuf::from("Archiv.zip")));
        self.list("Grüße aus Köln.pdf".into(), Stage::Failed("Offline".into()));
        let progress = DownloadProgress { received: 1536, total: Some(4096) };
        self.list("Überblick – 東京.pdf".into(), Stage::Running(progress)).lock().paused = true;
        self.news.fetch_add(1, Ordering::AcqRel);
    }
}
