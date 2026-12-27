//! In the browser: what the documents of one page process keep, see
//! `lean_ipc::store` and, for the other end, [`keep`](super::keep).
//!
//! | said by the process      | counts because                                      |
//! |--------------------------|-----------------------------------------------------|
//! | the number of a document | the browser has given it to this process; origin, top-level site and sandbox are those of the browser's record, and one with an origin like no other keeps nothing |
//! | the address of a document| only its path, for cookies: it has to be of the origin of the record |
//! | the numbers of its own   | they name nothing but what it has opened itself      |
//! | keys, values             | they are strings in JSON, as others read them; script of that origin could have written them. The area has its limit |
//! | cookies                  | script of that origin could have set them. The jar has its limit |
//! | compiled scripts         | they go to no other site, nor to frames of this one on pages of another. A process that was taken over can leave there what takes over the next one of its site, which has nothing that it had not itself. [`MAX_CODES`] for each process, and the cache has its limit |
//!
//! Cookies and storage areas are done on the thread that reads from the process, so
//! that all of it is done before anything that the process says later: a page may write
//! and go at once. Whatever would wait for something else has a thread of its own, which
//! begins with the first need: news for the process, and databases ([`databases`]).

use std::collections::{BTreeSet, HashMap};
use std::ops::Bound::{Excluded, Unbounded};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError, Weak};

use lean_ipc::still::Down;
use lean_ipc::store::{Change, Cookies, Keep, Kept, Note, Query, CODE_IS, CODE_NO, CODE_WANTED, MAX_CHANGE, MAX_CODE, MAX_PIECE, MAX_QUERY};
use lean_js::{CodeCache, CodeCacheKey};
use lean_net::{registrable_domain, CookieWatch, MemoryCookieJar};
use lean_style::Url;

use super::databases::{self, Order};
use super::{Share, Taken};
use crate::codestore::SiteCode;
use crate::script_host::{whose, Bell};
use crate::security::{Documents, Judge, ScriptContext};
use crate::web_storage::{Ear, TabStorage, WebStorage};

/// Documents of a process that use storage at a time. There are less than that in all
/// frames of a page.
const MAX_EARS: usize = 2048;
/// Bytes of changes of storage that wait for one process, and for all. If there are more,
/// the documents read the area again.
const MAX_NEWS: usize = 32 << 20;
const MAX_ALL_NEWS: usize = 256 << 20;

/// Bytes of compiled scripts that one process may have kept.
const MAX_CODES: usize = 32 << 20;

static ALL_NEWS: LazyLock<Share> = LazyLock::new(|| Share::new(MAX_ALL_NEWS));

/// Sends to the process, and waits for room if the message is not urgent. `false` if
/// the process is gone.
pub(super) type Tell = Arc<dyn Fn(u64, Down) -> bool + Send + Sync>;

/// The ears of the process, for the thread that passes their news on. However often one
/// rings and whatever the process does, there is no more here than [`MAX_EARS`].
#[derive(Default)]
struct Ringing {
    ears: HashMap<u64, Weak<Ear>>,
    /// Those that have rung.
    rung: BTreeSet<u64>,
    over: bool,
}

#[derive(Default)]
struct Bells {
    state: Mutex<Ringing>,
    news: Condvar,
}

impl Bells {
    /// Called with an area locked, by whatever process has changed it.
    fn ring(&self, ear: u64) {
        let state = &mut *lock(&self.state);
        if state.ears.contains_key(&ear) && state.rung.insert(ear) {
            self.news.notify_one();
        }
    }

    /// Waits for the next one after this that has rung; all have their turn. `None` at the end.
    fn next(&self, last: u64) -> Option<(u64, Weak<Ear>)> {
        let mut state = lock(&self.state);
        loop {
            if state.over {
                return None;
            }
            let after = state.rung.range((Excluded(last), Unbounded)).next().copied();
            let next = after.or_else(|| state.rung.first().copied());
            match next {
                Some(id) => {
                    // Before it is looked at: what comes after that rings again.
                    state.rung.remove(&id);
                    if let Some(ear) = state.ears.get(&id) {
                        return Some((id, ear.clone()));
                    }
                }
                None => state = self.news.wait(state).unwrap_or_else(PoisonError::into_inner),
            }
        }
    }
}

