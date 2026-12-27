//! In the process of a page: cookies, storage and databases are at the browser, see
//! `lean_ipc::store` and, for the other end, [`keeper`](super::keeper).
//!
//! Script waits for answers, so they are taken by the thread that reads. What script
//! may read of cookies is kept here until the browser says that something has changed,
//! or script itself changes it; and not for long, as cookies also end by their time.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use lean_ipc::still::Up;
use lean_ipc::store::{Change, Cookies, Keep, Kept, Note, Query, CODE_IS, CODE_NO, CODE_WANTED, MAX_CHANGE, MAX_CODE, MAX_COOKIE, MAX_PIECE, MAX_QUERY, MAX_URL, WINDOW};
use lean_js::{CodeCache, CodeCacheKey};

use super::{line, Line};
use crate::web_storage::Ear;

/// How long a copy of cookies is used without asking.
const FRESH: Duration = Duration::from_secs(1);
/// Most copies.
const MAX_COPIES: usize = 64;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Someone who waits for an answer.
struct Waiting {
    done: mpsc::SyncSender<Option<Vec<u8>>>,
    bytes: Vec<u8>,
}

struct Seen {
    text: String,
    number: u64,
    at: Instant,
}

/// Who hears of storage, and what has come of the next news.
struct Listener {
    ear: Weak<Ear>,
    coming: Vec<u8>,
}

/// Called when something has happened to a database.
type Ring = Arc<dyn Fn() + Send + Sync>;

/// Questions by number; `None` once the browser is gone.
static OPEN: Mutex<Option<BTreeMap<u64, Waiting>>> = Mutex::new(Some(BTreeMap::new()));
static LISTENERS: Mutex<BTreeMap<u64, Listener>> = Mutex::new(BTreeMap::new());
static RINGS: Mutex<BTreeMap<u64, Ring>> = Mutex::new(BTreeMap::new());
/// Copies by document and address.
static COPIES: Mutex<BTreeMap<(u32, String), Seen>> = Mutex::new(BTreeMap::new());
/// The last [`Note::Stale`], and how often script here has set a cookie.
static NEWEST: AtomicU64 = AtomicU64::new(0);
static SET: AtomicU64 = AtomicU64::new(0);
/// Bytes of changes since the browser has last said that all are done. Whoever holds it
/// has the way for himself.
static UNHEARD: Mutex<usize> = Mutex::new(0);
/// One question to a database at a time.
static QUERY: Mutex<()> = Mutex::new(());

pub(super) fn next_number() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

/// Says something and waits for the answer. `None` if there is none.
pub(super) fn ask(say: impl FnOnce(u64) -> bool) -> Option<Vec<u8>> {
    let number = next_number();
    let (done, answer) = mpsc::sync_channel(1);
    lock(&OPEN).as_mut()?.insert(number, Waiting { done, bytes: Vec::new() });
    if !say(number) {
        if let Some(open) = lock(&OPEN).as_mut() {
            open.remove(&number);
        }
        return None;
    }
    // The sender goes when the browser does.
    answer.recv().ok().flatten()
}

/// Takes what the browser says. Never waits.
pub(super) fn hear(about: u64, kept: Kept) {
    match kept {
        Kept::Part { bytes, last } => {
            let mut open = lock(&OPEN);
            let Some(open) = open.as_mut() else { return };
            if let Some(waiting) = open.get_mut(&about) {
                waiting.bytes.extend_from_slice(&bytes);
            }
            if let Some(waiting) = last.then(|| open.remove(&about)).flatten() {
                let _ = waiting.done.send(Some(waiting.bytes));
            }
        }
        Kept::No => {
            if let Some(waiting) = lock(&OPEN).as_mut().and_then(|open| open.remove(&about)) {
                let _ = waiting.done.send(None);
            }
        }
        Kept::News { area, lost, bytes, last } => {
            let told = {
                let mut all = lock(&LISTENERS);
                let Some(listener) = all.get_mut(&about) else { return };
                listener.coming.extend_from_slice(&bytes);
                last.then(|| (listener.ear.upgrade(), std::mem::take(&mut listener.coming)))
            };
            if let Some((Some(ear), text)) = told {
                let text = String::from_utf8(text).ok().filter(|_| !lost).map(Arc::<str>::from);
                ear.tell(usize::from(area), text.as_ref());
            }
        }
    }
}

