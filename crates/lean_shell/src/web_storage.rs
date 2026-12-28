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
//!
//! In the process of a page there are no areas: those of its documents are at the
//! browser ([`FarAreas`]), which has a [`WebStorage`] for each of them.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use lean_js::{DatabaseStore, HostArg, JsValue, StoreChange};

use crate::far::keep::FarAreas;
use crate::far::{Share, Taken};
use crate::script_host::Bell;

/// Bytes an area holds. Script has a lower limit, but a page with several
/// engines could get beyond that.
const MAX_BYTES: usize = 16 << 20;
/// Changes that wait for a page. If there are more, as while it is frozen, it
/// reads the area again.
const MAX_WAITING: usize = 500;
/// What each of them counts on top, where that is limited for all ears together.
const EACH: usize = 128;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A change that another page has made to the area with this number: 0 for
/// `localStorage`. The text is the last argument of `web_storage.js`; without
/// one, there were too many.
#[derive(Debug)]
pub(crate) struct News {
    pub index: usize,
    /// The same for all who hear of it.
    pub change: Option<Arc<str>>,
    /// Its place among all that wait, until this is dropped.
    _room: Option<Taken>,
}

/// Where a document hears of changes.
#[derive(Default)]
pub(crate) struct Ear {
    news: Mutex<Vec<News>>,
    bell: Bell,
    /// The engine it is in. Documents that share one tell each other.
    engine: usize,
    /// For the ears of a page process: bytes that may wait for all of them.
    room: Option<Share>,
}

impl Ear {
    /// Without `change`, there were too many.
    pub fn tell(&self, index: usize, change: Option<&Arc<str>>) {
        {
            let news = &mut *lock(&self.news);
            if news.iter().any(|n| n.index == index && n.change.is_none()) {
                return;
            }
            let waiting: usize = news.iter().filter_map(|n| n.change.as_ref()).map(|c| c.len()).sum();
            let fits = change.filter(|c| news.len() < MAX_WAITING && waiting + c.len() <= 2 * MAX_BYTES);
            let next = fits.and_then(|change| {
                let room = match &self.room {
                    Some(room) => Some(room.take(change.len() + EACH)?),
                    None => None,
                };
                Some(News { index, change: Some(change.clone()), _room: room })
            });
            match next {
                Some(next) => news.push(next),
                None => {
                    news.retain(|n| n.index != index);
                    news.push(News { index, change: None, _room: None });
                }
            }
        }
        self.bell.ring();
    }

    pub fn take(&self) -> Vec<News> {
        std::mem::take(&mut *lock(&self.news))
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
        // Made once, however many hear of it.
        let change: Arc<str> = format!("[{},{},{},{url}]", text(key), text(old.as_deref()), text(value)).into();
        inner.ears.retain(|(index, ear)| {
            let Some(ear) = ear.upgrade() else { return false };
            if ear.engine != from.engine {
                ear.tell(*index, Some(&change));
            }
            true
        });
    }

    fn listen(&self, index: usize, ear: &Arc<Ear>) {
        let ears = &mut lock(&self.0).ears;
        // Nothing else drops those that are gone while nobody changes anything.
        ears.retain(|(_, e)| e.strong_count() > 0);
        if !ears.iter().any(|(_, e)| std::ptr::eq(e.as_ptr(), Arc::as_ptr(ear))) {
            ears.push((index, Arc::downgrade(ear)));
        }
    }
}

/// The `sessionStorage` of a tab, by origin. A copy is the same one: give all
/// pages of a tab one of it, and each tab another.
#[derive(Clone, Debug, Default)]
pub struct TabStorage(Arc<Mutex<HashMap<String, Arc<Area>>>>, Arc<Mutex<HashMap<String, String>>>);

impl TabStorage {
    fn area(&self, origin: &str, site: &str) -> Arc<Area> {
        let mut all = lock(&self.0);
        all.entry(format!("{origin}\n{site}")).or_insert_with(|| Area::new(None)).clone()
    }

    /// Forgets all, as when the user removes what pages have kept.
    pub fn clear(&self) {
        lock(&self.0).clear();
        lock(&self.1).clear();
    }
}

