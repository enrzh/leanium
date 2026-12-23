//! The two small persistent tables besides HSTS: cookies and the remembered protocol of
//! each origin. Both are sealed files (`bin::seal`): a damaged one reads as empty.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::bin::{seal, unix_now, unseal, Rd, Wr};
use crate::{CookieInfo, SameSite};

const COOKIE_MAGIC: &[u8; 4] = b"LNCK";
const PROTO_MAGIC: &[u8; 4] = b"LNPR";
/// Version 2 added the partition of each cookie; version 1 files are still read.
const COOKIE_VERSION: u32 = 2;
/// Version 2 added the HTTP/3 alternatives (`Alt-Svc`); version 1 files are still read.
const PROTO_VERSION: u32 = 2;
const MAX_FIELD: usize = 8 * 1024;

fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Encodes cookies with an expiry. Session cookies are skipped here as well, as a second
/// line of defence: they must never reach the disk.
pub(crate) fn encode_cookies(cookies: &[CookieInfo]) -> Vec<u8> {
    let live: Vec<&CookieInfo> = cookies.iter().filter(|c| c.expires.is_some()).collect();
    let mut w = Wr::new();
    w.varint(live.len() as u64);
    for c in live {
        w.str(&c.name);
        w.str(&c.value);
        w.str(&c.domain);
        w.str(&c.path);
        let ss = match c.same_site {
            SameSite::Strict => 0,
            SameSite::Lax => 1,
            SameSite::None => 2,
        };
        w.u8(u8::from(c.host_only) | u8::from(c.secure) << 1 | u8::from(c.http_only) << 2 | ss << 3);
        w.u64(c.expires.map_or(0, secs));
        // Empty: not partitioned.
        w.str(c.partition.as_deref().unwrap_or(""));
    }
    seal(COOKIE_MAGIC, COOKIE_VERSION, &w.0)
}

/// Decodes a cookie file; damaged or foreign data gives no cookies. At most `max` are read.
pub(crate) fn decode_cookies(data: &[u8], max: usize) -> Vec<CookieInfo> {
    let mut out = Vec::new();
    let Some((version @ 1..=COOKIE_VERSION, payload)) = unseal(COOKIE_MAGIC, data) else { return out };
    let mut r = Rd::new(payload);
    let Some(n) = r.varint() else { return out };
    for _ in 0..n.min(max as u64) {
        let (Some(name), Some(value), Some(domain), Some(path), Some(flags), Some(exp)) =
            (r.str(MAX_FIELD), r.str(MAX_FIELD), r.str(MAX_FIELD), r.str(MAX_FIELD), r.u8(), r.u64())
        else {
            break;
        };
        let partition = if version >= 2 {
            let Some(p) = r.str(MAX_FIELD) else { break };
            (!p.is_empty()).then_some(p)
        } else {
            None
        };
        let same_site = match flags >> 3 & 3 {
            0 => SameSite::Strict,
            1 => SameSite::Lax,
            _ => SameSite::None,
        };
        out.push(CookieInfo {
            name,
            value,
            domain,
            host_only: flags & 1 != 0,
            path,
            secure: flags & 2 != 0,
            http_only: flags & 4 != 0,
            same_site,
            // A valid checksum does not make the number sane: no cookie lives longer than 400 days.
            expires: Some(UNIX_EPOCH.checked_add(Duration::from_secs(exp.min(unix_now().saturating_add(400 * 86_400)))).unwrap_or(UNIX_EPOCH)),
            partition,
        });
    }
    out
}

/// What an origin is known to speak.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProtoKind {
    H1,
    H2,
}

/// Remembered protocol per origin (`https://host:443`) with a Unix expiry.
#[derive(Default)]
pub(crate) struct ProtoStore {
    pub map: HashMap<String, (ProtoKind, u64)>,
    /// UDP port of an origin's HTTP/3 service and its Unix expiry, by the top-level site it was
    /// learned under (what one site learned, another cannot observe) and the origin.
    pub alt: HashMap<(String, String), (u16, u64)>,
    pub dirty: bool,
}

