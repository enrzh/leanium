//! Optional authenticated encryption of the profile's files (`Profile::open_with_key`).
//!
//! ChaCha20-Poly1305 with a fresh random 96-bit nonce per file write. The file name's role (for
//! example `cookies`, `hsts`, `cache-entry`) is bound in as associated data, so a file cannot be
//! swapped for another kind. A sealed file is `b"LNS1" | nonce | ciphertext | tag`.
//!
//! The key is the caller's: nothing is read from or written to a keychain. A wrong key, a
//! plaintext file or a damaged file all fail to open and are treated like any other damaged file
//! (empty state; the file is replaced on the next write).

use chacha20poly1305::aead::{Aead, KeyInit, OsRng, Payload};
use chacha20poly1305::{AeadCore, ChaCha20Poly1305, Key, Nonce};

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
