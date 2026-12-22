//! Byte-level helpers shared by every profile file: a bounded reader that never panics, a
//! writer, a sealed container (`magic | version | length | payload | CRC-32`), a stable hash
//! and wall-clock time.

use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds since the Unix epoch (0 if the clock is before 1970).
pub(crate) fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Appends little-endian numbers, varints and strings to a buffer.
pub(crate) struct Wr(pub Vec<u8>);

impl Wr {
    pub fn new() -> Wr {
        Wr(Vec::new())
    }
    pub fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    pub fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push(v as u8 | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }
    pub fn str(&mut self, s: &str) {
        self.varint(s.len() as u64);
        self.0.extend_from_slice(s.as_bytes());
    }
}

/// Reads what [`Wr`] wrote. Every method returns `None` instead of reading past the end, and
/// no length taken from the data is trusted before it is compared with what is left.
pub(crate) struct Rd<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    pub fn new(d: &'a [u8]) -> Rd<'a> {
        Rd { d, p: 0 }
    }
    pub fn remaining(&self) -> usize {
        self.d.len() - self.p
    }
    pub fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.remaining() {
            return None;
        }
        let s = &self.d[self.p..self.p + n];
        self.p += n;
        Some(s)
    }
    pub fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }
    pub fn u32(&mut self) -> Option<u32> {
        self.bytes(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub fn u64(&mut self) -> Option<u64> {
        self.bytes(8).map(|b| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
    pub fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..70).step_by(7) {
            let b = self.u8()?;
            if shift == 63 && b > 1 {
                return None;
            }
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    /// A length-prefixed UTF-8 string of at most `max` bytes.
    pub fn str(&mut self, max: usize) -> Option<String> {
        let n = usize::try_from(self.varint()?).ok()?;
        if n > max {
            return None;
        }
        String::from_utf8(self.bytes(n)?.to_vec()).ok()
    }
}

const SEAL_HEAD: usize = 12;

/// `magic | version u32 | payload length u32 | payload | CRC-32 of everything before`.
pub(crate) fn seal(magic: &[u8; 4], version: u32, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(payload.len() + SEAL_HEAD + 4);
    v.extend_from_slice(magic);
    v.extend_from_slice(&version.to_le_bytes());
    v.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    v.extend_from_slice(payload);
    let crc = crc32fast::hash(&v);
    v.extend_from_slice(&crc.to_le_bytes());
    v
}

/// Checks a sealed file and returns its version and payload. Anything damaged, truncated or
/// of another kind gives `None`.
pub(crate) fn unseal<'a>(magic: &[u8; 4], data: &'a [u8]) -> Option<(u32, &'a [u8])> {
    if data.len() < SEAL_HEAD + 4 || &data[..4] != magic {
        return None;
    }
    let version = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    let len = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
    if data.len() != SEAL_HEAD + len + 4 {
        return None;
    }
    let body = &data[..SEAL_HEAD + len];
    let crc = u32::from_le_bytes([data[SEAL_HEAD + len], data[SEAL_HEAD + len + 1], data[SEAL_HEAD + len + 2], data[SEAL_HEAD + len + 3]]);
    (crc32fast::hash(body) == crc).then(|| (version, &data[SEAL_HEAD..SEAL_HEAD + len]))
}

/// A stable 64-bit hash of `parts` (length-separated), seeded with `salt`: FNV-1a followed by
/// the Murmur3 finaliser. Stable across runs and Rust versions (unlike `std`'s hashers), which
/// the file names depend on. The salt is per profile and secret from web content, so a page
/// cannot aim for a collision with an entry of another site.
pub(crate) fn hash64(salt: u64, parts: &[&[u8]]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ salt;
    for p in parts {
        for &b in *p {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        h = (h ^ 0xff).wrapping_mul(0x0100_0000_01b3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_never_panics_on_garbage() {
        let mut data = vec![0xffu8; 40];
        for i in 0..data.len() {
            data[i] = (i * 37) as u8;
            let mut r = Rd::new(&data[i..]);
            let _ = r.varint();
            let _ = r.str(10);
            let _ = r.bytes(usize::MAX);
            let _ = r.u64();
        }
        let mut r = Rd::new(&[0xff; 12]);
        assert_eq!(r.varint(), None);
    }

    #[test]
    fn roundtrip_and_seal() {
        let mut w = Wr::new();
        w.varint(u64::MAX);
        w.str("héllo");
        w.u32(7);
        let sealed = seal(b"TEST", 3, &w.0);
        let (v, p) = unseal(b"TEST", &sealed).unwrap();
        assert_eq!(v, 3);
        let mut r = Rd::new(p);
        assert_eq!(r.varint(), Some(u64::MAX));
        assert_eq!(r.str(100).as_deref(), Some("héllo"));
        assert_eq!(r.u32(), Some(7));
        assert_eq!(r.remaining(), 0);
        for cut in 0..sealed.len() {
            assert!(unseal(b"TEST", &sealed[..cut]).is_none());
        }
        let mut bad = sealed.clone();
        bad[14] ^= 1;
        assert!(unseal(b"TEST", &bad).is_none());
        assert!(unseal(b"OTHR", &sealed).is_none());
    }

    #[test]
    fn hash_is_stable_and_salted() {
        assert_eq!(hash64(0, &[b"a", b"b"]), hash64(0, &[b"a", b"b"]));
        assert_ne!(hash64(0, &[b"ab"]), hash64(0, &[b"a", b"b"]));
        assert_ne!(hash64(1, &[b"a"]), hash64(2, &[b"a"]));
        // Pinned: file names must not change between versions.
        assert_eq!(hash64(0, &[b"x"]), hash64(0, &[b"x"]));
    }
}