/// Ends the thread when it is dropped.
struct Ringer(Arc<Bells>);

impl Drop for Ringer {
    fn drop(&mut self) {
        lock(&self.0.state).over = true;
        self.0.news.notify_one();
    }
}

/// What is known of the cookies that the process has.
struct Known {
    /// How often they have changed.
    number: u64,
    /// The process has some, and has not been told that they are old.
    is_new: bool,
}

/// Hears of the cookies of the sites that documents of the process are of.
struct Watch {
    sites: Mutex<BTreeSet<String>>,
    known: Mutex<Known>,
    tell: Tell,
}

impl CookieWatch for Watch {
    fn changed(&self, site: Option<&str>) {
        if site.is_none_or(|site| lock(&self.sites).contains(site)) {
            // Until it is said: someone else who changes them may not pass on an answer before
            // that. It is urgent, so it does not wait.
            let known = &mut *lock(&self.known);
            known.number += 1;
            if std::mem::take(&mut known.is_new) {
                (self.tell)(0, Down::Note(Note::Stale(known.number)));
            }
        }
    }
}

/// A document that uses storage.
struct Heard {
    document: u32,
    web: WebStorage,
}

/// A question to a database of which not all has come.
#[derive(Default)]
struct Coming {
    number: u64,
    desk: u64,
    bytes: Vec<u8>,
    length: usize,
    /// If it is long.
    room: Vec<Taken>,
    /// There was no room, so nothing of it is kept.
    is_refused: bool,
}

/// The compiled scripts of the site of the process.
struct Codes {
    site: String,
    /// `None` if nothing is kept.
    code: Option<SiteCode>,
    /// The one of which pieces have come.
    coming: Option<([u8; 32], Vec<u8>)>,
    /// How much more it may send.
    left: usize,
}

/// What the browser keeps for one page process.
pub struct Keeper {
    documents: Arc<Documents>,
    tab: TabStorage,
    tell: Tell,
    /// Tells the engines of this process from those of others.
    process: usize,
    cookies: Option<(Arc<MemoryCookieJar>, Arc<Watch>)>,
    ears: HashMap<u64, Heard>,
    /// The pieces of a change that have come.
    change: Vec<u8>,
    bells: Option<Ringer>,
    /// For what waits for its ears.
    room: Share,
    /// The question to a database that is coming.
    query: Coming,
    /// To the thread with the databases, and whether that has a question to answer.
    desks: Option<(mpsc::SyncSender<Order>, Arc<AtomicBool>)>,
    codes: Option<Codes>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The registrable domain of the origin of a document, or its host if there is none.
fn site(judge: &Judge) -> Option<String> {
    let origin = Url::parse(&judge.origin()).ok()?;
    // As the jar names it.
    let host = origin.host_str()?.trim_matches(['[', ']']).trim_end_matches('.');
    Some(registrable_domain(host).unwrap_or(host).to_owned())
}

/// Whether it is a string in JSON, and nothing else.
fn is_string(json: &str) -> bool {
    let Some(inner) = json.strip_prefix('"').and_then(|t| t.strip_suffix('"')) else { return false };
    let mut signs = inner.bytes();
    while let Some(sign) = signs.next() {
        let fits = match sign {
            b'"' | 0..=0x1f => false,
            b'\\' => match signs.next() {
                Some(b'u') => (0..4).all(|_| signs.next().is_some_and(|s| s.is_ascii_hexdigit())),
                escaped => escaped.is_some_and(|s| b"\"\\/bfnrt".contains(&s)),
            },
            _ => true,
        };
        if !fits {
            return false;
        }
    }
    true
}

/// Sends an answer in pieces.
pub(super) fn answer(tell: &Tell, about: u64, bytes: &[u8]) -> bool {
    in_pieces(bytes, |bytes, last| tell(about, Down::Kept(Kept::Part { bytes, last })))
}

fn in_pieces(bytes: &[u8], mut send: impl FnMut(Vec<u8>, bool) -> bool) -> bool {
    if bytes.is_empty() {
        return send(Vec::new(), true);
    }
    let mut pieces = bytes.chunks(MAX_PIECE).peekable();
    while let Some(piece) = pieces.next() {
        if !send(piece.to_vec(), pieces.peek().is_none()) {
            return false;
        }
    }
    true
}

impl Keeper {
    /// For the process with these documents, in the tab with this `sessionStorage`. `tell`
    /// sends to it, and waits for room if the message is not urgent; it returns `false` if
    /// the process is gone.
    pub fn new(documents: Arc<Documents>, tab: TabStorage, tell: impl Fn(u64, Down) -> bool + Send + Sync + 'static) -> Keeper {
        static LAST: AtomicUsize = AtomicUsize::new(0);
        // 0 is that of the browser itself.
        let process = LAST.fetch_add(1, Ordering::Relaxed) + 1;
        Keeper { documents, tab, tell: Arc::new(tell), process, cookies: None, ears: HashMap::new(), change: Vec::new(), bells: None, room: ALL_NEWS.part(MAX_NEWS), query: Coming::default(), desks: None, codes: None }
    }

