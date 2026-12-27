//! Which files and folders pages have put into their databases, so that they have them again the
//! next time. A page keeps only a name that it has made up itself; what that stands for is here,
//! for its origin alone. It is nothing that a page may read by itself: the user is asked again,
//! see `crate::handles`.

use std::path::{Path, PathBuf};

use lean_net::Profile;

const HEAD: &str = "leanium-files 1";
/// What it is called in the profile.
pub const FILE: &str = "files";
/// Most of one origin, and of all. The oldest go first.
const MAX_OWN: usize = 100;
const MAX_ALL: usize = 1000;
const MAX_ORIGIN: usize = 270;
const MAX_PATH: usize = 1024;
const MAX_FILE: usize = (MAX_ALL + 1) * (MAX_ORIGIN + MAX_PATH + 64);

#[derive(Clone, Debug, PartialEq)]
struct One {
    origin: String,
    name: String,
    is_folder: bool,
    path: PathBuf,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Shelved(Vec<One>);

/// Whether a page may call one so: what `crypto.randomUUID` makes.
fn is_name(name: &str) -> bool {
    name.len() == 36 && name.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

impl Shelved {
    pub fn load(profile: &Profile) -> Shelved {
        profile.read_own(FILE, MAX_FILE).map(|b| Shelved::parse(&b)).unwrap_or_default()
    }

    /// False if nothing is kept beyond this window.
    pub fn keep(&self, profile: &Profile) -> bool {
        profile.write_own(FILE, &self.to_bytes()).is_ok()
    }

    /// Forgets all of them, also in the profile.
    pub fn clear(&mut self, profile: &Profile) {
        self.0.clear();
        let _ = profile.remove_own(FILE);
    }

    /// What this origin calls `name` is there. False if that cannot be kept.
    pub fn put(&mut self, origin: &str, name: &str, path: &Path, is_folder: bool) -> bool {
        let fits = path.is_absolute() && path.to_str().is_some_and(|p| p.len() <= MAX_PATH && !p.contains(['\t', '\n', '\r']));
        if !fits || !is_name(name) || origin.is_empty() || origin == "null" || origin.len() > MAX_ORIGIN || origin.contains(['\t', '\n', '\r']) {
            return false;
        }
        self.0.retain(|o| o.origin != origin || o.name != name);
        let own = |o: &One| o.origin == origin;
        if self.0.iter().filter(|o| own(o)).count() >= MAX_OWN {
            self.0.iter().position(own).map(|at| self.0.remove(at));
        } else if self.0.len() >= MAX_ALL {
            self.0.remove(0);
        }
        self.0.push(One { origin: origin.to_owned(), name: name.to_owned(), is_folder, path: path.to_owned() });
        true
    }

    /// What this origin has called so, and whether it was a folder.
    pub fn get(&self, origin: &str, name: &str) -> Option<(PathBuf, bool)> {
        self.0.iter().find(|o| o.origin == origin && o.name == name).map(|o| (o.path.clone(), o.is_folder))
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = format!("{HEAD}\n");
        for o in &self.0 {
            out.push_str(&format!("{}\t{}\t{}\t{}\n", o.origin, o.name, if o.is_folder { 'd' } else { 'f' }, o.path.to_string_lossy()));
        }
        out.into_bytes()
    }

    fn parse(bytes: &[u8]) -> Shelved {
        let mut all = Shelved::default();
        let Ok(text) = std::str::from_utf8(bytes) else { return all };
        let mut lines = text.split('\n');
        if lines.next() != Some(HEAD) {
            return all;
        }
        for line in lines {
            let parts: Vec<&str> = line.split('\t').collect();
            if let [origin, name, kind @ ("f" | "d"), path] = parts[..] {
                all.put(origin, name, Path::new(path), kind == "d");
            }
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(i: usize) -> String {
        format!("00000000-0000-4000-8000-{i:012x}")
    }

    #[test]
    fn each_origin_has_its_own() {
        let mut all = Shelved::default();
        assert!(all.put("https://a.test", &name(1), Path::new("/u/a b.txt"), false));
        assert!(all.put("https://b.test", &name(1), Path::new("/u/other"), true));
        assert_eq!(all.get("https://a.test", &name(1)), Some(("/u/a b.txt".into(), false)));
        assert_eq!(all.get("https://b.test", &name(1)), Some(("/u/other".into(), true)));
        assert_eq!(all.get("https://c.test", &name(1)), None);
        for (origin, called, path) in [("null", name(2), "/u/a"), ("https://a.test", "x".into(), "/u/a"), ("https://a.test", name(2), "a"), ("https://a.test", name(2), "/u/a\nb")] {
            assert!(!all.put(origin, &called, Path::new(path), false), "{origin} {called} {path}");
        }
        assert_eq!(Shelved::parse(&all.to_bytes()), all);
        for bad in [&b""[..], b"\xff", b"else\n", b"leanium-files 1\nhttps://a.test\tx\tf\t/a\n\t\t\t\n"] {
            assert_eq!(Shelved::parse(bad), Shelved::default());
        }
    }

    #[test]
    fn one_origin_does_not_push_out_the_others() {
        let mut all = Shelved::default();
        assert!(all.put("https://a.test", &name(0), Path::new("/a"), false));
        for i in 0..MAX_OWN + 5 {
            assert!(all.put("https://b.test", &name(i), Path::new("/b"), false));
        }
        assert_eq!(all.0.len(), MAX_OWN + 1);
        assert!(all.get("https://a.test", &name(0)).is_some() && all.get("https://b.test", &name(4)).is_none());
    }
}
