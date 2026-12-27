//! Files and folders that the user has chosen for a page, which it reads and writes by numbers:
//! `showOpenFilePicker` and what comes with it. A page process has no files. It sends words, one
//! on each line, and here is what they mean:
//!
//! | words | what | answer |
//! |---|---|---|
//! | `open` several, `save` name, `folder` | the dialogs, see `browser/handles.rs` | handles |
//! | `allow` handle | asks the user whether it may be changed | as with `may` |
//! | `may` handle | whether it may be changed | `granted` or `prompt` |
//! | `keep` handle, name | the page has it in a database, by this name | |
//! | `take` name | what this origin has kept so | handle |
//! | `show` handle | asks the user whether it may be read, if it was kept | as with `sees` |
//! | `sees` handle | whether it may be read | `granted` or `prompt` |
//! | `file` handle | the file as it is now | see `FOR_HANDLE` |
//! | `list` folder, last name | what comes after that name | handles, or nothing at the end |
//! | `child` folder, `f` or `d` and 1 to make it, name | | handle |
//! | `remove` folder, 1 with all that is in it, name | | |
//! | `where` folder, handle | the way from one to the other | `./a/b`, or nothing |
//! | `start` file, 1 with what is in it | begins to write | swap |
//! | `put` swap, place, base64; `cut` swap, size | | |
//! | `end` swap, `drop` swap | it takes the place of the file, or not | |
//!
//! A handle is its number, `f` or `d`, and its name. The page never learns where anything is. The
//! numbers are those of one page, end with it, and are never given to another one. Nothing leads out of what the user has chosen:
//! no link is followed, and names have no way in them. Places that belong to the system or to
//! other programs cannot be chosen.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Most that one page knows at once.
const MAX_KNOWN: usize = 100_000;
/// So many numbers are kept for each page, more than that. Script can count to 2^53.
const NUMBERS: u64 = 1 << 20;
/// Most files that it writes at once, and the largest.
const MAX_SWAPS: usize = 64;
const MAX_SIZE: u64 = 16 << 30;
/// Most names in one answer, and their bytes.
const MAX_LISTED: usize = 1000;
const MAX_ANSWER: usize = 256 << 10;
/// Begins the name of a file that is not written to its end yet.
const SWAP: &str = ".leanium-";

/// What a page is told.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// It worked.
    Done(String),
    /// The name of an error, and why.
    Failed(&'static str, &'static str),
    /// The file itself, for the page to read.
    File(PathBuf),
}

impl Reply {
    /// The words for the page, but for a file.
    pub fn text(self) -> Option<String> {
        match self {
            Reply::Done(text) => Some(format!("+{text}")),
            Reply::Failed(name, why) => Some(format!("-{name}:{why}")),
            Reply::File(_) => None,
        }
    }
}

type Fault = (&'static str, &'static str);

const GONE: Fault = ("NotFoundError", "there is no such file");
const UNFIT: Fault = ("TypeMismatchError", "it is a file and not a folder, or a folder and not a file");
const REFUSED: Fault = ("NotAllowedError", "the user has not allowed that");
const CLOSED: Fault = ("SecurityError", "this place belongs to the system or to other programs");
const BROKEN: Fault = ("InvalidStateError", "the page has said something that means nothing");
const CROWDED: Fault = ("QuotaExceededError", "there are too many");

fn fault(e: &io::Error) -> Fault {
    match e.kind() {
        ErrorKind::NotFound => GONE,
        ErrorKind::PermissionDenied => ("NotAllowedError", "the system does not allow it"),
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded | ErrorKind::FileTooLarge => ("QuotaExceededError", "there is no room"),
        ErrorKind::DirectoryNotEmpty => ("InvalidModificationError", "the folder is not empty"),
        ErrorKind::IsADirectory | ErrorKind::NotADirectory => UNFIT,
        _ => ("InvalidStateError", "the system cannot do it"),
    }
}

/// Places of the user that are not for pages.
#[derive(Clone, Debug, Default)]
struct Own {
    home: Option<PathBuf>,
    /// The profile of the browser, wherever that is: cookies, history and passwords.
    profile: Option<PathBuf>,
}

impl Own {
    fn new(home: Option<&Path>, profile: Option<&Path>) -> Own {
        let whole = |p: Option<&Path>| p.and_then(|p| p.canonicalize().ok());
        Own { home: whole(home), profile: whole(profile) }
    }
}

