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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Mutex, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lean_js::{DatabaseStore, StoreChange};
use lean_net::{AddressSpace, Profile};
use lean_style::Url;

use super::{Phase, Registration, Version};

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

pub(super) struct Shelf {
    kept: Kept,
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

impl Shelf {
    pub fn open(profile: &Profile, origin: &str, site: &str) -> Shelf {
        let kept = match crate::databases::workers(profile, origin, site) {
            Some(store) => Kept::File(store),
            None => Kept::Memory(BTreeMap::new()),
        };
        Shelf { kept, veils: HashMap::new(), unsure: HashSet::new() }
    }

    fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
        match &mut self.kept {
            Kept::File(store) => store.get(key).ok()?,
            Kept::Memory(map) => map.get(key).cloned(),
        }
    }

    /// Whether the changes were made.
    fn change(&mut self, changes: Vec<StoreChange>) -> bool {
        match &mut self.kept {
            Kept::File(store) => store.commit(changes, false).is_ok(),
            Kept::Memory(map) => {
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

    /// The entries of a kind, by name.
    fn all(&mut self, kind: u8, keys_only: bool) -> Vec<(String, Vec<u8>)> {
        let mut all = Vec::new();
        let mut take = |k: &[u8], v: &[u8]| {
            all.push((String::from_utf8_lossy(k.get(1..).unwrap_or_default()).into_owned(), v.to_vec()));
            true
        };
        match &mut self.kept {
            Kept::File(store) => drop(store.scan(&[kind], &[kind + 1], false, keys_only, &mut take)),
            Kept::Memory(map) => map.range(vec![kind]..vec![kind + 1]).for_each(|(k, v)| {
                take(k, v);
            }),
        }
        all
    }

    /// The registrations of an earlier time.
    pub fn load(&mut self) -> (Vec<Registration>, Vec<Version>) {
        for (name, size) in self.all(b'z', false) {
            self.veils.insert(name, size.try_into().map_or(0, u64::from_le_bytes));
        }
        self.unsure = self.veils.keys().cloned().collect();
        let scripts: HashSet<String> = self.all(b's', true).into_iter().map(|(name, _)| name).collect();
        let (mut registrations, mut versions) = (Vec::<Registration>::new(), Vec::<Version>::new());
        // Those that wait come last.
        for (scope, bytes) in self.all(b'r', false).into_iter().chain(self.all(b'w', false)) {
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
            self.change(lost);
        }
        (registrations, versions)
    }

    /// Keeps a registration with its versions, the active one and the one that
    /// waits, and with the scripts that are not here yet; those of `old` go. All
    /// of that happens, or nothing: whenever the browser ends, there is a version
    /// that can answer.
    pub fn keep(&mut self, r: &Registration, active: Option<&Version>, waiting: Option<&Version>, old: Option<u32>) -> bool {
        let Some(first) = active.or(waiting) else { return false };
        let second = waiting.filter(|_| active.is_some());
        let mut changes = vec![StoreChange::Put(key('r', &r.scope), record(r, first))];
        changes.push(match second {
            Some(v) => StoreChange::Put(key('w', &r.scope), record(r, v)),
            None => StoreChange::Delete(key('w', &r.scope)),
        });
        for v in [Some(first), second].into_iter().flatten() {
            let Some(scripts) = &v.fresh else { continue };
            let all = super::lock(&scripts.0);
            let parts = all.iter().flat_map(|(url, s)| [url.as_bytes(), s.mime.as_bytes(), s.text.as_bytes()]);
            changes.push(StoreChange::Put(key('s', &v.id.to_string()), join(parts)));
        }
        changes.extend(old.map(|old| StoreChange::Delete(key('s', &old.to_string()))));
        self.change(changes)
    }

    pub fn scripts(&mut self, version: u32) -> Option<Scripts> {
        let bytes = self.get(&key('s', &version.to_string()))?;
        let all = texts(&bytes)?;
        let all = all.chunks_exact(3).map(|s| (s[0].clone(), Script { mime: s[1].clone(), text: s[2].clone() }));
        Some(Scripts(Mutex::new(all.collect())))
    }

    pub fn forget(&mut self, version: u32) {
        self.change(vec![StoreChange::Delete(key('s', &version.to_string()))]);
    }

    pub fn forget_registration(&mut self, scope: &str) {
        self.change(vec![StoreChange::Delete(key('r', scope)), StoreChange::Delete(key('w', scope))]);
    }

    /// Keeps an answer that nobody may read, if there is room for it.
    pub fn veil(&mut self, name: &str, veil: &Veil) -> bool {
        let size = veil.body.len() as u64;
        if name.len() > 64 || self.veils.values().sum::<u64>().saturating_add(size) > MAX_VEILED || self.veils.len() >= 4096 {
            return false;
        }
        let status = veil.status.to_string();
        let headers = veil.headers.iter().flat_map(|(k, v)| [k.as_bytes(), v.as_bytes()]);
        let bytes = join([veil.body.as_slice(), status.as_bytes(), veil.url.as_bytes()].into_iter().chain(headers));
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

    pub fn veiled(&mut self, name: &str) -> Option<Veil> {
        self.veils.get(name)?;
        let bytes = self.get(&key('v', name))?;
        let parts = split(&bytes)?;
        let (body, rest) = parts.split_first()?;
        let rest: Vec<String> = rest.iter().map(|t| String::from_utf8_lossy(t).into_owned()).collect();
        let [status, url, headers @ ..] = rest.as_slice() else { return None };
        Some(Veil { status: status.parse().ok()?, url: url.clone(), headers: pairs(headers), body: body.to_vec() })
    }

    /// Whether [`sweep`](Self::sweep) has something to do.
    pub fn is_unsure(&self) -> bool {
        !self.unsure.is_empty()
    }

    /// Removes the veiled answers of an earlier time that no cache has: the
    /// browser had ended before that was done. Those that came since then may be
    /// on their way into one.
    pub fn sweep(&mut self, used: &[String]) {
        let used: HashSet<&str> = used.iter().map(String::as_str).collect();
        let lost: Vec<String> = std::mem::take(&mut self.unsure).into_iter().filter(|name| !used.contains(name.as_str())).collect();
        let changes: Vec<_> = lost.iter().flat_map(|name| [StoreChange::Delete(key('v', name)), StoreChange::Delete(key('z', name))]).collect();
        if !changes.is_empty() && self.change(changes) {
            for name in &lost {
                self.veils.remove(name);
            }
        }
    }

    pub fn unveil(&mut self, name: &str) {
        if self.veils.remove(name).is_some() {
            self.change(vec![StoreChange::Delete(key('v', name)), StoreChange::Delete(key('z', name))]);
        }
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
        let mut shelf = Shelf { kept: Kept::Memory(BTreeMap::new()), veils: HashMap::new(), unsure: HashSet::new() };
        let veil = |n: usize| Veil { status: 200, url: "http://b.test/".into(), headers: vec![("a".into(), "b".into())], body: vec![7; n] };
        assert!(shelf.veil("k1", &veil(3)));
        let back = shelf.veiled("k1").unwrap();
        assert_eq!((back.status, back.body, back.headers.len()), (200, vec![7; 3], 1));
        assert!(!shelf.veil("k2", &veil(MAX_VEILED as usize)));
        assert!(shelf.veiled("k2").is_none());
        shelf.unveil("k1");
        assert!(shelf.veiled("k1").is_none());
    }
}
