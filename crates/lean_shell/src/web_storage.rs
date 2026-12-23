//! `localStorage` and `sessionStorage`: what they hold, and who hears of a
//! change.
//!
//! An [`Area`] belongs to an origin below a top-level site, as databases do.
//! Those of `localStorage` are files of the profile, next to the databases and
//! with their limits, encryption and end ([`crate::databases`]); in a private
//! window they are in memory. Those of `sessionStorage` belong to a tab
//! ([`TabStorage`]) and are never written.
//!
//! `web_storage.js` keeps the items of the documents of an engine, once script
//! has looked at them, and tells of each change. Others hear of it through
//! their [`Ear`]. Keys and values are JSON here, as script wrote them.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use lean_js::{DatabaseStore, StoreChange};

use crate::script_host::Bell;

/// Bytes an area holds. Script has a lower limit, but a page with several
/// engines could get beyond that.
const MAX_BYTES: usize = 16 << 20;
/// Changes that wait for a page. If there are more, as while it is frozen, it
/// reads the area again.
const MAX_WAITING: usize = 500;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A change that another page has made to the area with this number: 0 for
/// `localStorage`. The text is the last argument of `web_storage.js`; without
/// one, there were too many.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct News {
    pub index: usize,
    pub change: Option<String>,
}

/// Where a document hears of changes.
#[derive(Default)]
struct Ear {
    news: Mutex<Vec<News>>,
    bell: Bell,
    /// The engine it is in. Documents that share one tell each other.
    engine: usize,
}

impl Ear {
    fn tell(&self, index: usize, change: &str) {
        let news = &mut *lock(&self.news);
        if news.iter().any(|n| n.index == index && n.change.is_none()) {
            return;
        }
        if news.len() >= MAX_WAITING {
            news.retain(|n| n.index != index);
            news.push(News { index, change: None });
        } else {
            news.push(News { index, change: Some(change.to_owned()) });
        }
        self.bell.ring();
    }
}

enum Kept {
    File(Box<dyn DatabaseStore>),
    Memory(BTreeMap<Vec<u8>, Vec<u8>>),
}

impl Kept {
    fn each(&mut self, f: &mut dyn FnMut(&[u8], &[u8])) {
        match self {
            // Keys are UTF-8, so this is behind all.
            Kept::File(store) => drop(store.scan(&[], &[0xff], false, false, &mut |k, v| {
                f(k, v);
                true
            })),
            Kept::Memory(map) => map.iter().for_each(|(k, v)| f(k, v)),
        }
    }

    fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
        match self {
            Kept::File(store) => store.get(key).ok().flatten(),
            Kept::Memory(map) => map.get(key).cloned(),
        }
    }

    /// Returns whether it was done.
    fn commit(&mut self, change: StoreChange) -> bool {
        match (self, change) {
            (Kept::File(store), change) => store.commit(vec![change], false).is_ok(),
            (Kept::Memory(map), StoreChange::Put(k, v)) => {
                map.insert(k, v);
                true
            }
            (Kept::Memory(map), StoreChange::Delete(k)) => {
                map.remove(&k);
                true
            }
            (Kept::Memory(map), StoreChange::DeleteRange(..)) => {
                map.clear();
                true
            }
        }
    }
}

struct Inner {
    kept: Kept,
    /// Bytes of the entries, once someone had to know.
    bytes: Option<usize>,
    ears: Vec<(usize, Weak<Ear>)>,
}

/// One storage area.
pub(crate) struct Area(Mutex<Inner>);

impl std::fmt::Debug for Area {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Area").finish_non_exhaustive()
    }
}

impl Area {
    /// `store` is where it is kept; without one it is in memory.
    pub fn new(store: Option<Box<dyn DatabaseStore>>) -> Arc<Area> {
        let kept = store.map_or_else(|| Kept::Memory(BTreeMap::new()), Kept::File);
        Arc::new(Area(Mutex::new(Inner { kept, bytes: None, ears: Vec::new() })))
    }

    /// The items as a JSON array of pairs.
    fn items(&self) -> String {
        let mut out = String::from("[");
        lock(&self.0).kept.each(&mut |k, v| {
            if let (Ok(k), Ok(v)) = (std::str::from_utf8(k), std::str::from_utf8(v)) {
                let comma = if out.len() > 1 { "," } else { "" };
                out.extend([comma, "[", k, ",", v, "]"]);
            }
        });
        out + "]"
    }

    /// Sets or removes an item, or removes all, and tells the documents of
    /// other engines.
    fn change(&self, from: &Arc<Ear>, key: Option<&str>, value: Option<&str>, url: &str) {
        let inner = &mut *lock(&self.0);
        let old = key.and_then(|k| inner.kept.get(k.as_bytes()));
        let size = |k: &str, v: Option<usize>| v.map_or(0, |v| k.len() + v);
        let bytes = match inner.bytes {
            Some(bytes) => bytes,
            None => {
                let mut sum = 0;
                inner.kept.each(&mut |k, v| sum += k.len() + v.len());
                sum
            }
        };
        let left = match key {
            Some(k) => (bytes + size(k, value.map(str::len))).saturating_sub(size(k, old.as_ref().map(Vec::len))),
            None => 0,
        };
        inner.bytes = Some(bytes);
        if left > MAX_BYTES && left > bytes {
            return;
        }
        let done = inner.kept.commit(match (key, value) {
            (Some(k), Some(v)) => StoreChange::Put(k.into(), v.into()),
            (Some(k), None) => StoreChange::Delete(k.into()),
            (None, _) => StoreChange::DeleteRange(Vec::new(), vec![0xff]),
        });
        if !done {
            return;
        }
        inner.bytes = Some(left);
        let old = old.and_then(|v| String::from_utf8(v).ok());
        let text = |t: Option<&str>| t.unwrap_or("null").to_owned();
        let change = format!("[{},{},{},{url}]", text(key), text(old.as_deref()), text(value));
        inner.ears.retain(|(index, ear)| {
            let Some(ear) = ear.upgrade() else { return false };
            if ear.engine != from.engine {
                ear.tell(*index, &change);
            }
            true
        });
    }

