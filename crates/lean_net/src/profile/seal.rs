//! Optional authenticated encryption of the profile's files (`Profile::open_with_key`).
//!
//! ChaCha20-Poly1305 with a fresh random 96-bit nonce per file write. The file name's role (for
//! example `cookies`, `hsts`, `cache-entry`) is bound in as associated data, so a file cannot be
//! swapped for another kind. A sealed file is `b"LNS1" | nonce | ciphertext | tag`.
//!
//! The key is the caller's. Verify it before any repair or write, including cache recovery.

use std::fs;
use std::io::{self, Read};
use std::path::Path;

use super::{fsutil, Profile, COOKIES_FILE, HSTS_FILE, PROTOS_FILE, SMALL_FILE_MAX};
use chacha20poly1305::aead::{Aead, AeadInPlace, KeyInit, OsRng, Payload};
use chacha20poly1305::{AeadCore, ChaCha20Poly1305, Key, Nonce, Tag};
use lean_mem::PageVec;

const MAGIC: &[u8; 4] = b"LNS1";
/// Bytes a sealed file is longer than its plaintext.
pub(crate) const OVERHEAD: usize = 4 + 12 + 16;

pub(crate) struct Seal(ChaCha20Poly1305);

impl Seal {
    pub(crate) fn new(key: &[u8; 32]) -> Seal {
        Seal(ChaCha20Poly1305::new(Key::from_slice(key)))
    }

    pub(crate) fn seal(&self, role: &str, plain: &[u8]) -> Vec<u8> {
        let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
        let ct = self.0.encrypt(&nonce, Payload { msg: plain, aad: role.as_bytes() }).unwrap_or_default();
        let mut out = Vec::with_capacity(OVERHEAD + plain.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        out
    }

    pub(crate) fn open(&self, role: &str, data: &[u8]) -> Option<Vec<u8>> {
        if data.len() < OVERHEAD || &data[..4] != MAGIC {
            return None;
        }
        let nonce = Nonce::from_slice(&data[4..16]);
        self.0.decrypt(nonce, Payload { msg: &data[16..], aad: role.as_bytes() }).ok()
    }

    /// [`seal`](Self::seal) for large contents: one buffer that owns its pages.
    pub(crate) fn seal_pages(&self, role: &str, plain: &[u8]) -> PageVec<u8> {
        let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
        let mut out = PageVec::with_capacity(OVERHEAD + plain.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(plain);
        match self.0.encrypt_in_place_detached(&nonce, role.as_bytes(), &mut out[16..]) {
            Ok(tag) => out.extend_from_slice(&tag),
            // Only for contents of 256 GB; such a file does not open.
            Err(_) => out.clear(),
        }
        out
    }

    /// [`open`](Self::open) within the same buffer.
    pub(crate) fn open_pages(&self, role: &str, mut data: PageVec<u8>) -> Option<PageVec<u8>> {
        if data.len() < OVERHEAD || &data[..4] != MAGIC {
            return None;
        }
        let (head, rest) = data.split_at_mut(16);
        let (text, tag) = rest.split_at_mut(rest.len() - 16);
        let (nonce, tag) = (Nonce::from_slice(&head[4..]), Tag::from_slice(tag));
        self.0.decrypt_in_place_detached(nonce, role.as_bytes(), text, tag).ok()?;
        let n = text.len();
        data.copy_within(16..16 + n, 0);
        data.truncate(n);
        Some(data)
    }
}

const CHECK: &str = "key-check";

// A legacy profile can contain files written before and after a lost key.
// Check each sealed record before trusting one key for the whole profile.
fn evidence(dir: &Path, mut check: impl FnMut(&str) -> io::Result<()>) -> io::Result<bool> {
    if dir.join(CHECK).try_exists()? {
        check(CHECK)?;
        return Ok(true);
    }
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        other => other?,
    };
    let mut found = false;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let record = name.starts_with("own-") || matches!(name.as_ref(), COOKIES_FILE | HSTS_FILE | PROTOS_FILE);
        if name == CHECK || name.starts_with("secret-") || (record && sealed(&entry.path())?) {
            check(&name)?;
            found = true;
        }
    }
    if !found && sealed(&dir.join("cache/index"))? {
        check("cache/index")?;
        found = true;
    }
    if !found && dir.join("encrypted").try_exists()? {
        return Err(io::Error::other("no file to verify the profile key"));
    }
    Ok(found)
}