/// Longest an `Alt-Svc` is remembered, whatever `ma` says.
pub(crate) const ALT_TTL_MAX_SECS: u64 = 30 * 86_400;

/// Most origins remembered.
const MAX_PROTOS: usize = 2048;

impl ProtoStore {
    pub(crate) fn set(&mut self, origin: &str, kind: ProtoKind, expires: u64) {
        if self.map.len() >= MAX_PROTOS && !self.map.contains_key(origin) {
            let victim = self.map.iter().min_by_key(|(_, v)| v.1).map(|(k, _)| k.clone());
            if let Some(v) = victim {
                self.map.remove(&v);
            }
        }
        if self.map.get(origin) != Some(&(kind, expires)) {
            self.map.insert(origin.to_string(), (kind, expires));
            self.dirty = true;
        }
    }

    /// Remembers (`None`: forgets) where `origin` offers HTTP/3.
    #[cfg_attr(not(feature = "http3"), allow(dead_code))]
    pub(crate) fn set_alt(&mut self, partition: &str, origin: &str, alt: Option<(u16, u64)>) {
        let key = (partition.to_string(), origin.to_string());
        let changed = match alt {
            None => self.alt.remove(&key).is_some(),
            Some(new) => {
                if self.alt.len() >= MAX_PROTOS && !self.alt.contains_key(&key) {
                    let victim = self.alt.iter().min_by_key(|(_, v)| v.1).map(|(k, _)| k.clone());
                    victim.and_then(|v| self.alt.remove(&v));
                }
                // Every response repeats the header; a slightly later expiry is not worth a write.
                let old = self.alt.get(&key);
                let same = old.is_some_and(|o| o.0 == new.0 && o.1.abs_diff(new.1) < 3600);
                if !same {
                    self.alt.insert(key, new);
                }
                !same
            }
        };
        self.dirty |= changed;
    }

    pub(crate) fn encode(&self, now: u64) -> Vec<u8> {
        let live: Vec<_> = self.map.iter().filter(|(_, v)| v.1 > now).collect();
        let mut w = Wr::new();
        w.varint(live.len() as u64);
        for (k, (kind, exp)) in live {
            w.str(k);
            w.u8(u8::from(*kind == ProtoKind::H2));
            w.u64(*exp);
        }
        let live: Vec<_> = self.alt.iter().filter(|(_, v)| v.1 > now).collect();
        w.varint(live.len() as u64);
        for ((partition, origin), (port, exp)) in live {
            w.str(partition);
            w.str(origin);
            w.varint(u64::from(*port));
            w.u64(*exp);
        }
        seal(PROTO_MAGIC, PROTO_VERSION, &w.0)
    }

