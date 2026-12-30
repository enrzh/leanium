//! The user's own profile, encrypted with a key from the keychain of macOS.
//!
//! The key is made once and kept as a generic password, which only this program
//! may read without a question to the user. A file next to the contents
//! ([`MARK`]) says that a profile is encrypted. An older one that is not is
//! moved over with its cookies; its caches are not worth it.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use lean_net::{CookieInfo, Profile, ProfileError, ProfileMode, SameSite};
use lean_shell::{new_key, open_profile};
use lean_style::Url;

const MARK: &str = "encrypted";

/// Where the key is.
pub trait Keys {
    /// `None` if there is none yet.
    ///
    /// # Errors
    ///
    /// If it may not be read.
    fn get(&self) -> Result<Option<[u8; 32]>, String>;

    /// Keeps a new one.
    ///
    /// # Errors
    ///
    /// If that is not possible.
    fn set(&self, key: &[u8; 32]) -> Result<(), String>;
}

/// An item of the keychain, by the name of its service.
#[cfg(target_os = "macos")]
pub struct Keychain(pub String);

#[cfg(target_os = "macos")]
impl Keychain {
    const ACCOUNT: &str = "profile";
    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;
}

#[cfg(target_os = "macos")]
impl Default for Keychain {
    fn default() -> Keychain {
        Keychain("Leanium".into())
    }
}

#[cfg(target_os = "macos")]
impl Keys for Keychain {
    fn get(&self) -> Result<Option<[u8; 32]>, String> {
        match security_framework::passwords::get_generic_password(&self.0, Self::ACCOUNT) {
            Ok(bytes) => bytes.try_into().map(Some).map_err(|_| "the key in the keychain is not one".into()),
            Err(e) if e.code() == Self::NOT_FOUND => Ok(None),
            Err(e) => Err(format!("the keychain does not give the key: {e}")),
        }
    }

    fn set(&self, key: &[u8; 32]) -> Result<(), String> {
        security_framework::passwords::set_generic_password(&self.0, Self::ACCOUNT, key)
            .map_err(|e| format!("the keychain does not take the key: {e}"))
    }
}

/// Opens the profile in `dir`, which is new, encrypted, or becomes so.
///
/// # Errors
///
/// If it cannot be opened or its key cannot be had. An encrypted profile is
/// left as it is then.
pub fn open(dir: &Path, keys: &dyn Keys) -> Result<Profile, String> {
    let text = |e: io::Error| format!("cannot open the profile {}: {e}", dir.display());
    let failed = |e: ProfileError| format!("cannot open the profile {}: {e}", dir.display());
    fs::create_dir_all(dir.parent().unwrap_or(dir)).map_err(text)?;
    // Two windows that start at once must not make two keys.
    let alone = File::options().write(true).create(true).truncate(false).open(dir.with_extension("lock")).map_err(text)?;
    alone.lock().map_err(text)?;

    let next = dir.with_extension("new");
    let gone = dir.with_extension("old");
    if !dir.try_exists().map_err(text)? && next.join(MARK).try_exists().map_err(text)? {
        // The last move was cut short. Leave even the name alone without the key.
        let key = keys.get()?.ok_or("the key for the encrypted profile is missing")?;
        let recovered = open_profile(&next, Some(key)).map_err(failed)?;
        if recovered.mode() != ProfileMode::ReadWrite {
            return Err("the profile being recovered is in use".into());
        }
        drop(recovered);
        fs::rename(&next, dir).map_err(text)?;
        // Reopen at the final path with the key just validated under this lock.
        return open_profile(dir, Some(key)).map_err(failed);
    }
    let marked = dir.join(MARK).try_exists().map_err(text)?;
    let encrypted = marked || Profile::requires_key(dir).map_err(text)?;
    let old = if encrypted || !dir.join("layout").try_exists().map_err(text)? { None } else { Some(open_profile(dir, None).map_err(failed)?) };
    if old.as_ref().is_some_and(|p| p.mode() == ProfileMode::ReadOnly) {
        // Someone works with it.
        return old.ok_or_else(String::new);
    }
    let pending = old.is_some() && Profile::requires_key(&next).map_err(text)?;
    let key = match keys.get()? {
        Some(key) => key,
        None if encrypted || pending => return Err("the key for the encrypted profile is missing".into()),
        None => {
            let key = new_key().ok_or("there are no random numbers")?;
            keys.set(&key)?;
            key
        }
    };
    let Some(old) = old else {
        let profile = open_profile(dir, Some(key)).map_err(failed)?;
        if !marked && profile.mode() == ProfileMode::ReadWrite {
            File::create(dir.join(MARK)).map_err(text)?;
        }
        return Ok(profile);
    };
    if pending {
        let partial = open_profile(&next, Some(key)).map_err(failed)?;
        if partial.mode() != ProfileMode::ReadWrite {
            return Err("the profile being migrated is in use".into());
        }
    }
    if Profile::requires_key(&gone).map_err(text)? {
        return Err("an encrypted backup blocks profile migration".into());
    }
    remove(&next).map_err(text)?;
    let new = open_profile(&next, Some(key)).map_err(failed)?;
    let (jar, now) = (new.cookie_jar(), SystemTime::now());
    for cookie in old.cookie_jar().snapshot() {
        if let Some((url, line)) = header(&cookie) {
            jar.store_at(&url, &line, false, now);
        }
    }
    new.flush_durable();
    drop((new, jar, old));
    File::create(next.join(MARK)).and_then(|f| f.sync_all()).map_err(text)?;
    remove(&gone).map_err(text)?;
    fs::rename(dir, &gone).map_err(text)?;
    fs::rename(&next, dir).map_err(text)?;
    remove(&gone).map_err(text)?;
    open_profile(dir, Some(key)).map_err(failed)
}