    /// Does what the process wants. After an error it is not to be listened to any more.
    pub fn take(&mut self, about: u64, keep: Keep) -> Result<(), String> {
        match keep {
            Keep::Cookie { document, url } => {
                let cookies = self.documents.get(document).map(|judge| {
                    let (jar, watch) = self.cookies(&judge);
                    // Both at once, and before the text is read: whatever is not in that
                    // changes from here on, and is told.
                    let number = {
                        let known = &mut *lock(&watch.known);
                        known.is_new = true;
                        known.number
                    };
                    let text = of_script(&judge, jar).cookie(&url).unwrap_or_default();
                    Cookies { number, text }
                });
                match cookies {
                    Some(cookies) => answer(&self.tell, about, &cookies.pack()),
                    None => (self.tell)(about, Down::Kept(Kept::No)),
                };
            }
            Keep::SetCookie { document, url, cookie } => {
                if let Some(judge) = self.documents.get(document) {
                    let (jar, _) = self.cookies(&judge);
                    of_script(&judge, jar).set_cookie(&url, &cookie);
                }
            }
            Keep::Area { ear, document, engine, area, items } => {
                let found = self.open(ear, document, engine, usize::from(area));
                if items {
                    match found.then(|| self.ears.get(&ear)?.web.items(usize::from(area))).flatten() {
                        Some(all) => answer(&self.tell, about, all.as_bytes()),
                        None => (self.tell)(about, Down::Kept(Kept::No)),
                    };
                }
            }
            Keep::Change { bytes, last } => {
                if self.change.len() + bytes.len() > MAX_CHANGE {
                    return Err("too long a change of storage".into());
                }
                self.change.extend_from_slice(&bytes);
                if last {
                    let change = Change::unpack(&std::mem::take(&mut self.change)).map_err(|fault| fault.to_string())?;
                    let texts = [Some(&change.url), change.key.as_ref(), change.value.as_ref()];
                    if !texts.into_iter().flatten().all(|text| is_string(text)) {
                        return Err("a change of storage that is no JSON".into());
                    }
                    if let Some(heard) = self.ears.get(&change.ear) {
                        heard.web.change(usize::from(change.area), change.key.as_deref(), change.value.as_deref(), &change.url);
                    }
                }
            }
            Keep::Shut(ear) => {
                self.ears.remove(&ear);
                if let Some(Ringer(bells)) = &self.bells {
                    let state = &mut *lock(&bells.state);
                    state.ears.remove(&ear);
                    state.rung.remove(&ear);
                }
            }
            Keep::Sync => {
                answer(&self.tell, about, &[]);
            }
            Keep::Desk { desk, document } => {
                // Without a known document there are none, and the questions are told so.
                if let Some(judge) = self.documents.get(document).filter(|judge| !judge.security.origin().is_opaque()) {
                    let (profile, origin) = (judge.client.profile().clone(), judge.security.origin().to_string());
                    self.order(Order::Begin(desk, Box::new((profile, origin, judge.security.cache_site()))))?;
                }
            }
            Keep::Leave(desk) => {
                if self.desks.is_some() {
                    self.order(Order::Leave(desk))?;
                }
            }
            // From the disk, as with one process, where script waits for it as well.
            Keep::Code { document, key } => {
                let found = self.codes(document).and_then(|c| c.code.as_mut()).map(|code| code.get(&CodeCacheKey::of_bytes(key)));
                match found {
                    None => (self.tell)(about, Down::Kept(Kept::No)),
                    Some(CodeCache::Skip) => answer(&self.tell, about, &[CODE_NO]),
                    Some(CodeCache::Wanted) => answer(&self.tell, about, &[CODE_WANTED]),
                    Some(CodeCache::Bytes(bytes)) => answer(&self.tell, about, &[&[CODE_IS][..], &bytes[..]].concat()),
                };
            }
            Keep::Made { document, key, bytes, last } => {
                if let Some(codes) = self.codes(document) {
                    codes.take(key, &bytes, last)?;
                }
            }
        }
        Ok(())
    }