fn sealed(path: &Path) -> io::Result<bool> {
    let file = match fs::File::open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        other => other?,
    };
    let mut head = Vec::new();
    file.take(4).read_to_end(&mut head)?;
    Ok(head.as_slice() == MAGIC)
}

impl Profile {
    /// Checks for encryption before choosing whether to migrate a plaintext profile.
    pub fn requires_key(dir: &Path) -> io::Result<bool> {
        evidence(dir, |_| Ok(()))
    }
}

pub(super) fn verify(dir: &Path, key: Option<&Seal>, secrets: Option<&Seal>) -> io::Result<bool> {
    let denied = || io::Error::new(io::ErrorKind::PermissionDenied, "missing or incorrect profile key");
    let mut checked = false;
    evidence(dir, |name| {
        let seal = if name.starts_with("secret-") { secrets } else { key }.ok_or_else(denied)?;
        let role = if name == "cache/index" { "index" } else { name.split('.').next().unwrap_or(name) };
        let limit = if name == CHECK { OVERHEAD as u64 } else { SMALL_FILE_MAX };
        let data = fsutil::read_capped(&dir.join(name), limit).ok_or_else(denied)?;
        seal.open(role, &data).ok_or_else(denied)?;
        checked |= name == CHECK;
        Ok(())
    })?;
    Ok(checked)
}

pub(super) fn remember(dir: &Path, key: &Seal) -> io::Result<()> {
    fsutil::atomic_write(&dir.join(CHECK), &key.seal(CHECK, b""), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_binding_and_tamper() {
        let s = Seal::new(&[7u8; 32]);
        let sealed = s.seal("cookies", b"hello");
        assert_eq!(sealed.len(), 5 + OVERHEAD);
        assert!(!sealed.windows(5).any(|w| w == b"hello"));
        assert_eq!(s.open("cookies", &sealed).unwrap(), b"hello");
        assert!(s.open("hsts", &sealed).is_none(), "bound to its role");
        assert!(Seal::new(&[8u8; 32]).open("cookies", &sealed).is_none(), "wrong key");
        for i in 0..sealed.len() {
            let mut bad = sealed.clone();
            bad[i] ^= 1;
            assert!(s.open("cookies", &bad).is_none(), "flip at {i}");
        }
        assert!(s.open("cookies", &sealed[..sealed.len() - 1]).is_none());
        assert_ne!(s.seal("cookies", b"hello"), sealed, "fresh nonce every time");
        // Both ways of doing it are the same format.
        let big: Vec<u8> = (0..100_000u32).map(|i| (i.wrapping_mul(i) >> 7) as u8).collect();
        let sealed = s.seal_pages("entry", &big);
        assert_eq!(s.open("entry", &sealed).unwrap(), big);
        assert_eq!(s.open_pages("entry", PageVec::from(&s.seal("entry", &big)[..])).unwrap()[..], big[..]);
        assert!(s.open_pages("hsts", sealed.clone()).is_none());
        let mut bad = sealed.clone();
        bad[50_000] ^= 1;
        assert!(s.open_pages("entry", bad).is_none());
        assert!(s.open_pages("entry", PageVec::from(&sealed[..OVERHEAD - 1])).is_none());
    }

    /// `cargo test --release -p lean_net --lib seal_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn seal_cost() {
        let s = Seal::new(&[1u8; 32]);
        for size in [512usize, 8 * 1024, 256 * 1024] {
            let data = vec![0x5au8; size];
            let n = (64 << 20) / size;
            let t = std::time::Instant::now();
            let mut sealed = Vec::new();
            for _ in 0..n {
                sealed = s.seal("entry", &data);
            }
            let enc = t.elapsed();
            let t = std::time::Instant::now();
            for _ in 0..n {
                assert!(s.open("entry", &sealed).is_some());
            }
            let dec = t.elapsed();
            println!("{size:>7} B: seal {:.2} us, open {:.2} us ({:.1} GB/s)", enc.as_secs_f64() * 1e6 / n as f64, dec.as_secs_f64() * 1e6 / n as f64, 64.0 / 1024.0 / dec.as_secs_f64());
        }
    }
}
