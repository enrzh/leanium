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
//!
//! Cookies and storage areas are done on the thread that reads from the process, so
//! that all of it is done before anything that the process says later: a page may write
//! and go at once. Whatever would wait for something else has a thread of its own, which
//! begins with the first need: news for the process, and databases ([`databases`]).

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError, Weak};

use lean_ipc::still::Down;
use lean_ipc::store::{Change, Cookies, Keep, Kept, Note, Query, MAX_CHANGE, MAX_PIECE, MAX_QUERY};
use lean_net::{registrable_domain, CookieWatch, MemoryCookieJar};
use lean_style::Url;

use super::databases::{self, Order};
use crate::script_host::{whose, Bell};
use crate::security::{Documents, Judge, ScriptContext};
use crate::web_storage::{Ear, TabStorage, WebStorage};

/// Documents of a process that use storage at a time. There are less than that in all
/// frames of a page.
const MAX_EARS: usize = 2048;

/// Sends to the process, and waits for room if the message is not urgent. `false` if
/// the process is gone.
pub(super) type Tell = Arc<dyn Fn(u64, Down) -> bool + Send + Sync>;

/// Something for the thread.
enum Job {
    /// This one has news from now on when it rings.
    Ear(u64, Weak<Ear>, Arc<AtomicBool>),
    /// It has.
    News(u64),
    Shut(u64),
}

/// Hears of the cookies of the sites that documents of the process are of.
struct Watch {
    sites: Mutex<BTreeSet<String>>,
    /// How often they have changed.
    number: AtomicU64,
    /// The process has a copy, and has not been told that it is old.
    armed: AtomicBool,
    tell: Tell,
}

impl CookieWatch for Watch {
    fn changed(&self, site: Option<&str>) {
        if site.is_none_or(|site| lock(&self.sites).contains(site)) {
            let number = self.number.fetch_add(1, Ordering::AcqRel) + 1;
            if self.armed.swap(false, Ordering::AcqRel) {
                (self.tell)(0, Down::Note(Note::Stale(number)));
            }
        }
    }
}

/// A document that uses storage.
struct Heard {
    document: u32,
    web: WebStorage,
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
    jobs: Option<mpsc::Sender<Job>>,
    /// The number of the question to a database that is coming, who asks, and the pieces
    /// that have come.
    query: (u64, u64, Vec<u8>),
    /// To the thread with the databases, and whether that has a question to answer.
    desks: Option<(mpsc::Sender<Order>, Arc<AtomicBool>)>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The registrable domain of the origin of a document, or its host if there is none.
fn site(judge: &Judge) -> Option<String> {
    let origin = Url::parse(&judge.origin()).ok()?;
    let host = origin.host_str()?.trim_matches(['[', ']']);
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
        Keeper { documents, tab, tell: Arc::new(tell), process, cookies: None, ears: HashMap::new(), change: Vec::new(), jobs: None, query: (0, 0, Vec::new()), desks: None }
    }