    pub(crate) fn decode(data: &[u8], now: u64) -> ProtoStore {
        let mut s = ProtoStore::default();
        let Some((version @ 1..=PROTO_VERSION, payload)) = unseal(PROTO_MAGIC, data) else { return s };
        let mut r = Rd::new(payload);
        let Some(n) = r.varint() else { return s };
        for _ in 0..n.min(MAX_PROTOS as u64) {
            let (Some(k), Some(p), Some(exp)) = (r.str(512), r.u8(), r.u64()) else { return s };
            if exp > now && exp <= now.saturating_add(super::H2_TTL_SECS) {
                s.map.insert(k, (if p == 1 { ProtoKind::H2 } else { ProtoKind::H1 }, exp));
            }
        }
        let n = if version >= 2 { r.varint().unwrap_or(0) } else { 0 };
        for _ in 0..n.min(MAX_PROTOS as u64) {
            let (Some(p), Some(o), Some(port), Some(exp)) = (r.str(512), r.str(512), r.varint(), r.u64()) else { break };
            if let (Ok(port @ 1..), true) = (u16::try_from(port), exp > now && exp <= now.saturating_add(ALT_TTL_MAX_SECS)) {
                s.alt.insert((p, o), (port, exp));
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, exp: Option<u64>) -> CookieInfo {
        CookieInfo {
            name: name.into(),
            value: "v=1; ü".into(),
            domain: "example.com".into(),
            host_only: false,
            path: "/".into(),
            secure: true,
            http_only: true,
            same_site: SameSite::None,
            expires: exp.map(|e| UNIX_EPOCH + Duration::from_secs(e)),
            partition: None,
        }
    }

    #[test]
    fn partitions_are_kept_and_files_of_version_1_still_read() {
        let mut p = c("p", Some(5_000));
        p.partition = Some("https://a.example".into());
        assert_eq!(decode_cookies(&encode_cookies(&[p.clone(), c("q", Some(5_000))]), 9), vec![p, c("q", Some(5_000))]);
        let mut w = Wr::new();
        w.varint(1);
        for s in ["n", "v", "example.com", "/"] {
            w.str(s);
        }
        w.u8(1);
        w.u64(5_000);
        let old = decode_cookies(&seal(COOKIE_MAGIC, 1, &w.0), 9);
        assert_eq!((old.len(), old[0].partition.clone()), (1, None));
    }

    #[test]
    fn alternatives_survive_and_are_partitioned() {
        let mut s = ProtoStore::default();
        s.set("https://h2.example:443", ProtoKind::H2, 500);
        s.set_alt("a.example", "https://x.example:443", Some((443, 900)));
        s.set_alt("b.example", "https://x.example:443", Some((8443, 50)));
        assert!(std::mem::take(&mut s.dirty));
        s.set_alt("a.example", "https://x.example:443", Some((443, 905)));
        assert!(!s.dirty, "nothing new");
        let d = ProtoStore::decode(&s.encode(100), 100);
        assert_eq!((d.map.len(), d.alt.len()), (1, 1), "one alternative has expired");
        assert_eq!(d.alt.get(&("a.example".into(), "https://x.example:443".into())), Some(&(443, 900)));
        s.set_alt("a.example", "https://x.example:443", None);
        assert!(s.dirty && s.alt.len() == 1);
    }

    #[test]
    fn hostile_expiry_in_a_valid_file_does_not_panic() {
        for exp in [u64::MAX, u64::MAX - 1, i64::MAX as u64, 1 << 62, 1 << 40] {
            let mut w = Wr::new();
            w.varint(1);
            for s in ["n", "v", "example.com", "/"] {
                w.str(s);
            }
            w.u8(0);
            w.u64(exp);
            w.str("");
            let data = seal(COOKIE_MAGIC, COOKIE_VERSION, &w.0);
            let got = decode_cookies(&data, 10);
            for c in got {
                let e = c.expires.unwrap();
                assert!(e.duration_since(UNIX_EPOCH).unwrap().as_secs() <= unix_now() + 401 * 86_400);
            }
        }
        let mut w = Wr::new();
        w.varint(1);
        w.str("example.com:443");
        w.u8(1);
        w.u64(u64::MAX);
        let _ = ProtoStore::decode(&seal(PROTO_MAGIC, PROTO_VERSION, &w.0), 5);
    }

    #[test]
    fn cookies_roundtrip_and_skip_session_cookies() {
        let bytes = encode_cookies(&[c("a", Some(5_000)), c("session", None), c("b", Some(6_000))]);
        let back = decode_cookies(&bytes, 100);
        assert_eq!(back.len(), 2);
        assert_eq!(back[0], c("a", Some(5_000)));
        assert_eq!(back[1].name, "b");
        assert_eq!(decode_cookies(&bytes, 1).len(), 1);
        for cut in 0..bytes.len() {
            assert!(decode_cookies(&bytes[..cut], 100).is_empty());
        }
        assert!(decode_cookies(b"", 5).is_empty());
    }

    #[test]
    fn protocols_roundtrip_and_expire() {
        let mut s = ProtoStore::default();
        s.set("https://a.example:443", ProtoKind::H2, 2000);
        s.set("https://b.example:443", ProtoKind::H1, 1500);
        let t = ProtoStore::decode(&s.encode(1000), 1600);
        assert_eq!(t.map.len(), 1);
        assert_eq!(t.map["https://a.example:443"].0, ProtoKind::H2);
        assert!(ProtoStore::decode(b"xx", 0).map.is_empty());
    }
}