/// What a document has to do with storage.
#[derive(Default)]
pub(crate) struct WebStorage {
    ear: Arc<Ear>,
    /// In the process of a page, once it was asked for.
    far: Option<FarAreas>,
    areas: [Option<Arc<Area>>; 2],
    tab: TabStorage,
}

/// Whose storage: the profile, the origin of the document and its site.
pub(crate) struct Whose {
    /// In the process of a page: the number of the document. Nothing else counts then.
    pub document: Option<u32>,
    pub profile: Option<lean_net::Profile>,
    pub origin: String,
    pub site: String,
}

impl WebStorage {
    pub(crate) fn handler(&self, scheme: &str, template: &str, remove: bool) {
        let mut map = lock(&self.tab.1);
        if remove {
            if map.get(scheme).is_some_and(|v| v == template) { map.remove(scheme); }
        } else if map.len() < 32 || map.contains_key(scheme) {
            map.insert(scheme.to_owned(), template.to_owned());
        }
    }

    pub(crate) fn handled(&self, link: &lean_style::Url) -> Option<lean_style::Url> {
        use std::fmt::Write;
        let template = lock(&self.tab.1).get(link.scheme())?.clone();
        if link.as_str().len() > 65536 { return None; }
        let mut encoded = String::new();
        for b in link.as_str().bytes() {
            if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
                encoded.push(char::from(b));
            } else {
                let _ = write!(encoded, "%{b:02X}");
            }
        }
        let url = lean_style::Url::parse(&template.replacen("%s", &encoded, 1)).ok()?;
        (url.origin() == lean_style::Url::parse(&template).ok()?.origin()).then_some(url)
    }

    /// `engine` tells the engines of a process apart.
    pub fn new(engine: usize, bell: Bell, tab: TabStorage) -> WebStorage {
        WebStorage::make(engine, bell, tab, None)
    }

    /// For the browser: that of a document in a page process. `room` is what may wait for
    /// all documents of the process. What finds none there is lost, as if there were too many.
    pub fn of_process(engine: usize, bell: Bell, tab: TabStorage, room: Share) -> WebStorage {
        WebStorage::make(engine, bell, tab, Some(room))
    }

    fn make(engine: usize, bell: Bell, tab: TabStorage, room: Option<Share>) -> WebStorage {
        let ear = Arc::new(Ear { news: Mutex::default(), bell, engine, room });
        WebStorage { ear, far: None, areas: [None, None], tab }
    }

    /// Takes what the script tells, and returns its answer. `whose` is `None`
    /// for a document that has no storage of its own.
    pub fn told(&mut self, what: &str, values: &[HostArg], whose: impl FnOnce() -> Option<Whose>) -> JsValue {
        let index = match values.first() {
            Some(HostArg::Value(JsValue::Number(n))) if *n == 0.0 => 0,
            Some(HostArg::Value(JsValue::Number(n))) if *n == 1.0 => 1,
            _ => return JsValue::Undefined,
        };
        let text = |i: usize| match values.get(i) {
            Some(HostArg::Value(JsValue::String(s))) => s,
            _ => "null",
        };
        let url = text(1);
        if crate::far::line().is_some() {
            let Some(far) = self.far(whose) else { return JsValue::Undefined };
            match what {
                "used" => far.hear_of(index),
                "items" => return far.items(index).map_or(JsValue::Undefined, JsValue::String),
                "set" => far.change(index, Some(text(2)), Some(text(3)), url),
                "delete" => far.change(index, Some(text(2)), None, url),
                "clear" => far.change(index, None, None, url),
                _ => {}
            }
            return JsValue::Undefined;
        }
        if what == "used" || self.areas[index].is_none() {
            self.open(index, whose);
        }
        let Some(area) = &self.areas[index] else { return JsValue::Undefined };
        match what {
            "items" => return JsValue::String(area.items()),
            "set" => area.change(&self.ear, Some(text(2)), Some(text(3)), url),
            "delete" => area.change(&self.ear, Some(text(2)), None, url),
            "clear" => area.change(&self.ear, None, None, url),
            _ => {}
        }
        JsValue::Undefined
    }

    fn far(&mut self, whose: impl FnOnce() -> Option<Whose>) -> Option<&mut FarAreas> {
        if self.far.is_none() {
            let engine = u32::try_from(self.ear.engine).unwrap_or(u32::MAX);
            self.far = Some(FarAreas::new(whose()?.document?, engine, &self.ear));
        }
        self.far.as_mut()
    }

    /// For the browser: where changes are heard of.
    pub fn ear(&self) -> &Arc<Ear> {
        &self.ear
    }

    /// For the browser: whether an area is open.
    pub fn has(&self, index: usize) -> bool {
        self.areas.get(index).is_some_and(Option::is_some)
    }

    /// For the browser: the items of an area that is open, as a JSON array of pairs.
    pub fn items(&self, index: usize) -> Option<String> {
        self.areas.get(index)?.as_ref().map(|area| area.items())
    }

    /// For the browser: what script of another process has changed. Nothing if the area is
    /// not open.
    pub fn change(&self, index: usize, key: Option<&str>, value: Option<&str>, url: &str) {
        if let Some(Some(area)) = self.areas.get(index) {
            area.change(&self.ear, key, value, url);
        }
    }

    pub fn open(&mut self, index: usize, whose: impl FnOnce() -> Option<Whose>) {
        if self.areas.get(index).is_none_or(Option::is_some) {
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
        if crate::far::line().is_some() {
            if let Some(far) = self.far(whose) {
                far.listen();
            }
            return;
        }
        (0..2).for_each(|i| self.open(i, &whose));
    }

    /// Whether it hears of all changes.
    pub fn listens(&self) -> bool {
        self.far.as_ref().map_or_else(|| self.areas.iter().all(Option::is_some), FarAreas::listens)
    }

    pub fn has_news(&self) -> bool {
        !lock(&self.ear.news).is_empty()
    }

    /// What others have changed.
    pub fn news(&self) -> Vec<News> {
        self.ear.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ear(engine: usize, room: Option<&Share>) -> Arc<Ear> {
        Arc::new(Ear { news: Mutex::default(), bell: Bell::default(), engine, room: room.cloned() })
    }

    #[test]
    fn a_change_is_one_text_for_all_and_has_a_limit_for_all() {
        let area = Area::new(None);
        let room = Share::new(10_000);
        let (from, ears) = (ear(0, None), [1, 2, 3].map(|engine| ear(engine, Some(&room))));
        ears.iter().for_each(|e| area.listen(0, e));
        area.change(&from, Some("\"k\""), Some(&format!("\"{}\"", "v".repeat(1000))), "\"u\"");
        assert!(room.held() > 3000);
        let news = ears.each_ref().map(|e| e.take().remove(0));
        let texts = news.each_ref().map(|n| n.change.clone().unwrap());
        assert!(Arc::ptr_eq(&texts[0], &texts[1]) && Arc::ptr_eq(&texts[0], &texts[2]));
        // It counts until it is passed on.
        assert!(room.held() > 3000);
        drop(news);
        assert_eq!(room.held(), 0);
        // There is room for one of these, and the others have to look again.
        area.change(&from, Some("\"k\""), Some(&format!("\"{}\"", "v".repeat(5000))), "\"u\"");
        assert_eq!(ears.each_ref().map(|e| e.take().remove(0).change.is_some()), [true, false, false]);
        assert_eq!(room.held(), 0);
    }

    #[test]
    fn those_who_are_gone_are_forgotten() {
        let area = Area::new(None);
        (0..100).for_each(|engine| area.listen(0, &ear(engine, None)));
        assert!(lock(&area.0).ears.len() <= 1);
    }
}

#[test]
fn handlers_are_scoped_to_a_tab_and_escape_the_whole_address() {
    let web = WebStorage::default();
    let link = lean_style::Url::parse("web+map:a?b&c#d").unwrap();
    let template = "https://example.org/open?q=%s";
    web.handler("web+map", template, false);
    assert_eq!(web.handled(&link).unwrap().query(), Some("q=web%2Bmap%3Aa%3Fb%26c%23d"));
    assert!(WebStorage::default().handled(&link).is_none());
    web.handler("web+map", template, true);
    assert!(web.handled(&link).is_none());
}
