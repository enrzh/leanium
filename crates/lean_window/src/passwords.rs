//! The passwords that the user has saved, in the profile if that is encrypted, and nowhere
//! else: a private window and a profile without a key keep none.
//!
//! Each password is sealed by itself, together with its origin and its name, and the file
//! with all of them once more (`lean_net`, `profile/secrets.rs`). So the list can be in
//! memory without a single password in the clear; one is opened only when it is needed.

use lean_ipc::secret::{Secret, MAX_NAME, MAX_PASSWORD};
use lean_net::Profile;
use lean_style::Url;

use crate::transfer::Login;

const HEAD: &str = "leanium-passwords 1";
/// Their name in the profile, see [`Profile::remove_secrets`].
pub const FILE: &str = "passwords";
const MAX_ENTRIES: usize = 2000;
const MAX_NEVER: usize = 1000;
/// Longest origin: a host has at most 253 characters.
const MAX_ORIGIN: usize = 300;
/// More than [`Passwords::to_bytes`] ever makes.
const MAX_FILE: usize = 16 << 20;

/// Whether passwords are saved and offered for an origin, as [`Judge::origin`] writes it:
/// only if nobody on the way can read or change the page.
///
/// [`Judge::origin`]: lean_shell::security::Judge::origin
pub(crate) fn allowed(origin: &str) -> bool {
    if origin.len() > MAX_ORIGIN || origin.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Ok(url) = Url::parse(origin) else { return false };
    match (url.scheme(), url.host_str()) {
        ("https", Some(host)) => !host.is_empty(),
        ("http", Some(host)) => matches!(host, "localhost" | "127.0.0.1" | "[::1]"),
        _ => false,
    }
}

/// One saved login.
#[derive(Clone)]
pub(crate) struct Entry {
    /// Another one for each, as long as the browser runs.
    pub id: u64,
    pub origin: String,
    pub name: String,
    sealed: Vec<u8>,
}

/// What is known of a login that was sent.
#[derive(Debug, PartialEq)]
pub(crate) enum Known {
    New,
    /// This name has another password.
    Changed(String),
    Same,
}

#[derive(Default)]
pub(crate) struct Passwords {
    /// The latest last.
    all: Vec<Entry>,
    /// Sites that the user does not want to be asked about.
    never: Vec<String>,
    /// The profile keeps passwords.
    usable: bool,
    /// The file is there and cannot be read. It is left alone until the user deletes it.
    broken: bool,
    last: u64,
    /// Another one after each change.
    version: u64,
}

fn about(origin: &str, name: &str) -> String {
    // No origin contains a line break.
    format!("{origin}\n{name}")
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let digit = |b: &u8| char::from(*b).to_digit(16).and_then(|d| u8::try_from(d).ok());
    let pair = |p: &[u8]| Some(digit(p.first()?)? << 4 | digit(p.get(1)?)?);
    text.as_bytes().chunks(2).map(pair).collect()
}

impl Passwords {
    pub fn load(profile: &Profile) -> Passwords {
        let mut all = Passwords { usable: profile.keeps_secrets(), ..Passwords::default() };
        if all.usable {
            all.broken = match profile.read_secrets(FILE, MAX_FILE) {
                Ok(None) => false,
                Ok(Some(bytes)) => all.parse(&bytes).is_none(),
                Err(_) => true,
            };
            if all.broken {
                all.all.clear();
                all.never.clear();
            }
        }
        all
    }

    /// Whether this profile keeps passwords at all.
    pub fn is_usable(&self) -> bool {
        self.usable
    }

    /// Whether there is a file that cannot be read.
    pub fn is_broken(&self) -> bool {
        self.broken
    }

    /// Another number after each change.
    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn all(&self) -> &[Entry] {
        &self.all
    }

    pub fn never(&self) -> &[String] {
        &self.never
    }

    /// So many more can be saved.
    pub fn room(&self) -> usize {
        MAX_ENTRIES.saturating_sub(self.all.len())
    }

