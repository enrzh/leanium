//! What is kept of service workers: in a file next to the databases of the
//! partition, with their quota, encryption and end, or in memory in a private
//! window.
//!
//! ```text
//! r<scope>    a registration with its active version, or with the one that waits
//!             if there is no other
//! w<scope>    the same with the version that waits beside an active one
//! s<version>  the scripts of a version
//! v<name>     an answer that nobody may read, in a cache
//! z<name>     its size
//! ```

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lean_js::{DatabaseStore, StoreChange};
use lean_net::{AddressSpace, Profile};
use lean_style::Url;

use super::{lock, Phase, Place, Registration, Version};

/// Bytes of answers that nobody may read, for a partition.
const MAX_VEILED: u64 = 64 << 20;

/// A script as it came.
#[derive(Clone, PartialEq)]
pub(super) struct Script {
    pub mime: String,
    pub text: String,
}

/// By the URL that was asked for. Grows while a version is installed.
#[derive(Default)]
pub(super) struct Scripts(pub Mutex<HashMap<String, Script>>);

/// An answer that nobody may read: where it came from, and all of it.
pub(super) struct Veil {
    pub status: u16,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

enum Kept {
    File(Box<dyn DatabaseStore>),
    Memory(BTreeMap<Vec<u8>, Vec<u8>>),
}

/// Shelves with changes that are not written yet.
pub(super) type Due = Mutex<Vec<Arc<Shelf>>>;

/// What is kept for a place. Its files are behind a lock of their own, as they may take a
/// while: whoever has the hub locked must not call anything here but [`keep`](Self::keep),
/// [`forget`](Self::forget) and [`forget_registration`](Self::forget_registration). These only
/// say what is to be written, and [`settle`](Self::settle) writes it later.
pub(super) struct Shelf {
    pub place: Place,
    /// The user has removed the data.
    closed: AtomicBool,
    queue: Mutex<Queue>,
    due: Weak<Due>,
    disk: Mutex<Disk>,
}

/// Changes that are made together, and the scripts among them.
struct Batch {
    changes: Vec<StoreChange>,
    scripts: Vec<(u32, Arc<Scripts>)>,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Batch>,
    /// One of them is being written.
    writes: bool,
    /// Scripts that are in the file by now, until somebody has heard of it.
    written: Vec<(u32, Arc<Scripts>)>,
    /// How many batches there ever were.
    count: u64,
}

#[derive(Default)]
pub(super) struct Disk {
    /// `None` until it is loaded.
    kept: Option<Kept>,
    /// The veiled answers and their sizes.
    veils: HashMap<String, u64>,
    /// Those from before the browser was started, until somebody has said which of
    /// them are still in a cache.
    unsure: HashSet<String>,
}

fn join<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(&(part.len() as u32).to_le_bytes());
        out.extend_from_slice(part);
    }
    out
}

fn split(mut bytes: &[u8]) -> Option<Vec<&[u8]>> {
    let mut all = Vec::new();
    while !bytes.is_empty() {
        let (size, rest) = bytes.split_first_chunk::<4>()?;
        let (part, rest) = rest.split_at_checked(u32::from_le_bytes(*size) as usize)?;
        all.push(part);
        bytes = rest;
    }
    Some(all)
}

fn texts(bytes: &[u8]) -> Option<Vec<String>> {
    split(bytes)?.into_iter().map(|t| String::from_utf8(t.to_vec()).ok()).collect()
}

fn pairs(all: &[String]) -> Vec<(String, String)> {
    all.chunks_exact(2).map(|p| (p[0].clone(), p[1].clone())).collect()
}

fn key(kind: char, name: &str) -> Vec<u8> {
    format!("{kind}{name}").into_bytes()
}

