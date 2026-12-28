//! As with passwords, both the individual records and the file are sealed.
use lean_ipc::address::{Address, Part::*};
use lean_ipc::secret::Zeroizing;
use lean_ipc::wire::{Reader, Wire, Writer};
use lean_net::Profile;

const FILE: &str = "addresses";
const RECORD: &str = "address v1";
const MAX: usize = 64;

#[derive(Default)]
pub(crate) struct Addresses {
    entries: Vec<(u64, Vec<u8>)>,
    last: u64,
    usable: bool,
}

pub(crate) fn label(a: &Address) -> String {
    [
        a.get(Name),
        a.get(Given),
        a.get(Family),
        a.get(Street),
        a.get(House),
        a.get(Zip),
        a.get(City),
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" ")
}

fn open(profile: &Profile, sealed: &[u8]) -> Option<Address> {
    let bytes = profile.open_secret(RECORD, sealed)?;
    let mut r = Reader::new(&bytes);
    let a = Address::read(&mut r).ok()?;
    r.finish().ok()?;
    a.complete().then_some(a)
}

impl Addresses {
    pub fn load(profile: &Profile) -> Self {
        let read = || {
            let Some(bytes) = profile.read_secrets(FILE, 160 << 10).ok()? else {
                return Some(Vec::new());
            };
            let mut r = Reader::new(&bytes);
            let records = r
                .list(MAX, "addresses", |r| {
                    r.bytes(2200, "address").map(<[u8]>::to_vec)
                })
                .ok()?;
            r.finish().ok()?;
            records
                .iter()
                .all(|v| open(profile, v).is_some())
                .then_some(records)
        };
        let Some(rows) = read() else {
            return Self::default();
        };
        Self {
            usable: true,
            last: rows.len() as u64,
            entries: rows
                .into_iter()
                .enumerate()
                .map(|(i, v)| (i as u64 + 1, v))
                .collect(),
        }
    }

    pub fn get(&self, profile: &Profile, id: u64) -> Option<Address> {
        open(profile, &self.entries.iter().find(|r| r.0 == id)?.1)
    }

    pub fn rows(&self, profile: &Profile) -> Vec<(u64, String)> {
        self.entries
            .iter()
            .rev()
            .filter_map(|(id, v)| Some((*id, label(&open(profile, v)?))))
            .collect()
    }

    pub fn accepts(&self, profile: &Profile, a: &Address) -> bool {
        self.usable
            && a.complete()
            && self.entries.len() < MAX
            && !self
                .entries
                .iter()
                .any(|r| open(profile, &r.1).as_ref() == Some(a))
    }

    /// Publish only after a successful write. A changed record gets a fresh id so a stale
    /// menu or another window cannot release or overwrite its replacement.
    pub fn change(&mut self, profile: &Profile, id: Option<u64>, value: Option<&Address>) -> bool {
        if !self.usable {
            return false;
        }
        let mut next = self.entries.clone();
        if let Some(id) = id {
            let Some(i) = next.iter().position(|r| r.0 == id) else {
                return false;
            };
            next.remove(i);
        } else if !value.is_some_and(|a| self.accepts(profile, a)) {
            return false;
        }
        if let Some(a) = value {
            if !a.complete() {
                return false;
            }
            let mut w = Writer::default();
            a.write(&mut w);
            let Some(v) = profile.seal_secret(RECORD, &Zeroizing::new(w.finish())) else {
                return false;
            };
            let Some(new) = self.last.checked_add(1) else {
                return false;
            };
            self.last = new;
            next.push((new, v));
        }
        let mut file = Writer::default();
        file.list(&next, |w, r| w.bytes(&r.1));
        if profile.write_secrets(FILE, &file.finish()).is_err() {
            return false;
        }
        self.entries = next;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_net::ProfileOptions;

    #[test]
    fn addresses_require_a_writable_encrypted_profile() {
        let p = Profile::ephemeral();
        let mut a = Address::default();
        a.set(Street, "Oak Road");
        a.set(City, "Testtown");
        let mut book = Addresses::load(&p);
        assert!(!book.accepts(&p, &a));
        assert!(!book.change(&p, None, Some(&a)));
    }

    #[test]
    fn addresses_are_sealed_and_edits_invalidate_old_choices() {
        let dir = std::env::temp_dir().join(format!("lean-address-{}", std::process::id()));
        let mut a = Address::default();
        assert!(a.set(Street, "Teststraße 74") && a.set(City, "Teststadt"));
        {
            let p = Profile::open_with_key(&dir, ProfileOptions::default(), [5; 32]).unwrap();
            let mut book = Addresses::load(&p);
            assert!(book.change(&p, None, Some(&a)));
            assert!(!book.accepts(&p, &a));
            for bytes in [
                std::fs::read(dir.join("secret-addresses")).unwrap(),
                p.read_secrets(FILE, 160 << 10).unwrap().unwrap(),
            ] {
                assert!(!bytes.windows(9).any(|s| s == b"Teststadt"));
            }
        }
        let p = Profile::open_with_key(&dir, ProfileOptions::default(), [5; 32]).unwrap();
        let mut book = Addresses::load(&p);
        assert_eq!(book.get(&p, 1), Some(a.clone()));
        a.set(City, "New Town");
        assert!(book.change(&p, Some(1), Some(&a)));
        assert!(book.get(&p, 1).is_none());
        assert_eq!(Addresses::load(&p).get(&p, 1), Some(a));
        assert!(book.change(&p, Some(2), None));
        assert!(Addresses::load(&p).rows(&p).is_empty());
        drop(p);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