/// Whether this place is not for pages: that of the system, of other programs, of the browser, and
/// what begins with a dot in the home folder, where keys and settings are.
fn is_closed(path: &Path, own: &Own) -> bool {
    const PLACES: [&str; 13] = [
        "/System", "/Library", "/Applications", "/usr", "/opt", "/private/opt", "/bin", "/sbin", "/etc", "/dev", "/private/etc", "/private/var/db", "/private/var/root",
    ];
    if PLACES.iter().any(|p| path.starts_with(p)) || own.profile.as_ref().is_some_and(|p| path.starts_with(p)) {
        return true;
    }
    let Some(inside) = own.home.as_ref().and_then(|h| path.strip_prefix(h).ok()) else { return false };
    let cloud = ["Library/Mobile Documents", "Library/CloudStorage"];
    if cloud.iter().any(|p| inside.starts_with(p)) {
        return false;
    }
    let first = inside.components().next().map(|c| c.as_os_str().to_string_lossy().to_lowercase());
    first.is_some_and(|f| f.starts_with('.') || f == "library")
}

/// The same for a folder, which must not have such a place in it either.
fn is_closed_folder(path: &Path, own: &Own) -> bool {
    let wide = ["/Volumes", "/private", "/private/var", "/Users"];
    let holds = |place: &Option<PathBuf>| place.as_ref().is_some_and(|p| p.starts_with(path));
    path.parent().is_none() || holds(&own.home) || holds(&own.profile) || wide.iter().any(|w| Path::new(w) == path) || is_closed(path, own)
}

fn is_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && name.len() <= 255 && !name.contains(|c: char| c == '/' || c == '\\' || c.is_control())
}

#[derive(Clone, Debug)]
struct Known {
    path: PathBuf,
    is_folder: bool,
}

/// What a page has been given.
#[derive(Debug, Default)]
pub(crate) struct Shelf {
    own: Own,
    /// The number of the first one. No other shelf has the same numbers: whatever becomes of this
    /// one, a handle never means a file that the user has chosen for something else.
    first: u64,
    all: Vec<Known>,
    numbers: HashMap<PathBuf, usize>,
    /// What the user lets it change, with all that is inside.
    changes: Vec<PathBuf>,
    /// What comes from a database, and the user has not said again that the page may read it.
    asleep: HashSet<PathBuf>,
    /// Files that are not written to their end, as they are called until then.
    begun: Vec<PathBuf>,
    /// The page is gone, and nothing is begun any more.
    over: bool,
}

impl Shelf {
    /// The page is gone. What it has not written to the end goes at once: the program may end
    /// before the thread that writes it does, and of a private window nothing may stay.
    pub fn close(&mut self) {
        self.over = true;
        for path in self.begun.drain(..) {
            let _ = fs::remove_file(path);
        }
    }

    /// An empty one, for a user whose home is there, and the profile of his browser.
    pub fn new(home: Option<&Path>, profile: Option<&Path>) -> Shelf {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let first = LAST.fetch_add(1, Ordering::Relaxed).saturating_mul(NUMBERS);
        Shelf { own: Own::new(home, profile), first, ..Shelf::default() }
    }

    /// The words for one that the page may read. `None` if it has too many.
    fn tell(&mut self, path: PathBuf, is_folder: bool) -> Option<String> {
        let name = path.file_name()?.to_str()?.to_owned();
        let number = match self.numbers.get(&path) {
            Some(&n) => n,
            None if self.all.len() >= MAX_KNOWN => return None,
            None => {
                self.numbers.insert(path.clone(), self.all.len());
                self.all.push(Known { path: path.clone(), is_folder });
                self.all.len() - 1
            }
        };
        self.asleep.remove(&path);
        self.all.get_mut(number)?.is_folder = is_folder;
        Some(format!("{} {} {name}", self.first.saturating_add(number as u64), if is_folder { 'd' } else { 'f' }))
    }

    fn get(&self, number: &str) -> Result<Known, Fault> {
        let place = number.parse().ok().and_then(|n: u64| usize::try_from(n.checked_sub(self.first)?).ok());
        place.and_then(|n| self.all.get(n)).cloned().ok_or(BROKEN)
    }

    /// The same, to do something with it.
    fn open(&self, number: &str) -> Result<Known, Fault> {
        self.get(number).and_then(|known| if self.asleep.contains(&known.path) { Err(REFUSED) } else { Ok(known) })
    }

    /// Where this one is, and whether it is a folder, to keep that.
    pub fn place(&self, number: &str) -> Option<(PathBuf, bool)> {
        self.open(number).ok().map(|known| (known.path, known.is_folder))
    }