impl Disk {
    fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
        match self.kept.as_mut()? {
            Kept::File(store) => store.get(key).ok()?,
            Kept::Memory(map) => map.get(key).cloned(),
        }
    }

    /// Whether the changes were made.
    fn change(&mut self, changes: Vec<StoreChange>) -> bool {
        match &mut self.kept {
            None => false,
            Some(Kept::File(store)) => store.commit(changes, false).is_ok(),
            Some(Kept::Memory(map)) => {
                for change in changes {
                    match change {
                        StoreChange::Put(k, v) => drop(map.insert(k, v)),
                        StoreChange::Delete(k) => drop(map.remove(&k)),
                        StoreChange::DeleteRange(..) => {}
                    }
                }
                true
            }
        }
    }

    /// Whether a veiled answer of this size can get this name.
    fn has_room(&self, name: &str, size: u64) -> bool {
        let old = self.veils.get(name).copied();
        let others = self.veils.values().sum::<u64>().saturating_sub(old.unwrap_or(0));
        name.len() <= 64 && others.saturating_add(size) <= MAX_VEILED && (old.is_some() || self.veils.len() < 4096)
    }

    /// Writes a veiled answer, whose body has this size.
    fn put_veil(&mut self, name: &str, bytes: Vec<u8>, size: u64) -> bool {
        let changes = vec![
            StoreChange::Put(key('v', name), bytes),
            StoreChange::Put(key('z', name), size.to_le_bytes().to_vec()),
        ];
        let kept = self.change(changes);
        if kept {
            self.veils.insert(name.to_owned(), size);
        }
        kept
    }

    fn remove_veils(&mut self, names: &[String]) {
        let names: Vec<&String> = names.iter().filter(|name| self.veils.contains_key(*name)).collect();
        let changes: Vec<_> = names.iter().flat_map(|name| [StoreChange::Delete(key('v', name)), StoreChange::Delete(key('z', name))]).collect();
        if !changes.is_empty() && self.change(changes) {
            for name in names {
                self.veils.remove(name);
            }
        }
    }

    /// The entries of a kind, by name.
    fn all(&mut self, kind: u8, keys_only: bool) -> Vec<(String, Vec<u8>)> {
        let mut all = Vec::new();
        let mut take = |k: &[u8], v: &[u8]| {
            all.push((String::from_utf8_lossy(k.get(1..).unwrap_or_default()).into_owned(), v.to_vec()));
            true
        };
        match &mut self.kept {
            None => {}
            Some(Kept::File(store)) => drop(store.scan(&[kind], &[kind + 1], false, keys_only, &mut take)),
            Some(Kept::Memory(map)) => map.range(vec![kind]..vec![kind + 1]).for_each(|(k, v)| {
                take(k, v);
            }),
        }
        all
    }
}

impl Shelf {
    pub fn new(place: Place, due: Weak<Due>) -> Shelf {
        Shelf { place, closed: AtomicBool::new(false), queue: Mutex::default(), due, disk: Mutex::default() }
    }

    /// The user has removed the data: nothing is written or found any more. Never waits.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// How often something was to be written. What was loaded before that is old.
    pub fn count(&self) -> u64 {
        lock(&self.queue).count
    }

