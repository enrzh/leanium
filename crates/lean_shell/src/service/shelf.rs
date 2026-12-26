//! What is kept of service workers: in a file next to the databases of the
//! partition, with their quota, encryption and end, or in memory in a private
//! window.
//!
//! ```text
//! r<scope>    a registration with its newest version that is installed
//! s<version>  the scripts of that
//! v<name>     an answer that nobody may read, in a cache
//! z<name>     its size
//! ```

use std::collections::{BTreeMap, HashMap};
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
        Shelf { kept, veils: HashMap::new() }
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
        let (mut registrations, mut versions) = (Vec::new(), Vec::new());
        for (scope, bytes) in self.all(b'r', false) {
            if let Some((r, v)) = texts(&bytes).and_then(|t| read(scope, &t)) {
                registrations.push(r);
                versions.push(v);
            }
        }
        let known = |name: &str| versions.iter().any(|v: &Version| v.id.to_string() == name);
        let lost = self.all(b's', true).into_iter().filter(|(name, _)| !known(name));
        let lost: Vec<_> = lost.map(|(name, _)| StoreChange::Delete(key('s', &name))).collect();
        if !lost.is_empty() {
            self.change(lost);
        }
        (registrations, versions)
    }

    /// Keeps a registration with a version, whose scripts are given if they are
    /// not here yet.
    pub fn keep(&mut self, r: &Registration, v: &Version, scripts: Option<&Scripts>) -> bool {
        let space = match v.space {
            AddressSpace::Loopback => "0",
            AddressSpace::Local => "1",
            AddressSpace::Public => "2",
        };
        let flag = |on: bool| if on { "1" } else { "" }.to_owned();
        let checked = r.checked.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let mut texts = vec![
            r.id.to_string(), r.via.clone(), checked.to_string(), v.id.to_string(), v.url.to_string(), flag(v.module),
            flag(matches!(v.phase, Phase::Activating | Phase::Activated)), flag(v.hears), space.to_owned(),
        ];
        texts.extend(v.headers.iter().flat_map(|(k, v)| [k.clone(), v.clone()]));
        let mut changes = vec![StoreChange::Put(key('r', &r.scope), join(texts.iter().map(String::as_bytes)))];
        if let Some(scripts) = scripts {
            let all = super::lock(&scripts.0);
            let parts = all.iter().flat_map(|(url, s)| [url.as_bytes(), s.mime.as_bytes(), s.text.as_bytes()]);
            changes.push(StoreChange::Put(key('s', &v.id.to_string()), join(parts)));
        }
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
        self.change(vec![StoreChange::Delete(key('r', scope))]);
    }

    /// Keeps an answer that nobody may read. Without room it is lost, and
    /// whoever asks for it later gets it from the network.
    pub fn veil(&mut self, name: &str, veil: &Veil) {
        let size = veil.body.len() as u64;
        if name.len() > 64 || self.veils.values().sum::<u64>().saturating_add(size) > MAX_VEILED || self.veils.len() >= 4096 {
            return;
        }
        let status = veil.status.to_string();
        let headers = veil.headers.iter().flat_map(|(k, v)| [k.as_bytes(), v.as_bytes()]);
        let bytes = join([veil.body.as_slice(), status.as_bytes(), veil.url.as_bytes()].into_iter().chain(headers));
        let changes = vec![
            StoreChange::Put(key('v', name), bytes),
            StoreChange::Put(key('z', name), size.to_le_bytes().to_vec()),
        ];
        if self.change(changes) {
            self.veils.insert(name.to_owned(), size);
        }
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

    pub fn unveil(&mut self, name: &str) {
        if self.veils.remove(name).is_some() {
            self.change(vec![StoreChange::Delete(key('v', name)), StoreChange::Delete(key('z', name))]);
        }
    }
}

/// Undoes [`Shelf::keep`]. One that was not active waits again.
fn read(scope: String, texts: &[String]) -> Option<(Registration, Version)> {
    let [id, via, checked, version, url, module, active, hears, space, headers @ ..] = texts else { return None };
    let (id, version, active) = (id.parse().ok()?, version.parse().ok()?, active == "1");
    let slots = if active { [None, None, Some(version)] } else { [None, Some(version), None] };
    let checked = SystemTime::checked_add(&UNIX_EPOCH, Duration::from_secs(checked.parse().ok()?))?;
    let registration = Registration { id, scope, via: via.clone(), slots, checked, gone: false, moving: false };
    let version = Version {
        id: version,
        url: Url::parse(url).ok()?,
        module: module == "1",
        phase: if active { Phase::Activated } else { Phase::Installed },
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
        let mut shelf = Shelf { kept: Kept::Memory(BTreeMap::new()), veils: HashMap::new() };
        let veil = |n: usize| Veil { status: 200, url: "http://b.test/".into(), headers: vec![("a".into(), "b".into())], body: vec![7; n] };
        shelf.veil("k1", &veil(3));
        let back = shelf.veiled("k1").unwrap();
        assert_eq!((back.status, back.body, back.headers.len()), (200, vec![7; 3], 1));
        shelf.veil("k2", &veil(MAX_VEILED as usize));
        assert!(shelf.veiled("k2").is_none());
        shelf.unveil("k1");
        assert!(shelf.veiled("k1").is_none());
    }
}