    /// Takes a piece of a question to a database. After an error the process is not to be
    /// listened to any more: it asks one after the other.
    pub fn query(&mut self, about: u64, query: Query) -> Result<(), String> {
        let coming = &mut self.query;
        if coming.length == 0 {
            (coming.number, coming.desk) = (about, query.desk);
        }
        if (coming.number, coming.desk) != (about, query.desk) || query.bytes.is_empty() {
            return Err("questions to databases that are mixed up".into());
        }
        coming.length += query.bytes.len();
        if coming.length > MAX_QUERY {
            return Err("too long a question to a database".into());
        }
        coming.is_refused = coming.is_refused || !databases::room_for_question(coming.length, &mut coming.room);
        if coming.is_refused {
            (coming.bytes, coming.room) = (Vec::new(), Vec::new());
        } else {
            coming.bytes.extend_from_slice(&query.bytes);
        }
        if !query.last {
            return Ok(());
        }
        let Coming { bytes, room, is_refused, .. } = std::mem::take(coming);
        let ask = if is_refused { None } else { Some(databases::unpack(&bytes).map_err(|fault| fault.to_string())?) };
        drop(bytes);
        if self.desks.as_ref().is_some_and(|(_, busy)| busy.swap(true, Ordering::AcqRel)) {
            return Err("two questions to databases at a time".into());
        }
        self.order(Order::Ask(about, query.desk, ask, room))
    }

    /// The compiled scripts of a document: those of the site of the first one that has asked. All
    /// that may have some are of one site. `None` for a frame on a page of another site.
    fn codes(&mut self, document: u32) -> Option<&mut Codes> {
        let judge = self.documents.get(document)?;
        let origin = judge.security.origin();
        if judge.security.is_third_party() || origin.is_opaque() {
            return None;
        }
        let site = origin.site();
        let codes = self.codes.get_or_insert_with(|| {
            Codes { site: site.clone(), code: SiteCode::open_far(judge.client.profile(), origin), coming: None, left: MAX_CODES }
        });
        (codes.site == site).then_some(codes)
    }

    /// Leaves something to the thread with the databases, which may wait for the disk. If it
    /// has too much to do, this waits as well.
    fn order(&mut self, order: Order) -> Result<(), String> {
        if self.desks.is_none() {
            let (orders, from) = mpsc::sync_channel(databases::MAX_ORDERS);
            let (tell, busy) = (self.tell.clone(), Arc::new(AtomicBool::new(matches!(order, Order::Ask(..)))));
            let done = busy.clone();
            let thread = std::thread::Builder::new().name("page-databases".into());
            thread.spawn(lean_sys::same_job(move || databases::work(&from, &done, &tell))).map_err(|e| e.to_string())?;
            self.desks = Some((orders, busy));
        }
        let (orders, _) = self.desks.as_ref().ok_or("no thread for databases")?;
        orders.send(order).map_err(|_| "the thread for databases is gone".to_owned())
    }