    /// Gives the page one again that it has kept. It cannot do anything with it before the user
    /// agrees, unless it has it already.
    pub fn recall(&mut self, path: PathBuf, is_folder: bool) -> Reply {
        if if is_folder { is_closed_folder(&path, &self.own) } else { is_closed(&path, &self.own) } {
            return Reply::Failed(CLOSED.0, CLOSED.1);
        }
        let sleeps = !self.may_change(&path) && (self.asleep.contains(&path) || !self.numbers.contains_key(&path));
        match self.tell(path.clone(), is_folder) {
            Some(line) => {
                if sleeps {
                    self.asleep.insert(path);
                }
                Reply::Done(line)
            }
            None => Reply::Failed(CROWDED.0, CROWDED.1),
        }
    }

    /// Whether the page may read it.
    pub fn sees(&self, number: &str) -> bool {
        self.open(number).is_ok()
    }

    /// Lets the page read it, with all that is inside, as the user says.
    pub fn wake(&mut self, number: &str) {
        if let Ok(known) = self.get(number) {
            self.asleep.retain(|p| !p.starts_with(&known.path));
        }
    }

    fn may_change(&self, path: &Path) -> bool {
        self.changes.iter().any(|c| path.starts_with(c))
    }

    /// Lets the page change it, as the user says.
    pub fn allow(&mut self, number: &str) {
        self.wake(number);
        if let Ok(known) = self.get(number) {
            if !self.may_change(&known.path) {
                self.changes.push(known.path);
            }
        }
    }

    /// The name of one, whether it is a folder, and whether it may be changed already.
    pub fn about(&self, number: &str) -> Option<(String, bool, bool)> {
        let known = self.get(number).ok()?;
        Some((known.path.file_name()?.to_string_lossy().into_owned(), known.is_folder, self.may_change(&known.path)))
    }

    /// What the user has chosen in a dialog.
    pub fn choose(&mut self, paths: Vec<PathBuf>, how: Choice) -> Reply {
        if paths.is_empty() {
            return Reply::Failed("AbortError", "the user has chosen nothing");
        }
        let mut told = Vec::new();
        for path in paths {
            match self.choose_one(&path, how) {
                Ok(line) => told.push(line),
                Err((name, why)) => return Reply::Failed(name, why),
            }
        }
        Reply::Done(told.join("\n"))
    }

    fn choose_one(&mut self, path: &Path, how: Choice) -> Result<String, Fault> {
        if how == Choice::Save && !path.exists() {
            // Looked at before it is made, and again below.
            let around = path.parent().and_then(|p| p.canonicalize().ok()).ok_or(GONE)?;
            if is_closed(&around.join(path.file_name().ok_or(GONE)?), &self.own) {
                return Err(CLOSED);
            }
            create(path).map_err(|e| fault(&e))?;
        }
        // Links are followed only here, where the user has pointed at one.
        let path = path.canonicalize().map_err(|e| fault(&e))?;
        let about = fs::metadata(&path).map_err(|e| fault(&e))?;
        let is_folder = how == Choice::Folder;
        if if is_folder { !about.is_dir() } else { !about.is_file() } {
            return Err(UNFIT);
        }
        if if is_folder { is_closed_folder(&path, &self.own) } else { is_closed(&path, &self.own) } {
            return Err(CLOSED);
        }
        if how == Choice::Save && !self.may_change(&path) {
            self.changes.push(path.clone());
        }
        self.tell(path, is_folder).ok_or(CROWDED)
    }
}

/// Which dialog it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    /// Files that are there.
    Open,
    /// A file to write, which may be new. The dialog has asked before it takes another's place.
    Save,
    /// A folder.
    Folder,
}

fn create(path: &Path) -> io::Result<()> {
    File::options().write(true).create_new(true).open(path)?;
    lean_shell::download::mark(path).map_err(io::Error::other)
}

/// A file that is being written, beside the one whose place it takes. It goes if it does not.
#[derive(Debug)]
struct Swap {
    file: File,
    path: PathBuf,
    to: PathBuf,
}

impl Drop for Swap {
    fn drop(&mut self) {
        // After the end there is none.
        let _ = fs::remove_file(&self.path);
    }
}

/// Does what a page wants with its files, one after the other. For a thread that may wait.
#[derive(Debug, Default)]
pub(crate) struct Worker {
    swaps: HashMap<u64, Swap>,
}

