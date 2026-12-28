//! What a profile keeps under the key for passwords. The keys here are made up.

use std::path::PathBuf;

use lean_net::{Profile, ProfileOptions};

struct Tmp(PathBuf);

impl Tmp {
    fn new(name: &str) -> Tmp {
        let dir = std::env::temp_dir().join(format!("lean-net-secrets-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Tmp(dir)
    }

    fn open(&self, key: u8) -> Profile {
        Profile::open_with_key(&self.0, ProfileOptions::default(), [key; 32]).unwrap()
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn secrets_come_back_and_cannot_be_exchanged() {
    let t = Tmp::new("back");
    let one = {
        let p = t.open(1);
        assert!(p.keeps_secrets());
        assert_eq!(p.read_secrets("test", 100).unwrap(), None);
        p.write_secrets("test", b"a list").unwrap();
        p.seal_secret("a", b"made up").unwrap()
    };
    let raw = std::fs::read(t.0.join("secret-test")).unwrap();
    assert!(!raw.windows(6).any(|w| w == b"a list"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(t.0.join("secret-test")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let p = t.open(1);
    assert_eq!(p.read_secrets("test", 100).unwrap().as_deref(), Some(&b"a list"[..]));
    assert!(p.read_secrets("test", 2).is_err());
    assert_eq!(p.open_secret("a", &one).unwrap().as_slice(), b"made up");
    assert!(p.open_secret("b", &one).is_none());
    // One secret is no file.
    std::fs::write(t.0.join("secret-test"), &one).unwrap();
    assert!(p.read_secrets("test", 100).is_err());
    p.remove_secrets("test").unwrap();
    assert_eq!(p.read_secrets("test", 100).unwrap(), None);
    assert!(p.write_secrets("../x", b"").is_err());
    drop(p);
    assert!(Profile::open_with_key(&t.0, ProfileOptions::default(), [2; 32]).is_err());
    assert!(Tmp::new("other").open(2).open_secret("a", &one).is_none());
}

#[test]
fn restored_secrets_need_the_original_key_before_even_the_lock_is_recreated() {
    let t = Tmp::new("restored");
    t.open(1).write_secrets("test", b"saved").unwrap();
    for file in ["key-check", "lock", "layout"] {
        std::fs::remove_file(t.0.join(file)).unwrap();
    }
    let path = t.0.join("secret-test");
    let before = std::fs::read(&path).unwrap();
    assert!(Profile::open(&t.0).is_err());
    assert!(Profile::open_with_key(&t.0, ProfileOptions::default(), [2; 32]).is_err());
    assert!(!t.0.join("lock").exists() && !t.0.join("layout").exists());
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert_eq!(t.open(1).read_secrets("test", 100).unwrap().as_deref(), Some(&b"saved"[..]));
}

#[test]
fn no_single_key_can_adopt_a_mixed_legacy_profile() {
    let a = Tmp::new("mixed");
    let b = Tmp::new("source");
    a.open(1).write_own("settings", b"one").unwrap();
    b.open(2).write_secrets("test", b"two").unwrap();
    std::fs::copy(b.0.join("secret-test"), a.0.join("secret-test")).unwrap();
    std::fs::remove_file(a.0.join("key-check")).unwrap();
    for key in [1, 2] {
        assert!(Profile::open_with_key(&a.0, ProfileOptions::default(), [key; 32]).is_err());
    }
    assert!(!a.0.join("key-check").exists());
}

#[test]
fn profiles_without_a_key_keep_none() {
    let t = Tmp::new("none");
    for p in [Profile::ephemeral(), Profile::open(&t.0).unwrap()] {
        assert!(!p.keeps_secrets());
        assert!(p.seal_secret("a", b"made up").is_none() && p.write_secrets("test", b"x").is_err() && p.read_secrets("test", 9).is_err());
    }
    assert!(!t.0.join("secret-test").exists());
}