    /// The logins of exactly this origin, the latest first.
    pub fn of<'a>(&'a self, origin: &'a str) -> impl Iterator<Item = &'a Entry> + 'a {
        self.all.iter().rev().filter(move |e| e.origin == origin)
    }

    /// The one that a login would be saved in place of. After each change it is another.
    pub fn at(&self, origin: &str, name: &str) -> Option<u64> {
        self.of(origin).find(|e| e.name == name).map(|e| e.id)
    }

    /// Whether the user may be asked about this origin.
    pub fn asks(&self, origin: &str) -> bool {
        self.usable && !self.broken && allowed(origin) && !self.never.iter().any(|n| n == origin)
    }

    /// Opens one password, for this origin only.
    pub fn open(&self, profile: &Profile, id: u64, origin: &str) -> Option<(String, Secret)> {
        let e = self.all.iter().find(|e| e.id == id && e.origin == origin)?;
        let clear = profile.open_secret(&about(&e.origin, &e.name), &e.sealed)?;
        Some((e.name.clone(), Secret::new(std::str::from_utf8(&clear).ok()?)))
    }

    /// What there is already.
    pub fn compare(&self, profile: &Profile, origin: &str, name: &str, password: &Secret) -> Known {
        let same = |e: &Entry| self.open(profile, e.id, origin).is_some_and(|(_, p)| p == *password);
        if name.is_empty() {
            if self.of(origin).any(same) {
                return Known::Same;
            }
            // Saving it would replace the one that has no name either.
            if self.of(origin).any(|e| e.name.is_empty()) {
                return Known::Changed(String::new());
            }
            // The name was on the page before, as many sites do it. Whose password that would
            // replace is in the question.
            let mut of = self.of(origin);
            return match (of.next(), of.next()) {
                (None, _) => Known::New,
                (Some(only), None) => Known::Changed(only.name.clone()),
                _ => Known::New,
            };
        }
        match self.of(origin).find(|e| e.name == name) {
            Some(e) if same(e) => Known::Same,
            Some(_) => Known::Changed(name.to_owned()),
            None => Known::New,
        }
    }

    /// Saves a login in place of the one with the same name. Returns false if that cannot
    /// be; then all is as before.
    pub fn save(&mut self, profile: &Profile, origin: &str, name: &str, password: &Secret) -> bool {
        let fits = name.len() <= MAX_NAME && (1..=MAX_PASSWORD).contains(&password.expose().len());
        if !fits || !allowed(origin) {
            return false;
        }
        let Some(sealed) = profile.seal_secret(&about(origin, name), password.expose().as_bytes()) else { return false };
        self.change(profile, |p| {
            p.all.retain(|e| e.origin != origin || e.name != name);
            // Nothing that the user has saved goes for something else.
            let room = p.all.len() < MAX_ENTRIES;
            if room {
                p.put(origin.to_owned(), name.to_owned(), sealed);
            }
            room
        })
    }

    /// Saves a login that the user has written down himself, in place of the one with this
    /// number if there is one. It never takes the place of any other: false, as in
    /// [`save`](Self::save).
    pub fn replace(&mut self, profile: &Profile, id: Option<u64>, origin: &str, name: &str, password: &Secret) -> bool {
        let fits = name.len() <= MAX_NAME && (1..=MAX_PASSWORD).contains(&password.expose().len());
        if !fits || !allowed(origin) || self.at(origin, name).is_some_and(|other| Some(other) != id) {
            return false;
        }
        let Some(sealed) = profile.seal_secret(&about(origin, name), password.expose().as_bytes()) else { return false };
        self.change(profile, |p| {
            let before = p.all.len();
            p.all.retain(|e| Some(e.id) != id);
            let found = id.is_none() || p.all.len() < before;
            let room = found && p.all.len() < MAX_ENTRIES;
            if room {
                p.put(origin.to_owned(), name.to_owned(), sealed);
            }
            room
        })
    }

    /// Saves many at once. One that is there already only gets another password if
    /// `replaces`. Returns how many are saved now, and how many had no room; `None` if
    /// nothing was written.
    pub fn save_all(&mut self, profile: &Profile, logins: &[Login], replaces: bool) -> Option<(usize, usize)> {
        let (mut saved, mut left) = (0, 0);
        let done = self.change(profile, |p| {
            for l in logins {
                let fits = l.name.len() <= MAX_NAME && (1..=MAX_PASSWORD).contains(&l.password.expose().len());
                let old = p.at(&l.origin, &l.name);
                if !fits || !allowed(&l.origin) || old.is_some() && !replaces {
                    continue;
                }
                if old.is_none() && p.all.len() >= MAX_ENTRIES {
                    left += 1;
                    continue;
                }
                // Without this one the others are not saved either.
                let Some(sealed) = profile.seal_secret(&about(&l.origin, &l.name), l.password.expose().as_bytes()) else { return false };
                p.all.retain(|e| Some(e.id) != old);
                p.put(l.origin.clone(), l.name.clone(), sealed);
                saved += 1;
            }
            true
        });
        done.then_some((saved, left))
    }

    /// The user does not want to be asked about a site any more.
    pub fn never_ask(&mut self, profile: &Profile, origin: &str) -> bool {
        allowed(origin)
            && self.change(profile, |p| {
                p.never.retain(|n| n != origin);
                if p.never.len() >= MAX_NEVER {
                    p.never.remove(0);
                }
                p.never.push(origin.to_owned());
                true
            })
    }

    /// The user wants to be asked again.
    pub fn ask_again(&mut self, profile: &Profile, origin: &str) -> bool {
        self.change(profile, |p| {
            let before = p.never.len();
            p.never.retain(|n| n != origin);
            p.never.len() < before
        })
    }

    pub fn remove(&mut self, profile: &Profile, id: u64) -> bool {
        self.change(profile, |p| {
            let before = p.all.len();
            p.all.retain(|e| e.id != id);
            p.all.len() < before
        })
    }

    /// Deletes everything, also what cannot be read. Returns false if it is still there.
    pub fn clear(&mut self, profile: &Profile) -> bool {
        let done = !self.usable || profile.remove_secrets(FILE).is_ok();
        if done {
            self.all.clear();
            self.never.clear();
            self.broken = false;
            self.version += 1;
        }
        done
    }

    /// Changes something, in the profile too or not at all.
    fn change(&mut self, profile: &Profile, f: impl FnOnce(&mut Passwords) -> bool) -> bool {
        if !self.usable || self.broken {
            return false;
        }
        let before = (self.all.clone(), self.never.clone());
        if f(self) && profile.write_secrets(FILE, &self.to_bytes()).is_ok() {
            self.version += 1;
            return true;
        }
        (self.all, self.never) = before;
        false
    }

    fn put(&mut self, origin: String, name: String, sealed: Vec<u8>) {
        self.last += 1;
        self.all.push(Entry { id: self.last, origin, name, sealed });
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = format!("{HEAD}\n");
        for e in &self.all {
            out.push_str(&format!("login {} {} {}\n", e.origin, to_hex(e.name.as_bytes()), to_hex(&e.sealed)));
        }
        for n in &self.never {
            out.push_str(&format!("never {n}\n"));
        }
        out.into_bytes()
    }

    /// `None` if anything is not as it should be: writing the rest would lose it.
    fn parse(&mut self, bytes: &[u8]) -> Option<()> {
        let mut lines = std::str::from_utf8(bytes).ok()?.lines();
        if lines.next() != Some(HEAD) {
            return None;
        }
        for line in lines {
            let mut words = line.split(' ');
            let (kind, origin) = (words.next()?, words.next().filter(|o| allowed(o))?);
            match kind {
                "login" => {
                    let name = String::from_utf8(from_hex(words.next()?)?).ok()?;
                    let sealed = from_hex(words.next()?)?;
                    self.put(origin.to_owned(), name, sealed);
                }
                "never" => self.never.push(origin.to_owned()),
                _ => return None,
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use lean_net::ProfileOptions;

    use super::*;

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("leanium-passwords-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn open(dir: &std::path::Path) -> Profile {
        Profile::open_with_key(dir, ProfileOptions::default(), [5; 32]).expect("a profile")
    }

    #[test]
    fn only_origins_that_nobody_can_change() {
        for good in ["https://a.test", "https://a.test:8443", "http://localhost", "http://localhost:81", "http://127.0.0.1:8080", "http://[::1]:1"] {
            assert!(allowed(good), "{good}");
        }
        for bad in ["http://a.test", "http://localhost.a.test", "http://x.localhost", "http://127.0.0.2", "null", "", "file://", "data:x", "ftp://a.test", "https://a.test b"] {
            assert!(!allowed(bad), "{bad}");
        }
    }

    #[test]
    fn they_come_back_for_their_origin_only() {
        let dir = folder("back");
        let one = Secret::new("made up 1");
        {
            let profile = open(&dir);
            let mut p = Passwords::load(&profile);
            assert!(p.is_usable() && !p.is_broken());
            assert!(p.save(&profile, "https://a.test", "me", &one));
            assert!(p.save(&profile, "https://a.test", "a b\n\u{e4}", &Secret::new("made up 2")));
            assert!(p.never_ask(&profile, "https://b.test"));
            assert!(!p.save(&profile, "http://a.test", "me", &one));
        }
        let profile = open(&dir);
        let mut p = Passwords::load(&profile);
        assert_eq!(p.of("https://a.test").map(|e| e.name.as_str()).collect::<Vec<_>>(), ["a b\n\u{e4}", "me"]);
        for other in ["https://www.a.test", "https://a.test:444", "http://a.test"] {
            assert_eq!(p.of(other).count(), 0);
        }
        let id = p.all()[0].id;
        assert_eq!((p.at("https://a.test", "me"), p.at("https://a.test", "you"), p.at("https://b.test", "me")), (Some(id), None, None));
        assert!(p.open(&profile, id, "https://a.test").is_some_and(|(n, s)| n == "me" && s == one));
        assert!(p.open(&profile, id, "https://www.a.test").is_none());
        assert!(!p.asks("https://b.test") && p.asks("https://a.test"));
        assert_eq!(p.compare(&profile, "https://a.test", "me", &one), Known::Same);
        assert_eq!(p.compare(&profile, "https://a.test", "me", &Secret::new("x")), Known::Changed("me".into()));
        assert_eq!(p.compare(&profile, "https://a.test", "you", &one), Known::New);
        assert_eq!(p.compare(&profile, "https://a.test", "", &one), Known::Same);
        // One that is put in the place of another is none.
        let other = p.all[1].sealed.clone();
        p.all[0].sealed = other;
        assert!(p.open(&profile, id, "https://a.test").is_none());
        assert!(p.remove(&profile, id) && p.all().len() == 1);
        assert!(p.clear(&profile) && Passwords::load(&profile).all().is_empty());
        drop(profile);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_login_without_a_name_replaces_none_in_silence() {
        let dir = folder("nameless");
        let profile = open(&dir);
        let mut p = Passwords::load(&profile);
        let [one, two, three] = ["made up 1", "made up 2", "made up 3"].map(Secret::new);
        let at = "https://a.test";
        assert_eq!(p.compare(&profile, at, "", &one), Known::New);
        assert!(p.save(&profile, at, "me", &one));
        assert_eq!(p.compare(&profile, at, "", &two), Known::Changed("me".into()));
        let before = p.at(at, "me");
        assert!(before.is_some() && p.save(&profile, at, "me", &one) && p.at(at, "me") > before);
        // With several names nobody knows which: it is one of its own.
        assert!(p.save(&profile, at, "you", &one));
        assert_eq!(p.compare(&profile, at, "", &two), Known::New);
        assert!(p.save(&profile, at, "", &two));
        assert_eq!(p.compare(&profile, at, "", &three), Known::Changed(String::new()));
        assert_eq!(p.compare(&profile, at, "", &one), Known::Same);
        // Also if it is the only one.
        assert!(p.clear(&profile) && p.save(&profile, at, "", &two));
        assert_eq!(p.compare(&profile, at, "", &three), Known::Changed(String::new()));
        assert_eq!(p.compare(&profile, at, "me", &three), Known::New);
        drop(profile);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_file_is_left_alone() {
        let dir = folder("damaged");
        let profile = open(&dir);
        let mut p = Passwords::load(&profile);
        assert!(p.save(&profile, "https://a.test", "me", &Secret::new("made up")));
        let path = dir.join("secret-passwords");
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[40] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        let mut p = Passwords::load(&profile);
        assert!(p.is_broken() && !p.asks("https://a.test"));
        assert!(!p.save(&profile, "https://a.test", "me", &Secret::new("made up")));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(p.clear(&profile) && !path.exists() && p.asks("https://a.test"));
        drop(profile);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn private_windows_keep_none() {
        let profile = Profile::ephemeral();
        let mut p = Passwords::load(&profile);
        assert!(!p.is_usable() && !p.asks("https://a.test"));
        assert!(!p.save(&profile, "https://a.test", "me", &Secret::new("made up")));
    }

    #[test]
    fn what_the_user_writes_replaces_only_what_he_means() {
        let dir = folder("replace");
        let profile = open(&dir);
        let mut p = Passwords::load(&profile);
        let (at, one, two) = ("https://a.test", Secret::new("made up 1"), Secret::new("made up 2"));
        assert!(p.replace(&profile, None, at, "me", &one) && p.replace(&profile, None, at, "you", &two));
        let before = p.version();
        assert!(!p.replace(&profile, None, at, "me", &two), "there is one");
        let (me, you) = (p.at(at, "me").unwrap(), p.at(at, "you").unwrap());
        assert!(!p.replace(&profile, Some(me), at, "you", &one), "that is another one");
        assert!(!p.replace(&profile, Some(999), at, "new", &one), "it is gone");
        assert!(!p.replace(&profile, Some(me), "http://a.test", "me", &one) && !p.replace(&profile, Some(me), at, "me", &Secret::new("")));
        assert!(p.version() == before && p.all().len() == 2);
        assert!(p.replace(&profile, Some(me), "https://b.test", "me", &two) && p.version() != before);
        assert!(p.at(at, "me").is_none() && p.at(at, "you") == Some(you));
        let id = p.at("https://b.test", "me").unwrap();
        assert!(p.open(&profile, id, "https://b.test").is_some_and(|(_, s)| s == two));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