    /// The files, with all that was to be written.
    fn disk(&self) -> MutexGuard<'_, Disk> {
        let mut disk = lock(&self.disk);
        if self.is_closed() {
            *disk = Disk::default();
        }
        loop {
            let batch = {
                let queue = &mut *lock(&self.queue);
                let batch = queue.waiting.pop_front();
                queue.writes = batch.is_some();
                batch
            };
            let Some(batch) = batch else { return disk };
            if disk.change(batch.changes) {
                lock(&self.queue).written.extend(batch.scripts);
            }
        }
    }

    fn note(self: &Arc<Self>, changes: Vec<StoreChange>, scripts: Vec<(u32, Arc<Scripts>)>) {
        {
            let queue = &mut *lock(&self.queue);
            queue.count += 1;
            queue.waiting.push_back(Batch { changes, scripts });
        }
        let Some(due) = self.due.upgrade() else { return };
        let mut due = lock(&due);
        if !due.iter().any(|other| Arc::ptr_eq(other, self)) {
            due.push(self.clone());
        }
    }

    /// Writes what is to be written, or waits until another thread has. The scripts that are
    /// kept since the last time, with their versions.
    pub fn settle(&self) -> Vec<(u32, Arc<Scripts>)> {
        drop(self.disk());
        std::mem::take(&mut lock(&self.queue).written)
    }

    pub fn is_settled(&self) -> bool {
        let queue = lock(&self.queue);
        queue.waiting.is_empty() && !queue.writes
    }

    /// Has the files be busy.
    #[cfg(test)]
    pub fn busy(&self) -> MutexGuard<'_, Disk> {
        lock(&self.disk)
    }

    /// The registrations of an earlier time.
    pub fn load(&self, profile: &Profile) -> (Vec<Registration>, Vec<Version>) {
        {
            let mut disk = lock(&self.disk);
            if disk.kept.is_none() {
                disk.kept = Some(match crate::databases::workers(profile, &self.place.origin, &self.place.site) {
                    Some(store) => Kept::File(store),
                    None => Kept::Memory(BTreeMap::new()),
                });
                for (name, size) in disk.all(b'z', false) {
                    disk.veils.insert(name, size.try_into().map_or(0, u64::from_le_bytes));
                }
                disk.unsure = disk.veils.keys().cloned().collect();
            }
        }
        let disk = &mut *self.disk();
        let scripts: HashSet<String> = disk.all(b's', true).into_iter().map(|(name, _)| name).collect();
        let (mut registrations, mut versions) = (Vec::<Registration>::new(), Vec::<Version>::new());
        // Those that wait come last.
        for (scope, bytes) in disk.all(b'r', false).into_iter().chain(disk.all(b'w', false)) {
            let Some((r, v)) = texts(&bytes).and_then(|t| read(scope, &t)) else { continue };
            if !scripts.contains(&v.id.to_string()) {
                continue;
            }
            match registrations.iter_mut().find(|other| other.scope == r.scope) {
                Some(other) if other.slots[1].is_none() && r.slots[1].is_some() => other.slots[1] = r.slots[1],
                Some(_) => continue,
                None => registrations.push(r),
            }
            versions.push(v);
        }
        let known: HashSet<String> = versions.iter().map(|v| v.id.to_string()).collect();
        let lost: Vec<_> = scripts.difference(&known).map(|name| StoreChange::Delete(key('s', name))).collect();
        if !lost.is_empty() {
            disk.change(lost);
        }
        (registrations, versions)
    }

    /// Has a registration be kept with its versions, the active one and the one that
    /// waits, and with the scripts that are not here yet; those of `old` go. All
    /// of that happens, or nothing: whenever the browser ends, there is a version
    /// that can answer.
    pub fn keep(self: &Arc<Self>, r: &Registration, active: Option<&Version>, waiting: Option<&Version>, old: Option<u32>) {
        let Some(first) = active.or(waiting) else { return };
        let second = waiting.filter(|_| active.is_some());
        let mut changes = vec![StoreChange::Put(key('r', &r.scope), record(r, first))];
        changes.push(match second {
            Some(v) => StoreChange::Put(key('w', &r.scope), record(r, v)),
            None => StoreChange::Delete(key('w', &r.scope)),
        });
        let mut fresh = Vec::new();
        for v in [Some(first), second].into_iter().flatten() {
            let Some(scripts) = &v.fresh else { continue };
            let all = super::lock(&scripts.0);
            let parts = all.iter().flat_map(|(url, s)| [url.as_bytes(), s.mime.as_bytes(), s.text.as_bytes()]);
            changes.push(StoreChange::Put(key('s', &v.id.to_string()), join(parts)));
            fresh.push((v.id, scripts.clone()));
        }
        changes.extend(old.map(|old| StoreChange::Delete(key('s', &old.to_string()))));
        self.note(changes, fresh);
    }

    pub fn scripts(&self, version: u32) -> Option<Scripts> {
        let bytes = self.disk().get(&key('s', &version.to_string()))?;
        let all = texts(&bytes)?;
        let all = all.chunks_exact(3).map(|s| (s[0].clone(), Script { mime: s[1].clone(), text: s[2].clone() }));
        Some(Scripts(Mutex::new(all.collect())))
    }

    pub fn forget(self: &Arc<Self>, version: u32) {
        self.note(vec![StoreChange::Delete(key('s', &version.to_string()))], Vec::new());
    }

    pub fn forget_registration(self: &Arc<Self>, scope: &str) {
        self.note(vec![StoreChange::Delete(key('r', scope)), StoreChange::Delete(key('w', scope))], Vec::new());
    }

    /// Keeps an answer that nobody may read, if there is room for it.
    pub fn veil(&self, name: &str, veil: &Veil) -> bool {
        let size = veil.body.len() as u64;
        let mut disk = self.disk();
        if !disk.has_room(name, size) {
            return false;
        }
        let status = veil.status.to_string();
        let headers = veil.headers.iter().flat_map(|(k, v)| [k.as_bytes(), v.as_bytes()]);
        let bytes = join([veil.body.as_slice(), status.as_bytes(), veil.url.as_bytes()].into_iter().chain(headers));
        disk.put_veil(name, bytes, size)
    }

    /// Keeps one that is here under another name as well. It is only read if there is room.
    pub fn copy_veil(&self, from: &str, name: &str) -> bool {
        let mut disk = self.disk();
        let Some(size) = disk.veils.get(from).copied().filter(|size| disk.has_room(name, *size)) else { return false };
        if from == name {
            return true;
        }
        let Some(bytes) = disk.get(&key('v', from)) else { return false };
        disk.put_veil(name, bytes, size)
    }

    pub fn veiled(&self, name: &str) -> Option<Veil> {
        let bytes = {
            let mut disk = self.disk();
            disk.veils.get(name)?;
            disk.get(&key('v', name))?
        };
        let parts = split(&bytes)?;
        let (body, rest) = parts.split_first()?;
        let rest: Vec<String> = rest.iter().map(|t| String::from_utf8_lossy(t).into_owned()).collect();
        let [status, url, headers @ ..] = rest.as_slice() else { return None };
        Some(Veil { status: status.parse().ok()?, url: url.clone(), headers: pairs(headers), body: body.to_vec() })
    }

    /// Whether [`sweep`](Self::sweep) has something to do.
    pub fn is_unsure(&self) -> bool {
        !self.disk().unsure.is_empty()
    }

    /// Removes the veiled answers of an earlier time that no cache has: the
    /// browser had ended before that was done. Those that came since then may be
    /// on their way into one.
    pub fn sweep(&self, used: &[String]) {
        let used: HashSet<&str> = used.iter().map(String::as_str).collect();
        let disk = &mut *self.disk();
        let lost: Vec<String> = std::mem::take(&mut disk.unsure).into_iter().filter(|name| !used.contains(name.as_str())).collect();
        disk.remove_veils(&lost);
    }

    pub fn unveil(&self, names: &[String]) {
        self.disk().remove_veils(names);
    }
}