fn lock(shelf: &Mutex<Shelf>) -> MutexGuard<'_, Shelf> {
    shelf.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether it is there and the way to it has no link in it now.
fn look(known: &Known) -> Result<(), Fault> {
    let about = fs::symlink_metadata(&known.path).map_err(|e| fault(&e))?;
    if known.path.canonicalize().map_err(|e| fault(&e))? != known.path {
        return Err(GONE);
    }
    let fits = if known.is_folder { about.is_dir() } else { about.is_file() };
    if fits { Ok(()) } else { Err(UNFIT) }
}

impl Worker {
    /// The answer to these words, which are not those of a dialog.
    pub fn work(&mut self, shelf: &Mutex<Shelf>, words: &str) -> Reply {
        self.try_to(shelf, words).unwrap_or_else(|(name, why)| Reply::Failed(name, why))
    }

    fn try_to(&mut self, shelf: &Mutex<Shelf>, words: &str) -> Result<Reply, Fault> {
        let mut parts = words.splitn(4, '\n');
        let verb = parts.next().unwrap_or_default();
        let (one, two, three) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        let done = |text: String| Ok(Reply::Done(text));
        match verb {
            "may" => {
                let shelf = lock(shelf);
                let may = shelf.may_change(&shelf.get(one)?.path);
                done(if may { "granted" } else { "prompt" }.into())
            }
            "sees" => {
                let shelf = lock(shelf);
                shelf.get(one)?;
                done(if shelf.sees(one) { "granted" } else { "prompt" }.into())
            }
            "file" => {
                let known = lock(shelf).open(one)?;
                if known.is_folder {
                    return Err(UNFIT);
                }
                look(&known)?;
                Ok(Reply::File(known.path))
            }
            "list" => list(shelf, one, two).and_then(done),
            "child" => child(shelf, one, two, three).and_then(done),
            "remove" => remove(shelf, one, two == "1", three).and_then(done),
            "where" => {
                let shelf = lock(shelf);
                let (from, to) = (shelf.get(one)?, shelf.get(two)?);
                let way = to.path.strip_prefix(&from.path).ok().filter(|_| from.is_folder).and_then(|w| w.to_str().map(str::to_owned));
                done(way.map_or_else(String::new, |w| if w.is_empty() { ".".into() } else { format!("./{w}") }))
            }
            "start" => self.start(shelf, one, two == "1").and_then(done),
            "put" => {
                let swap = self.swap(one)?;
                let at: u64 = two.parse().map_err(|_| BROKEN)?;
                let bytes = base64(three).ok_or(BROKEN)?;
                if at.checked_add(bytes.len() as u64).is_none_or(|end| end > MAX_SIZE) {
                    return Err(CROWDED);
                }
                swap.file.write_all_at(&bytes, at).map_err(|e| fault(&e))?;
                done(String::new())
            }
            "cut" => {
                let swap = self.swap(one)?;
                let size = two.parse().ok().filter(|s| *s <= MAX_SIZE).ok_or(CROWDED)?;
                swap.file.set_len(size).map_err(|e| fault(&e))?;
                done(String::new())
            }
            "end" => {
                let swap = one.parse().ok().and_then(|n| self.swaps.remove(&n)).ok_or(BROKEN)?;
                end(shelf, &swap)?;
                done(String::new())
            }
            "drop" => {
                one.parse().ok().and_then(|n: u64| self.swaps.remove(&n));
                done(String::new())
            }
            _ => Err(BROKEN),
        }
    }

    fn swap(&self, number: &str) -> Result<&Swap, Fault> {
        number.parse().ok().and_then(|n: u64| self.swaps.get(&n)).ok_or(BROKEN)
    }

    fn start(&mut self, shelf: &Mutex<Shelf>, number: &str, keep: bool) -> Result<String, Fault> {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let known = {
            let shelf = lock(shelf);
            let known = shelf.open(number)?;
            if !shelf.may_change(&known.path) {
                return Err(REFUSED);
            }
            known
        };
        look(&known)?;
        if self.swaps.len() >= MAX_SWAPS {
            return Err(CROWDED);
        }
        let number = LAST.fetch_add(1, Ordering::Relaxed);
        let path = known.path.parent().ok_or(GONE)?.join(format!("{SWAP}{}-{number}", std::process::id()));
        let file = {
            let mut shelf = lock(shelf);
            if shelf.over {
                return Err(REFUSED);
            }
            let file = File::options().write(true).create_new(true).mode(0o600).open(&path).map_err(|e| fault(&e))?;
            // Those that have come to their end meanwhile are not there any more.
            shelf.begun.retain(|p| self.swaps.values().any(|s| s.path == *p));
            shelf.begun.push(path.clone());
            file
        };
        let swap = Swap { file, path, to: known.path };
        if keep {
            let mut from = File::open(&swap.to).map_err(|e| fault(&e))?;
            if from.metadata().map_err(|e| fault(&e))?.len() > MAX_SIZE {
                return Err(CROWDED);
            }
            io::copy(&mut from, &mut &swap.file).map_err(|e| fault(&e))?;
        }
        self.swaps.insert(number, swap);
        Ok(number.to_string())
    }
}