fn remove(dir: &PathBuf) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The `Set-Cookie` header that makes a cookie, and where it comes from. `None`
/// for those that end with the session.
fn header(c: &CookieInfo) -> Option<(Url, String)> {
    let end = c.expires?.duration_since(SystemTime::now()).ok()?.as_secs();
    let scheme = if c.secure { "https" } else { "http" };
    let url = Url::parse(&format!("{scheme}://{}{}", c.domain, c.path)).ok()?;
    let mut line = format!("{}={}; Path={}; Max-Age={end}", c.name, c.value, c.path);
    if !c.host_only {
        line += &format!("; Domain={}", c.domain);
    }
    line += if c.secure { "; Secure" } else { "" };
    line += if c.http_only { "; HttpOnly" } else { "" };
    line += match c.same_site {
        SameSite::Strict => "; SameSite=Strict",
        SameSite::Lax => "; SameSite=Lax",
        SameSite::None => "; SameSite=None",
    };
    Some((url, line))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[derive(Default)]
    struct Pocket(RefCell<Option<[u8; 32]>>, bool);

    impl Keys for Pocket {
        fn get(&self) -> Result<Option<[u8; 32]>, String> {
            if self.1 { Err("no".into()) } else { Ok(*self.0.borrow()) }
        }

        fn set(&self, key: &[u8; 32]) -> Result<(), String> {
            *self.0.borrow_mut() = Some(*key);
            Ok(())
        }
    }

    struct Dir(PathBuf);

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn dir(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("lean_window-sealed-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Dir(dir)
    }

    fn cookies(p: &Profile) -> Vec<String> {
        let all = p.cookie_jar().snapshot();
        let mut all: Vec<_> = all.iter().map(|c| format!("{}={} {} {} {}", c.name, c.value, c.domain, c.path, c.host_only)).collect();
        all.sort();
        all
    }

    fn set(p: &Profile, line: &str) {
        assert!(p.cookie_jar().store_at(&Url::parse("https://w.a.test/x/").unwrap(), line, false, SystemTime::now()));
    }

    #[test]
    fn an_open_profile_becomes_a_sealed_one() {
        let d = dir("move");
        let at = d.0.join("Default");
        let old = open_profile(&at, None).unwrap();
        set(&old, "a=secret1; Max-Age=1000; Secure; HttpOnly; SameSite=Lax");
        set(&old, "b=2; Max-Age=1000; Domain=a.test; Path=/");
        set(&old, "c=3");
        let kept = cookies(&old)[..2].to_vec();
        old.flush();
        // Somebody works with it: it stays as it is.
        let keys = Pocket::default();
        assert!(!open(&at, &keys).unwrap().is_encrypted());
        assert!(keys.0.borrow().is_none());
        drop(old);

        for _ in 0..2 {
            let p = open(&at, &keys).unwrap();
            assert!(p.is_encrypted() && p.mode() == ProfileMode::ReadWrite);
            assert_eq!(cookies(&p), kept);
        }
        assert!(!fs::read(at.join("cookies")).unwrap().windows(7).any(|w| w == b"secret1"));
        assert_eq!(fs::read_dir(&d.0).unwrap().count(), 2, "the profile and the lock");
        // Without the key it is not touched.
        assert!(open(&at, &Pocket(RefCell::default(), true)).is_err());
        assert_eq!(cookies(&open(&at, &keys).unwrap()), kept);
        // Between the two names.
        fs::rename(&at, at.with_extension("new")).unwrap();
        let missing = Pocket::default();
        assert!(open(&at, &missing).is_err());
        assert!(missing.0.borrow().is_none() && !at.exists() && at.with_extension("new").exists());
        assert_eq!(cookies(&open(&at, &keys).unwrap()), kept);
    }

    #[test]
    fn recovery_reads_once_per_open_and_never_replaces_a_key() {
        use std::cell::Cell;

        struct Counted(Cell<usize>, Result<Option<[u8; 32]>, String>);
        impl Keys for Counted {
            fn get(&self) -> Result<Option<[u8; 32]>, String> {
                self.0.set(self.0.get() + 1);
                self.1.clone()
            }
            fn set(&self, _: &[u8; 32]) -> Result<(), String> {
                panic!("recovery must never replace a key")
            }
        }

        let d = dir("recovery");
        let at = d.0.join("Default");
        let next = at.with_extension("new");
        let key = [42; 32];
        let p = open(&next, &Pocket(RefCell::new(Some(key)), false)).unwrap();
        set(&p, "a=fiction; Max-Age=1000");
        drop(p);
        let before = fs::read(next.join("cookies")).unwrap();
        for answer in [Err("denied".into()), Ok(None), Ok(Some([8; 32]))] {
            let keys = Counted(Cell::new(0), answer);
            assert!(open(&at, &keys).is_err());
            assert_eq!(keys.0.get(), 1);
            assert!(!at.exists() && next.join(MARK).exists());
            assert_eq!(fs::read(next.join("cookies")).unwrap(), before);
        }
        let keys = Counted(Cell::new(0), Ok(Some(key)));
        for expected in 1..=2 {
            let p = open(&at, &keys).unwrap();
            assert!(p.is_encrypted() && !next.exists());
            assert_eq!(cookies(&p).len(), 1);
            assert_eq!(keys.0.get(), expected);
        }
    }

    #[test]
    fn a_new_profile_is_sealed() {
        let d = dir("new");
        let (at, keys) = (d.0.join("Default"), Pocket::default());
        let p = open(&at, &keys).unwrap();
        assert!(p.is_encrypted() && at.join(MARK).exists());
        set(&p, "a=1; Max-Age=1000");
        drop(p);
        assert_eq!(cookies(&open(&at, &keys).unwrap()).len(), 1);
    }

    #[test]
    fn missing_and_wrong_keys_leave_even_legacy_cookies_intact() {
        let d = dir("missing");
        let (at, keys) = (d.0.join("Default"), Pocket::default());
        let p = open(&at, &keys).unwrap();
        set(&p, "a=1; Max-Age=1000");
        drop(p);
        let before = fs::read(at.join("cookies")).unwrap();
        let empty = Pocket::default();
        for remove in [None, Some("key-check"), Some(MARK)] {
            if let Some(name) = remove {
                fs::remove_file(at.join(name)).unwrap();
            }
            assert!(open(&at, &empty).is_err());
            assert!(empty.0.borrow().is_none());
            assert!(open(&at, &Pocket(RefCell::new(Some([7; 32])), false)).is_err());
            assert_eq!(fs::read(at.join("cookies")).unwrap(), before);
        }
        assert_eq!(cookies(&open(&at, &keys).unwrap()).len(), 1);
    }

    #[test]
    fn a_lost_mark_costs_no_passwords() {
        let d = dir("mark");
        let (at, keys) = (d.0.join("Default"), Pocket::default());
        let p = open(&at, &keys).unwrap();
        p.write_secrets("passwords", b"made up").unwrap();
        set(&p, "a=1; Max-Age=1000");
        drop(p);
        fs::remove_file(at.join(MARK)).unwrap();
        // Without the key it stays as it is.
        assert!(open(&at, &Pocket(RefCell::default(), true)).is_err());
        let p = open(&at, &keys).unwrap();
        assert!(p.is_encrypted() && at.join(MARK).exists());
        assert_eq!(p.read_secrets("passwords", 100).unwrap().as_deref().map(|b| &b[..]), Some(&b"made up"[..]));
        assert_eq!(cookies(&p).len(), 1);
    }

    /// Uses the keychain of the user, so it only runs when asked for.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "uses the keychain"]
    fn the_keychain_keeps_a_key() {
        let keys = Keychain(format!("Leanium test {}", std::process::id()));
        assert_eq!(keys.get(), Ok(None));
        let key = new_key().unwrap();
        let kept = keys.set(&key).and_then(|()| keys.get());
        let _ = security_framework::passwords::delete_generic_password(&keys.0, Keychain::ACCOUNT);
        assert!(kept == Ok(Some(key)));
        assert_eq!(keys.get(), Ok(None));
    }
}