/// A registration with one of its versions.
fn record(r: &Registration, v: &Version) -> Vec<u8> {
    let space = match v.space {
        AddressSpace::Loopback => "0",
        AddressSpace::Local => "1",
        AddressSpace::Public => "2",
    };
    // One that was cut off while it was being activated goes on with that.
    let phase = match v.phase {
        Phase::Activated => "1",
        Phase::Activating => "2",
        Phase::Installing | Phase::Installed => "",
    };
    let flag = |on: bool| if on { "1" } else { "" }.to_owned();
    let checked = r.checked.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let mut texts = vec![
        r.id.to_string(), r.via.clone(), checked.to_string(), v.id.to_string(), v.url.to_string(), flag(v.module),
        phase.to_owned(), flag(v.hears), space.to_owned(),
    ];
    texts.extend(v.headers.iter().flat_map(|(k, v)| [k.clone(), v.clone()]));
    join(texts.iter().map(String::as_bytes))
}

/// Undoes [`record`]. One that was not active waits again.
fn read(scope: String, texts: &[String]) -> Option<(Registration, Version)> {
    let [id, via, checked, version, url, module, active, hears, space, headers @ ..] = texts else { return None };
    let (id, version) = (id.parse().ok()?, version.parse().ok()?);
    let phase = match active.as_str() {
        "1" => Phase::Activated,
        "2" => Phase::Activating,
        _ => Phase::Installed,
    };
    let slots = if phase != Phase::Installed { [None, None, Some(version)] } else { [None, Some(version), None] };
    let checked = SystemTime::checked_add(&UNIX_EPOCH, Duration::from_secs(checked.parse().ok()?))?;
    let registration = Registration { id, scope, via: via.clone(), slots, checked, gone: false, moving: false };
    let version = Version {
        id: version,
        url: Url::parse(url).ok()?,
        module: module == "1",
        phase,
        skips: false,
        hears: hears == "1",
        space: match space.as_str() {
            "0" => AddressSpace::Loopback,
            "1" => AddressSpace::Local,
            _ => AddressSpace::Public,
        },
        headers: pairs(headers),
        fresh: None,
        seen: Weak::new(),
    };
    Some((registration, version))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_come_back_as_they_were() {
        let parts: [&[u8]; 3] = [b"one", b"", b"three"];
        assert_eq!(split(&join(parts)), Some(parts.to_vec()));
        assert_eq!(split(&[9, 0, 0, 0, 1]), None);
        assert_eq!(split(&[1, 0]), None);
    }

    #[test]
    fn veiled_answers_have_a_limit() {
        let shelf = Shelf::new(Place { origin: "https://a.test".into(), site: "https://a.test".into() }, Weak::new());
        assert!(!shelf.veil("k1", &Veil { status: 200, url: String::new(), headers: Vec::new(), body: Vec::new() }), "it is not open");
        shelf.load(&Profile::ephemeral());
        let veil = |n: usize| Veil { status: 200, url: "http://b.test/".into(), headers: vec![("a".into(), "b".into())], body: vec![7; n] };
        assert!(shelf.veil("k1", &veil(3)));
        let back = shelf.veiled("k1").unwrap();
        assert_eq!((back.status, back.body, back.headers.len()), (200, vec![7; 3], 1));
        assert!(!shelf.veil("k2", &veil(MAX_VEILED as usize)));
        assert!(shelf.veiled("k2").is_none());
        // One from a cache gets another name.
        assert!(shelf.copy_veil("k1", "k3") && shelf.copy_veil("k1", "k3"));
        assert_eq!(shelf.veiled("k3").unwrap().body, vec![7; 3]);
        assert!(!shelf.copy_veil("k2", "k4") && !shelf.copy_veil("k1", &"k".repeat(65)));
        assert!(!shelf.veil("k4", &veil(MAX_VEILED as usize - 5)));
        shelf.unveil(&["k1".into(), "nothing".into()]);
        assert!(shelf.veiled("k1").is_none() && shelf.veiled("k3").is_some());
        shelf.close();
        assert!(shelf.veiled("k3").is_none() && !shelf.veil("k5", &veil(1)));
    }
}