/// Puts what was written in the place of the file.
fn end(shelf: &Mutex<Shelf>, swap: &Swap) -> Result<(), Fault> {
    if !lock(shelf).may_change(&swap.to) {
        return Err(REFUSED);
    }
    match look(&Known { path: swap.to.clone(), is_folder: false }) {
        // It has gone meanwhile. The folder has to be the same.
        Err(GONE) if swap.to.parent().is_some_and(|p| p.canonicalize().is_ok_and(|now| now == p)) && !swap.to.exists() => {}
        other => other?,
    }
    let mode = fs::metadata(&swap.to).map_or(0o644, |m| m.permissions().mode() & 0o777);
    swap.file.set_permissions(fs::Permissions::from_mode(mode)).map_err(|e| fault(&e))?;
    lean_shell::download::mark(&swap.path).map_err(|_| ("InvalidStateError", "the file cannot be marked as downloaded"))?;
    fs::rename(&swap.path, &swap.to).map_err(|e| fault(&e))
}

/// The folder with this number, if it is there still.
fn folder(shelf: &Mutex<Shelf>, number: &str) -> Result<PathBuf, Fault> {
    let known = lock(shelf).open(number)?;
    if !known.is_folder {
        return Err(UNFIT);
    }
    look(&known).map(|()| known.path)
}

fn list(shelf: &Mutex<Shelf>, number: &str, last: &str) -> Result<String, Fault> {
    let folder = folder(shelf, number)?;
    // Only the first ones after that name are held.
    let mut names: BTreeSet<(String, bool)> = BTreeSet::new();
    for entry in fs::read_dir(&folder).map_err(|e| fault(&e))? {
        let Ok(entry) = entry else { continue };
        let (Ok(name), Ok(kind)) = (entry.file_name().into_string(), entry.file_type()) else { continue };
        if name.as_str() <= last || !is_name(&name) || name.starts_with(SWAP) || !(kind.is_file() || kind.is_dir()) {
            continue;
        }
        names.insert((name, kind.is_dir()));
        if names.len() > MAX_LISTED {
            names.pop_last();
        }
    }
    let mut shelf = lock(shelf);
    let mut out = String::new();
    for (name, is_folder) in names {
        let path = folder.join(&name);
        if is_closed(&path, &shelf.own) {
            continue;
        }
        let line = shelf.tell(path, is_folder).ok_or(CROWDED)?;
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
        if out.len() > MAX_ANSWER {
            break;
        }
    }
    Ok(out)
}

fn child(shelf: &Mutex<Shelf>, number: &str, how: &str, name: &str) -> Result<String, Fault> {
    let (is_folder, make) = match how {
        "f0" => (false, false),
        "f1" => (false, true),
        "d0" => (true, false),
        "d1" => (true, true),
        _ => return Err(BROKEN),
    };
    let folder = folder(shelf, number)?;
    if !is_name(name) || name.starts_with(SWAP) {
        return Err(BROKEN);
    }
    let path = folder.join(name);
    let own = lock(shelf).own.clone();
    if is_closed(&path, &own) {
        return Err(CLOSED);
    }
    if make && fs::symlink_metadata(&path).is_err() {
        if !lock(shelf).may_change(&path) {
            return Err(REFUSED);
        }
        if is_folder { fs::create_dir(&path) } else { create(&path) }.map_err(|e| fault(&e))?;
    }
    if fs::symlink_metadata(&path).map_err(|e| fault(&e))?.is_symlink() {
        return Err(GONE);
    }
    // As the disk has the name: for some, large and small letters are the same.
    let path = path.canonicalize().map_err(|e| fault(&e))?;
    if path.parent() != Some(&folder) || is_closed(&path, &own) {
        return Err(GONE);
    }
    look(&Known { path: path.clone(), is_folder })?;
    lock(shelf).tell(path, is_folder).ok_or(CROWDED)
}