    /// Does what the process wants. After an error it is not to be listened to any more.
    pub fn take(&mut self, about: u64, keep: Keep) -> Result<(), String> {
        match keep {
            Keep::Cookie { document, url } => {
                let cookies = self.documents.get(document).map(|judge| {
                    let (jar, watch) = self.cookies(&judge);
                    // In this order: whatever changes from here on is told.
                    watch.armed.store(true, Ordering::Release);
                    let number = watch.number.load(Ordering::Acquire);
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
                if self.ears.remove(&ear).is_some() {
                    self.work(Job::Shut(ear))?;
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
        }
        Ok(())
    }

    /// Takes a piece of a question to a database. After an error the process is not to be
    /// listened to any more: it asks one after the other.
    pub fn query(&mut self, about: u64, query: Query) -> Result<(), String> {
        let (number, desk, bytes) = &mut self.query;
        if bytes.is_empty() {
            (*number, *desk) = (about, query.desk);
        }
        if (*number, *desk) != (about, query.desk) || query.bytes.is_empty() {
            return Err("questions to databases that are mixed up".into());
        }
        if bytes.len() + query.bytes.len() > MAX_QUERY {
            return Err("too long a question to a database".into());
        }
        bytes.extend_from_slice(&query.bytes);
        if !query.last {
            return Ok(());
        }
        let ask = databases::unpack(&std::mem::take(bytes)).map_err(|fault| fault.to_string())?;
        if self.desks.as_ref().is_some_and(|(_, busy)| busy.swap(true, Ordering::AcqRel)) {
            return Err("two questions to databases at a time".into());
        }
        self.order(Order::Ask(about, query.desk, ask))
    }

    /// Leaves something to the thread with the databases, which may wait for the disk.
    fn order(&mut self, order: Order) -> Result<(), String> {
        if self.desks.is_none() {
            let (orders, from) = mpsc::channel();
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
            let watch = Arc::new(Watch { sites: Mutex::default(), number: AtomicU64::new(1), armed: AtomicBool::new(false), tell: tell.clone() });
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
                let (bell, rung) = (Bell::default(), Arc::new(AtomicBool::new(false)));
                let engine = self.process << 32 | engine as usize;
                let web = WebStorage::new(engine, bell.clone(), self.tab.clone());
                let job = Job::Ear(ear, Arc::downgrade(web.ear()), rung.clone());
                if self.work(job).is_err() {
                    return false;
                }
                if let Some(jobs) = self.jobs.clone() {
                    // Called with the area locked, by whatever process has changed it.
                    bell.set_outer(Arc::new(move || {
                        if !rung.swap(true, Ordering::AcqRel) {
                            let _ = jobs.send(Job::News(ear));
                        }
                    }));
                }
                self.ears.insert(ear, Heard { document, web });
            }
        }
        let Some(heard) = self.ears.get_mut(&ear) else { return false };
        let profile = Some(judge.client.profile().clone());
        heard.web.open(area, || whose(&profile, &judge.security));
        heard.web.has(area)
    }

    /// Leaves something to the thread.
    fn work(&mut self, job: Job) -> Result<(), String> {
        if self.jobs.is_none() {
            let (jobs, from) = mpsc::channel();
            let tell = self.tell.clone();
            let thread = std::thread::Builder::new().name("page-storage".into());
            thread.spawn(lean_sys::same_job(move || work(&from, &tell))).map_err(|e| e.to_string())?;
            self.jobs = Some(jobs);
        }
        let jobs = self.jobs.as_ref().ok_or("no thread for storage")?;
        jobs.send(job).map_err(|_| "the thread for storage is gone".to_owned())
    }
}

/// What script of a document may do about cookies.
fn of_script(judge: &Judge, jar: Arc<MemoryCookieJar>) -> ScriptContext {
    ScriptContext { security: Arc::new(judge.security.clone()), cookies: Some(jar) }
}

/// The thread. It ends with the [`Keeper`].
fn work(jobs: &mpsc::Receiver<Job>, tell: &Tell) {
    let mut ears: HashMap<u64, (Weak<Ear>, Arc<AtomicBool>)> = HashMap::new();
    while let Ok(job) = jobs.recv() {
        match job {
            Job::Ear(id, ear, rung) => {
                ears.insert(id, (ear, rung));
            }
            Job::News(id) => {
                let Some((ear, rung)) = ears.get(&id) else { continue };
                // Before it is looked at: what comes after that rings again.
                rung.store(false, Ordering::Release);
                for news in ear.upgrade().map(|ear| ear.take()).unwrap_or_default() {
                    let area = u8::try_from(news.index).unwrap_or_default();
                    let (lost, text) = (news.change.is_none(), news.change.unwrap_or_default());
                    in_pieces(text.as_bytes(), |bytes, last| tell(id, Down::Kept(Kept::News { area, lost, bytes, last })));
                }
            }
            Job::Shut(id) => {
                ears.remove(&id);
            }
        }
    }
}

#[cfg(test)]
#[path = "keeper_tests.rs"]
mod tests;