/// The same for what is urgent.
pub(super) fn note(about: u64, note: Note) {
    match note {
        Note::Stale(number) => {
            NEWEST.fetch_max(number, Ordering::AcqRel);
        }
        Note::Poll => {
            let ring = lock(&RINGS).get(&about).cloned();
            if let Some(ring) = ring {
                ring();
            }
        }
    }
}

/// The browser is gone: nobody gets an answer any more.
pub(super) fn close() {
    *lock(&OPEN) = None;
}

/// Says what is not answered, in the order of these calls. Waits when much is under
/// way, for the browser would not take more.
fn tell(line: &Line, unheard: &mut usize, message: Keep, size: usize) -> bool {
    let size = size + 64;
    if *unheard + size > WINDOW {
        if ask(|number| line.send(number, Up::Keep(Keep::Sync))).is_none() {
            return false;
        }
        *unheard = 0;
    }
    *unheard += size;
    line.send(0, Up::Keep(message))
}

/// The cookies that script of a document may read. `None` if the browser is gone.
pub(crate) fn cookie(document: u32, url: &str) -> Option<String> {
    let line = line()?;
    if url.len() > MAX_URL {
        return Some(String::new());
    }
    let place = (document, url.to_owned());
    let set = {
        let copies = lock(&COPIES);
        let fresh = |c: &&Seen| c.number >= NEWEST.load(Ordering::Acquire) && c.at.elapsed() < FRESH;
        if let Some(copy) = copies.get(&place).filter(fresh) {
            return Some(copy.text.clone());
        }
        SET.load(Ordering::Acquire)
    };
    let answer = ask(|number| line.send(number, Up::Keep(Keep::Cookie { document, url: url.to_owned() })))?;
    let Cookies { number, text } = Cookies::unpack(&answer).ok()?;
    let mut copies = lock(&COPIES);
    // Another thread may have set one meanwhile.
    if SET.load(Ordering::Acquire) == set {
        if copies.len() >= MAX_COPIES {
            copies.clear();
        }
        copies.insert(place, Seen { text: text.clone(), number, at: Instant::now() });
    }
    Some(text)
}

/// Script of a document sets a cookie.
pub(crate) fn set_cookie(document: u32, url: &str, cookie: &str) {
    let Some(line) = line() else { return };
    // The jar would not take it either.
    if url.len() > MAX_URL || cookie.len() > MAX_COOKIE {
        return;
    }
    let mut unheard = lock(&UNHEARD);
    {
        let mut copies = lock(&COPIES);
        SET.fetch_add(1, Ordering::AcqRel);
        copies.clear();
    }
    let size = url.len() + cookie.len();
    tell(line, &mut unheard, Keep::SetCookie { document, url: url.to_owned(), cookie: cookie.to_owned() }, size);
}

/// What the browser keeps of a script, so that it need not be compiled. `None` if it never
/// keeps anything for this document, or is gone.
pub(crate) fn code(document: u32, key: &CodeCacheKey) -> Option<CodeCache> {
    let line = line()?;
    let answer = ask(|number| line.send(number, Up::Keep(Keep::Code { document, key: *key.as_bytes() })))?;
    match answer.split_first()? {
        (&CODE_IS, bytes) => Some(CodeCache::Bytes(bytes.into())),
        (&CODE_WANTED, _) => Some(CodeCache::Wanted),
        (&CODE_NO, _) => Some(CodeCache::Skip),
        _ => None,
    }
}

/// Has the browser keep that.
pub(crate) fn put_code(document: u32, key: &CodeCacheKey, bytes: &[u8]) {
    let Some(line) = line().filter(|_| !bytes.is_empty() && bytes.len() <= MAX_CODE) else { return };
    // Held for all pieces, so that no other thread sends some of its own in between.
    let mut unheard = lock(&UNHEARD);
    let mut pieces = bytes.chunks(MAX_PIECE).peekable();
    while let Some(piece) = pieces.next() {
        let made = Keep::Made { document, key: *key.as_bytes(), bytes: piece.to_vec(), last: pieces.peek().is_none() };
        if !tell(line, &mut unheard, made, piece.len()) {
            return;
        }
    }
}