fn remove(shelf: &Mutex<Shelf>, number: &str, all: bool, name: &str) -> Result<String, Fault> {
    let folder = folder(shelf, number)?;
    if !is_name(name) {
        return Err(BROKEN);
    }
    let path = folder.join(name);
    {
        let shelf = lock(shelf);
        if !shelf.may_change(&path) || is_closed(&path, &shelf.own) {
            return Err(REFUSED);
        }
    }
    let about = fs::symlink_metadata(&path).map_err(|e| fault(&e))?;
    // A link goes itself, not what it leads to.
    match (about.is_dir(), all) {
        (true, true) => fs::remove_dir_all(&path),
        (true, false) => fs::remove_dir(&path),
        _ => fs::remove_file(&path),
    }
    .map_err(|e| fault(&e))?;
    Ok(String::new())
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 2);
    for chunk in text.chunks(4) {
        let mut bits = 0u32;
        for b in chunk {
            let value = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            bits = bits << 6 | u32::from(value);
        }
        let count = match chunk.len() {
            4 => 3,
            3 => 2,
            2 => 1,
            _ => return None,
        };
        bits <<= 6 * (4 - chunk.len());
        out.extend_from_slice(&bits.to_be_bytes()[1..=count]);
    }
    Some(out)
}

/// The files in a folder that a form is to send, with the folder first. What begins with a dot
/// stays, and no link is followed. `profile` is that of the browser, which no page gets.
pub(crate) fn all_in(folder: &Path, most: usize, profile: Option<&Path>) -> Vec<PathBuf> {
    let Ok(folder) = folder.canonicalize() else { return Vec::new() };
    if is_closed_folder(&folder, &Own::new(home().as_deref(), profile)) {
        return Vec::new();
    }
    let mut out = vec![folder.clone()];
    let mut waiting = vec![folder];
    while let Some(next) = waiting.pop() {
        let mut entries: Vec<_> = fs::read_dir(&next).into_iter().flatten().flatten().collect();
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let Ok(kind) = entry.file_type() else { continue };
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if kind.is_dir() {
                waiting.push(entry.path());
            } else if kind.is_file() {
                if out.len() > most {
                    return out;
                }
                out.push(entry.path());
            }
        }
    }
    out
}