    fn listen(&self, index: usize, ear: &Arc<Ear>) {
        let ears = &mut lock(&self.0).ears;
        if !ears.iter().any(|(_, e)| std::ptr::eq(e.as_ptr(), Arc::as_ptr(ear))) {
            ears.push((index, Arc::downgrade(ear)));
        }
    }
}

/// The `sessionStorage` of a tab, by origin. A copy is the same one: give all
/// pages of a tab one of it, and each tab another.
#[derive(Clone, Debug, Default)]
pub struct TabStorage(Arc<Mutex<HashMap<String, Arc<Area>>>>);

impl TabStorage {
    fn area(&self, origin: &str, site: &str) -> Arc<Area> {
        let mut all = lock(&self.0);
        all.entry(format!("{origin}\n{site}")).or_insert_with(|| Area::new(None)).clone()
    }

    /// Forgets all, as when the user removes what pages have kept.
    pub fn clear(&self) {
        lock(&self.0).clear();
    }
}

/// What a document has to do with storage.
#[derive(Default)]
pub(crate) struct WebStorage {
    /// Starts the messages of `web_storage.js`.
    secret: String,
    ear: Arc<Ear>,
    areas: [Option<Arc<Area>>; 2],
    /// The answer to a question, until it is taken.
    answer: Option<String>,
    tab: TabStorage,
}

/// Whose storage: the profile, the origin of the document and its site.
pub(crate) struct Whose {
    pub profile: Option<lean_net::Profile>,
    pub origin: String,
    pub site: String,
}

impl WebStorage {
    /// `engine` tells the engines of a process apart.
    pub fn new(secret: String, engine: usize, bell: Bell, tab: TabStorage) -> WebStorage {
        let ear = Arc::new(Ear { news: Mutex::default(), bell, engine });
        WebStorage { secret, ear, areas: [None, None], answer: None, tab }
    }

    /// Takes a message of the script. Returns whether it is one. `whose` is
    /// `None` for a document that has no storage of its own.
    pub fn hear(&mut self, message: &str, whose: impl FnOnce() -> Option<Whose>) -> bool {
        if self.secret.is_empty() {
            return false;
        }
        let Some(rest) = message.strip_prefix(self.secret.as_str()) else { return false };
        let mut parts = rest.split('\n');
        let mut head = parts.next().unwrap_or_default().chars();
        let (Some(what), Some(index)) = (head.next(), head.next().and_then(|c| c.to_digit(10)).filter(|i| *i < 2)) else {
            return true;
        };
        let index = index as usize;
        if what == '=' || self.areas[index].is_none() {
            self.open(index, whose);
        }
        let Some(area) = &self.areas[index] else {
            self.answer = (what == '?').then(String::new);
            return true;
        };
        let mut next = || parts.next().unwrap_or("null");
        match what {
            '?' => self.answer = Some(area.items()),
            '+' => {
                let (key, value) = (next(), next());
                area.change(&self.ear, Some(key), Some(value), next());
            }
            '-' => {
                let key = next();
                area.change(&self.ear, Some(key), None, next());
            }
            '*' => area.change(&self.ear, None, None, next()),
            _ => {}
        }
        true
    }

    fn open(&mut self, index: usize, whose: impl FnOnce() -> Option<Whose>) {
        if self.areas[index].is_some() {
            return;
        }
        let Some(w) = whose() else { return };
        let area = match (index, &w.profile) {
            (0, Some(profile)) => crate::databases::area(profile, &w.origin, &w.site),
            _ => self.tab.area(&format!("{index} {}", w.origin), &w.site),
        };
        area.listen(index, &self.ear);
        self.areas[index] = Some(area);
    }

    /// Hears of changes from now on, also if script never looks at the areas:
    /// it listens to `storage`.
    pub fn listen(&mut self, whose: impl Fn() -> Option<Whose>) {
        (0..2).for_each(|i| self.open(i, &whose));
    }

    /// Whether it hears of all changes.
    pub fn listens(&self) -> bool {
        self.areas.iter().all(Option::is_some)
    }

    /// The answer to the question that was asked last.
    pub fn take_answer(&mut self) -> Option<String> {
        self.answer.take()
    }

    pub fn has_news(&self) -> bool {
        !lock(&self.ear.news).is_empty()
    }

    pub fn secret(&self) -> &str {
        &self.secret
    }

    /// What others have changed.
    pub fn news(&self) -> Vec<News> {
        std::mem::take(&mut *lock(&self.ear.news))
    }
}