    /// The jar of the browser, and who hears of its changes.
    fn cookies(&mut self, judge: &Judge) -> (Arc<MemoryCookieJar>, Arc<Watch>) {
        let tell = &self.tell;
        let made = self.cookies.get_or_insert_with(|| {
            let jar = judge.client.profile().cookie_jar();
            let watch = Arc::new(Watch { sites: Mutex::default(), known: Mutex::new(Known { number: 1, is_new: false }), tell: tell.clone() });
            let weak = Arc::downgrade(&watch);
            jar.watch(weak);
            (jar, watch)
        });
        if let Some(site) = site(judge) {
            lock(&made.1.sites).insert(site);
        }
        made.clone()
    }

    /// Opens an area for a document. Returns whether it has one.
    fn open(&mut self, ear: u64, document: u32, engine: u32, area: usize) -> bool {
        let Some(judge) = self.documents.get(document) else { return false };
        // The number is not handed on from one document to another.
        match self.ears.get(&ear) {
            Some(heard) if heard.document != document => return false,
            None if self.ears.len() >= MAX_EARS => return false,
            Some(_) => {}
            None => {
                let Ok(bells) = self.bells() else { return false };
                let bell = Bell::default();
                let engine = self.process << 32 | engine as usize;
                let web = WebStorage::of_process(engine, bell.clone(), self.tab.clone(), self.room.clone());
                lock(&bells.state).ears.insert(ear, Arc::downgrade(web.ear()));
                bell.set_outer(Arc::new(move || bells.ring(ear)));
                self.ears.insert(ear, Heard { document, web });
            }
        }
        let Some(heard) = self.ears.get_mut(&ear) else { return false };
        let profile = Some(judge.client.profile().clone());
        heard.web.open(area, || whose(&profile, &judge.security));
        heard.web.has(area)
    }

    /// The bells of the ears, and with the first need the thread that hears them.
    fn bells(&mut self) -> Result<Arc<Bells>, String> {
        if let Some(Ringer(bells)) = &self.bells {
            return Ok(bells.clone());
        }
        let bells = Arc::<Bells>::default();
        let (theirs, tell) = (bells.clone(), self.tell.clone());
        let thread = std::thread::Builder::new().name("page-storage".into());
        thread.spawn(lean_sys::same_job(move || work(&theirs, &tell))).map_err(|e| e.to_string())?;
        self.bells = Some(Ringer(bells.clone()));
        Ok(bells)
    }
}

impl Codes {
    /// Takes a piece of a compiled script, and has it written when it is complete.
    fn take(&mut self, key: [u8; 32], bytes: &[u8], last: bool) -> Result<(), String> {
        let (of, all) = self.coming.get_or_insert_with(|| (key, Vec::new()));
        if *of != key || all.len().saturating_add(bytes.len()) > MAX_CODE {
            return Err("compiled scripts that are mixed up".into());
        }
        // What is too much is read and not kept.
        match self.left.checked_sub(bytes.len()).filter(|_| self.code.is_some()) {
            Some(left) => {
                self.left = left;
                all.extend_from_slice(bytes);
            }
            None => (self.left, *all) = (0, Vec::new()),
        }
        if let Some((_, all)) = last.then(|| self.coming.take()).flatten() {
            if let Some(code) = self.code.as_mut().filter(|_| self.left > 0 && !all.is_empty()) {
                code.put(&CodeCacheKey::of_bytes(key), all);
                code.save_later();
            }
        }
        Ok(())
    }
}

/// What script of a document may do about cookies.
fn of_script(judge: &Judge, jar: Arc<MemoryCookieJar>) -> ScriptContext {
    ScriptContext { security: Arc::new(judge.security.clone()), cookies: Some(jar) }
}

/// The thread. It ends with the [`Keeper`].
fn work(bells: &Bells, tell: &Tell) {
    let mut last = 0;
    while let Some((id, ear)) = bells.next(last) {
        last = id;
        for news in ear.upgrade().map(|ear| ear.take()).unwrap_or_default() {
            let area = u8::try_from(news.index).unwrap_or_default();
            let (lost, text) = (news.change.is_none(), news.change.as_deref().unwrap_or_default());
            in_pieces(text.as_bytes(), |bytes, last| tell(id, Down::Kept(Kept::News { area, lost, bytes, last })));
        }
    }
}

#[cfg(test)]
#[path = "keeper_tests.rs"]
mod tests;