/// The home folder of the user.
pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lean_window-handles-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("in/deep")).unwrap();
        fs::write(dir.join("in/a.txt"), "one").unwrap();
        fs::write(dir.join("in/deep/b.txt"), "two").unwrap();
        fs::write(dir.join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(dir.join("secret"), dir.join("in/link")).unwrap();
        dir.canonicalize().unwrap()
    }

    fn said(reply: Reply) -> String {
        match reply {
            Reply::Done(text) => text,
            Reply::Failed(name, _) => format!("!{name}"),
            Reply::File(path) => format!("file {}", path.file_name().unwrap().to_string_lossy()),
        }
    }

    #[test]
    fn what_was_kept_is_asleep_until_the_user_agrees() {
        let dir = scratch("kept");
        let shelf = Mutex::new(Shelf { first: 0, ..Shelf::new(Some(&dir.join("nobody")), None) });
        let mut worker = Worker::default();
        assert_eq!(said(lock(&shelf).recall(dir.join("in"), true)), "0 d in");
        let mut ask = |words: &str| said(worker.work(&shelf, words));
        assert_eq!((ask("sees\n0"), ask("may\n0")), ("prompt".into(), "prompt".into()));
        for words in ["list\n0\n", "child\n0\nf0\na.txt", "remove\n0\n1\na.txt", "file\n0", "start\n0\n0"] {
            assert_eq!(ask(words), "!NotAllowedError", "{words}");
        }
        assert!(lock(&shelf).place("0").is_none());
        lock(&shelf).wake("0");
        assert_eq!((ask("sees\n0"), ask("may\n0"), ask("list\n0\n")), ("granted".into(), "prompt".into(), "1 f a.txt\n2 d deep".into()));
        // One that it has already stays as it is, and to change it is to read it.
        assert_eq!(said(lock(&shelf).recall(dir.join("in/a.txt"), false)), "1 f a.txt");
        assert_eq!(ask("sees\n1"), "granted");
        assert_eq!(said(lock(&shelf).recall(dir.join("in/deep/b.txt"), false)), "3 f b.txt");
        assert_eq!(ask("sees\n3"), "prompt");
        lock(&shelf).allow("0");
        assert_eq!((ask("sees\n3"), ask("may\n3")), ("granted".into(), "granted".into()));
        // Places that are closed by now, and numbers that mean nothing.
        assert_eq!(said(lock(&shelf).recall("/etc/hosts".into(), false)), "!SecurityError");
        assert_eq!(ask("sees\n9"), "!InvalidStateError");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_folder_is_read_and_changed_only_as_the_user_says() {
        let dir = scratch("folder");
        let shelf = Mutex::new(Shelf { first: 0, ..Shelf::new(Some(&dir.join("nobody")), None) });
        let mut worker = Worker::default();
        assert_eq!(said(lock(&shelf).choose(vec![dir.join("in")], Choice::Folder)), "0 d in");
        let mut ask = |words: &str| said(worker.work(&shelf, words));
        assert_eq!(ask("list\n0\n"), "1 f a.txt\n2 d deep");
        assert_eq!((ask("list\n0\na.txt"), ask("list\n0\ndeep")), ("2 d deep".into(), String::new()));
        assert_eq!(ask("child\n2\nf0\nb.txt"), "3 f b.txt");
        assert_eq!((ask("where\n0\n3"), ask("where\n0\n0"), ask("where\n2\n1")), ("./deep/b.txt".into(), ".".into(), String::new()));
        assert_eq!((ask("file\n1\n"), ask("file\n0\n")), ("file a.txt".into(), "!TypeMismatchError".into()));
        // Nothing leads out.
        for name in ["link", "..", "../secret", "deep/b.txt", ""] {
            assert!(ask(&format!("child\n0\nf0\n{name}")).starts_with('!'), "{name}");
        }
        assert_eq!((ask("child\n0\nf0\nnone"), ask("child\n0\nd0\na.txt"), ask("may\n9")), ("!NotFoundError".into(), "!TypeMismatchError".into(), "!InvalidStateError".into()));
        // Not without his yes.
        for words in ["child\n0\nf1\nnew", "remove\n0\n0\na.txt", "start\n1\n0"] {
            assert_eq!(ask(words), "!NotAllowedError", "{words}");
        }
        assert_eq!(ask("may\n1"), "prompt");
        assert_eq!(lock(&shelf).about("0"), Some(("in".into(), true, false)));
        assert_eq!(lock(&shelf).about("1"), Some(("a.txt".into(), false, false)));
        lock(&shelf).allow("0");
        let mut ask = |words: &str| said(worker.work(&shelf, words));
        assert_eq!((ask("may\n1"), ask("child\n0\nf1\nnew")), ("granted".into(), "4 f new".into()));
        assert_eq!((ask("remove\n0\n0\ndeep"), ask("remove\n0\n1\ndeep"), ask("remove\n0\n0\nlink")), ("!InvalidModificationError".into(), String::new(), String::new()));
        assert!(dir.join("secret").exists() && !dir.join("in/deep").exists() && dir.join("in/new").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_changes_only_in_the_end() {
        let dir = scratch("file");
        let shelf = Mutex::new(Shelf { first: 0, ..Shelf::new(None, None) });
        let mut worker = Worker::default();
        assert_eq!(said(lock(&shelf).choose(vec![dir.join("in/a.txt")], Choice::Save)), "0 f a.txt");
        let ask = |worker: &mut Worker, words: &str| said(worker.work(&shelf, words));
        let swap = ask(&mut worker, "start\n0\n1");
        assert_eq!(ask(&mut worker, &format!("put\n{swap}\n3\nIG1vcmU=")), "");
        assert_eq!(fs::read_to_string(dir.join("in/a.txt")).unwrap(), "one");
        assert_eq!(ask(&mut worker, &format!("cut\n{swap}\n6")), "");
        assert_eq!(ask(&mut worker, &format!("end\n{swap}")), "");
        assert_eq!(fs::read_to_string(dir.join("in/a.txt")).unwrap(), "one mo");
        assert_eq!(ask(&mut worker, &format!("end\n{swap}")), "!InvalidStateError");
        // What is given up leaves nothing.
        let swap = ask(&mut worker, "start\n0\n0");
        assert_eq!((ask(&mut worker, &format!("put\n{swap}\n0\n!!!!")), ask(&mut worker, &format!("put\n{swap}\n{}\nIG1v", u64::MAX))), ("!InvalidStateError".into(), "!QuotaExceededError".into()));
        drop(worker);
        assert_eq!(fs::read_dir(dir.join("in")).unwrap().count(), 3);
        // A new file is there at once.
        assert_eq!(said(lock(&shelf).choose(vec![dir.join("new.txt")], Choice::Save)), "1 f new.txt");
        assert!(dir.join("new.txt").exists());
        assert_eq!(said(lock(&shelf).choose(Vec::new(), Choice::Open)), "!AbortError");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_is_left_of_what_a_page_was_writing() {
        let dir = scratch("left");
        let shelf = Mutex::new(Shelf { first: 0, ..Shelf::new(None, None) });
        let mut worker = Worker::default();
        assert_eq!(said(lock(&shelf).choose(vec![dir.join("in/a.txt")], Choice::Save)), "0 f a.txt");
        for _ in 0..3 {
            let done = said(worker.work(&shelf, "start\n0\n0"));
            assert_eq!(said(worker.work(&shelf, &format!("end\n{done}"))), "");
        }
        said(worker.work(&shelf, "start\n0\n1"));
        assert_eq!((fs::read_dir(dir.join("in")).unwrap().count(), lock(&shelf).begun.len()), (4, 1));
        // The worker is there still, as when the program ends.
        lock(&shelf).close();
        assert_eq!(fs::read_dir(dir.join("in")).unwrap().count(), 3);
        assert_eq!(said(worker.work(&shelf, "start\n0\n0")), "!NotAllowedError");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_two_pages_have_the_same_numbers() {
        let dir = scratch("numbers");
        let (mut one, mut two) = (Shelf::new(None, None), Shelf::new(None, None));
        let number = |shelf: &mut Shelf, name: &str| said(shelf.choose(vec![dir.join(name)], Choice::Open)).split(' ').next().unwrap().to_owned();
        let (a, b) = (number(&mut one, "in/a.txt"), number(&mut two, "secret"));
        assert!(a != b && one.about(&b).is_none() && two.about(&a).is_none());
        assert_eq!((one.about(&a).unwrap().0, two.about(&b).unwrap().0), ("a.txt".into(), "secret".into()));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn some_places_are_not_for_pages() {
        let own = Own { home: Some("/Users/me".into()), profile: Some("/Volumes/disk/own/profile".into()) };
        for path in ["/etc/hosts", "/Users/me/.ssh/id", "/Users/me/Library/Keychains/x", "/Users/me/.zshrc", "/Library/x", "/opt/homebrew/bin/git", "/Volumes/disk/own/profile/cookies"] {
            assert!(is_closed(Path::new(path), &own), "{path}");
        }
        for path in ["/Users/me/Documents/.env", "/Volumes/disk/x", "/Volumes/disk/own/x", "/Users/me/Library/Mobile Documents/a.txt"] {
            assert!(!is_closed(Path::new(path), &own), "{path}");
        }
        for path in ["/", "/Users", "/Users/me", "/Volumes", "/opt", "/opt/homebrew", "/Users/me/Library", "/Volumes/disk/own/profile", "/Volumes/disk/own/profile/cache", "/Volumes/disk/own", "/Volumes/disk"] {
            assert!(is_closed_folder(Path::new(path), &own), "{path}");
        }
        for path in ["/Users/me/Documents", "/Volumes/disk/owner"] {
            assert!(!is_closed_folder(Path::new(path), &own), "{path}");
        }
    }

    #[test]
    fn no_page_gets_the_profile_of_the_browser() {
        let dir = scratch("profile");
        let mut shelf = Shelf::new(None, Some(&dir.join("in/deep")));
        for (path, how) in [("in/deep", Choice::Folder), ("in", Choice::Folder), ("in/deep/b.txt", Choice::Open), ("in/deep/new", Choice::Save)] {
            assert_eq!(said(shelf.choose(vec![dir.join(path)], how)), "!SecurityError", "{path}");
        }
        assert!(!dir.join("in/deep/new").exists());
        assert!(said(shelf.choose(vec![dir.join("in/a.txt")], Choice::Open)).ends_with(" f a.txt"));
        assert!(all_in(&dir.join("in"), 10, Some(&dir.join("in/deep"))).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_is_sent_with_what_is_in_it() {
        let dir = scratch("all");
        fs::write(dir.join("in/.hidden"), "x").unwrap();
        let names: Vec<_> = all_in(&dir.join("in"), 10, None).iter().map(|p| p.strip_prefix(&dir).unwrap().to_str().unwrap().to_owned()).collect();
        assert_eq!(names, ["in", "in/a.txt", "in/deep/b.txt"]);
        assert_eq!(all_in(&dir.join("in"), 1, None).len(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }
}