/// The two storage areas of a document.
pub(crate) struct FarAreas {
    id: u64,
    document: u32,
    engine: u32,
    /// Of which the browser tells.
    hears: [bool; 2],
}

impl FarAreas {
    /// `ear` hears of what others change.
    pub fn new(document: u32, engine: u32, ear: &Arc<Ear>) -> FarAreas {
        let id = next_number();
        lock(&LISTENERS).insert(id, Listener { ear: Arc::downgrade(ear), coming: Vec::new() });
        FarAreas { id, document, engine, hears: [false; 2] }
    }

    fn open(&mut self, area: usize, items: bool) -> Keep {
        if let Some(hears) = self.hears.get_mut(area) {
            *hears = true;
        }
        Keep::Area { ear: self.id, document: self.document, engine: self.engine, area: area as u8, items }
    }

    /// What is in one, as a JSON array of pairs.
    pub fn items(&mut self, area: usize) -> Option<String> {
        let message = self.open(area, true);
        let answer = ask(|number| line().is_some_and(|line| line.send(number, Up::Keep(message))))?;
        String::from_utf8(answer).ok()
    }

    /// Hears of changes of one from now on.
    pub fn hear_of(&mut self, area: usize) {
        if !self.listens_to(area) {
            let message = self.open(area, false);
            let _ = line().is_some_and(|line| line.send(0, Up::Keep(message)));
        }
    }

    /// Hears of all changes from now on.
    pub fn listen(&mut self) {
        (0..2).for_each(|area| self.hear_of(area));
    }

    fn listens_to(&self, area: usize) -> bool {
        self.hears.get(area).is_some_and(|h| *h)
    }

    /// Whether it hears of all changes.
    pub fn listens(&self) -> bool {
        self.hears == [true; 2]
    }

    /// Sets or removes an item, or removes all.
    pub fn change(&mut self, area: usize, key: Option<&str>, value: Option<&str>, url: &str) {
        let Some(line) = line() else { return };
        self.hear_of(area);
        let url = if url.len() <= 2 * MAX_URL { url } else { "\"\"" };
        let change = Change { ear: self.id, area: area as u8, url: url.to_owned(), key: key.map(str::to_owned), value: value.map(str::to_owned) };
        let bytes = change.pack();
        // Far beyond what an area holds.
        if bytes.len() > MAX_CHANGE {
            return;
        }
        // The pieces of one stay together.
        let mut unheard = lock(&UNHEARD);
        let mut pieces = bytes.chunks(MAX_PIECE).peekable();
        while let Some(piece) = pieces.next() {
            let last = pieces.peek().is_none();
            if !tell(line, &mut unheard, Keep::Change { bytes: piece.to_vec(), last }, piece.len()) {
                return;
            }
        }
    }
}

impl Drop for FarAreas {
    fn drop(&mut self) {
        lock(&LISTENERS).remove(&self.id);
        if self.hears != [false; 2] {
            let _ = line().is_some_and(|line| line.send(0, Up::Keep(Keep::Shut(self.id))));
        }
    }
}

/// Begins to use the databases of a document. `ring` is called when something has
/// happened to one.
pub(super) fn begin_desk(document: u32, ring: Ring) -> Option<u64> {
    let line = line()?;
    let desk = next_number();
    lock(&RINGS).insert(desk, ring);
    line.send(0, Up::Keep(Keep::Desk { desk, document })).then_some(desk)
}

/// Asks a database, and waits.
pub(super) fn query(desk: u64, question: &[u8]) -> Option<Vec<u8>> {
    let line = line()?;
    if question.is_empty() || question.len() > MAX_QUERY {
        return None;
    }
    let _alone = lock(&QUERY);
    ask(|number| {
        let mut pieces = question.chunks(MAX_PIECE).peekable();
        while let Some(piece) = pieces.next() {
            let query = Query { desk, bytes: piece.to_vec(), last: pieces.peek().is_none() };
            if !line.send(number, Up::Query(query)) {
                return false;
            }
        }
        true
    })
}

/// Undoes [`begin_desk`].
pub(super) fn end_desk(desk: u64) {
    lock(&RINGS).remove(&desk);
    let _ = line().is_some_and(|line| line.send(0, Up::Keep(Keep::Leave(desk))));
}
