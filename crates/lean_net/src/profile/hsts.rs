//! HTTP Strict Transport Security (RFC 6797): the `Strict-Transport-Security` header, the
//! known-host table and its file.
//!
//! Rules implemented: only a response received over https counts; IP-address hosts never
//! count; `max-age` is required and exactly once (a header with a duplicate directive is
//! ignored as a whole), `includeSubDomains` is optional, unknown directives are ignored,
//! only the first header field counts, and `max-age=0` removes the host. The lifetime is
//! capped at two years. Public suffixes (`com`, `co.uk`) are never recorded, so one site cannot
//! force https on a whole suffix. One site (registrable domain) has a limited number of hosts,
//! and a full table drops one of the site with the most, so no site can push out the others. There is no preload list: the first visit to a host is
//! unprotected.

use std::collections::HashMap;

use super::bin::{seal, unseal, Rd, Wr};
use crate::{is_public_suffix, registrable_domain};

const MAGIC: &[u8; 4] = b"LNHS";
const VERSION: u32 = 1;
/// Longest lifetime kept, two years.
pub(crate) const MAX_AGE_CAP: u64 = 63_072_000;
/// Longest host name recorded.
const MAX_HOST: usize = 253;
/// Most hosts recorded for one registrable domain.
const MAX_PER_SITE: usize = 64;

/// What a valid header says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Policy {
    pub max_age: u64,
    pub include_subdomains: bool,
}

/// Parses the value of a `Strict-Transport-Security` header. `None` means: ignore the header.
pub(crate) fn parse_header(value: &str) -> Option<Policy> {
    let mut max_age: Option<u64> = None;
    let mut include = false;
    let mut seen_include = false;
    for d in value.split(';') {
        let d = d.trim();
        if d.is_empty() {
            continue;
        }
        let (name, val) = match d.split_once('=') {
            Some((n, v)) => (n.trim(), Some(v.trim())),
            None => (d, None),
        };
        if name.eq_ignore_ascii_case("max-age") {
            if max_age.is_some() {
                return None;
            }
            let v = val?;
            let v = v.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(v);
            if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            // More digits than fit means "very long": cap it.
            max_age = Some(v.parse::<u64>().unwrap_or(u64::MAX).min(MAX_AGE_CAP));
        } else if name.eq_ignore_ascii_case("includesubdomains") {
            if seen_include {
                return None;
            }
            seen_include = true;
            include = true;
        }
    }
    Some(Policy { max_age: max_age?, include_subdomains: include })
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    /// Unix seconds.
    expires: u64,
    include_subdomains: bool,
}

/// The hosts that must be reached over https.
pub(crate) struct HstsStore {
    map: HashMap<String, Entry>,
    /// How many hosts of each registrable domain are in `map`.
    sites: HashMap<String, usize>,
    max_hosts: usize,
    /// Changed since the last write to disk.
    pub dirty: bool,
}

impl HstsStore {
    pub(crate) fn new(max_hosts: usize) -> HstsStore {
        HstsStore { map: HashMap::new(), sites: HashMap::new(), max_hosts, dirty: false }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    /// Records a header received from `host` at `now`.
    pub(crate) fn record(&mut self, host: &str, p: Policy, now: u64) {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() || host.len() > MAX_HOST || host.parse::<std::net::IpAddr>().is_ok() || host.starts_with('[') || is_public_suffix(&host) {
            return;
        }
        if p.max_age == 0 {
            self.dirty |= self.remove(&host);
            return;
        }
        self.insert(host, Entry { expires: now.saturating_add(p.max_age), include_subdomains: p.include_subdomains }, now);
        self.dirty = true;
    }

    /// Adds or replaces a host. Makes room for a new one first.
    fn insert(&mut self, host: String, entry: Entry, now: u64) {
        if let Some(e) = self.map.get_mut(&host) {
            *e = entry;
            return;
        }
        let site = site_of(&host).to_string();
        if self.sites.get(&site).is_some_and(|n| *n >= MAX_PER_SITE) {
            let below = format!(".{site}");
            if let Some(v) = self.soonest(|h| h == site || h.ends_with(&below), true) {
                self.remove(&v);
            }
        }
        if self.map.len() >= self.max_hosts {
            self.retain(|_, e| e.expires > now);
        }
        if self.map.len() >= self.max_hosts {
            let most = self.sites.values().copied().max().unwrap_or(0);
            if let Some(v) = self.soonest(|h| self.sites.get(site_of(h)) == Some(&most), most > 1) {
                self.remove(&v);
            }
        }
        *self.sites.entry(site).or_default() += 1;
        self.map.insert(host, entry);
    }

    /// The host that expires first among some. With `spare`, one that is a whole site only if there
    /// is no other: it may cover all of its subdomains.
    fn soonest(&self, among: impl Fn(&str) -> bool, spare: bool) -> Option<String> {
        let key = |h: &str, e: &Entry| (spare && site_of(h) == h, e.expires);
        self.map.iter().filter(|(h, _)| among(h)).min_by_key(|(h, e)| key(h, e)).map(|(h, _)| h.clone())
    }

    fn remove(&mut self, host: &str) -> bool {
        if self.map.remove(host).is_none() {
            return false;
        }
        let site = site_of(host);
        match self.sites.get_mut(site) {
            Some(n) if *n > 1 => *n -= 1,
            _ => {
                self.sites.remove(site);
            }
        }
        true
    }

    fn retain(&mut self, keep: impl Fn(&str, &Entry) -> bool) {
        let gone: Vec<String> = self.map.iter().filter(|(h, e)| !keep(h, e)).map(|(h, _)| h.clone()).collect();
        for h in gone {
            self.remove(&h);
        }
    }

    /// Whether `host` (or a parent with `includeSubDomains`) is known at `now`.
    pub(crate) fn is_known(&self, host: &str, now: u64) -> bool {
        if self.map.is_empty() {
            return false;
        }
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if host.parse::<std::net::IpAddr>().is_ok() || host.starts_with('[') {
            return false;
        }
        if self.map.get(&host).is_some_and(|e| e.expires > now) {
            return true;
        }
        let mut rest = host.as_str();
        while let Some((_, parent)) = rest.split_once('.') {
            if self.map.get(parent).is_some_and(|e| e.include_subdomains && e.expires > now) {
                return true;
            }
            rest = parent;
        }
        false
    }

    /// Forgets hosts of `site` (registrable domain) and its subdomains, or everything.
    pub(crate) fn clear(&mut self, site: Option<&str>) {
        let before = self.map.len();
        match site {
            None => {
                self.map.clear();
                self.sites.clear();
            }
            Some(s) => {
                let below = format!(".{s}");
                self.retain(|h, _| !(h == s || h.ends_with(&below)));
            }
        }
        self.dirty |= before != self.map.len();
    }

    pub(crate) fn encode(&self, now: u64) -> Vec<u8> {
        let mut w = Wr::new();
        let live: Vec<_> = self.map.iter().filter(|(_, e)| e.expires > now).collect();
        w.varint(live.len() as u64);
        for (h, e) in live {
            w.str(h);
            w.u64(e.expires);
            w.u8(u8::from(e.include_subdomains));
        }
        seal(MAGIC, VERSION, &w.0)
    }

    /// Reads a file; a damaged or foreign one gives an empty table. Expired hosts are dropped.
    pub(crate) fn decode(data: &[u8], max_hosts: usize, now: u64) -> HstsStore {
        let mut s = HstsStore::new(max_hosts);
        let Some((VERSION, payload)) = unseal(MAGIC, data) else { return s };
        let mut r = Rd::new(payload);
        let Some(n) = r.varint() else { return s };
        for _ in 0..n.min(max_hosts as u64) {
            let (Some(h), Some(expires), Some(inc)) = (r.str(MAX_HOST), r.u64(), r.u8()) else { break };
            if expires > now && expires <= now.saturating_add(MAX_AGE_CAP) {
                s.insert(h, Entry { expires, include_subdomains: inc == 1 }, now);
            }
        }
        s
    }

    pub(crate) fn memory_bytes(&self) -> usize {
        self.map.keys().chain(self.sites.keys()).map(|k| k.len() + 64).sum()
    }
}

/// The part of a host that one party owns, or the host if there is none.
fn site_of(host: &str) -> &str {
    registrable_domain(host).unwrap_or(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(m: u64, i: bool) -> Policy {
        Policy { max_age: m, include_subdomains: i }
    }

    #[test]
    fn header_parsing() {
        assert_eq!(parse_header("max-age=31536000"), Some(p(31_536_000, false)));
        assert_eq!(parse_header("max-age=31536000; includeSubDomains"), Some(p(31_536_000, true)));
        assert_eq!(parse_header("  Max-Age = \"10\" ;INCLUDESUBDOMAINS; preload"), Some(p(10, true)));
        assert_eq!(parse_header("includeSubDomains"), None, "max-age is required");
        assert_eq!(parse_header("max-age=1; max-age=2"), None, "duplicate directive");
        assert_eq!(parse_header("max-age=1; includeSubDomains; includeSubDomains"), None);
        assert_eq!(parse_header("max-age=abc"), None);
        assert_eq!(parse_header("max-age=-5"), None);
        assert_eq!(parse_header("max-age="), None);
        assert_eq!(parse_header("max-age"), None);
        assert_eq!(parse_header(""), None);
        assert_eq!(parse_header("max-age=99999999999999999999999"), Some(p(MAX_AGE_CAP, false)));
        assert_eq!(parse_header("max-age=0"), Some(p(0, false)));
        assert_eq!(parse_header("max-age=5;;foo=bar;"), Some(p(5, false)));
    }

    #[test]
    fn matching_expiry_and_subdomains() {
        let mut s = HstsStore::new(10);
        s.record("Example.COM.", p(100, false), 1000);
        s.record("sub.other.org", p(100, true), 1000);
        assert!(s.is_known("example.com", 1050));
        assert!(!s.is_known("www.example.com", 1050), "no includeSubDomains");
        assert!(!s.is_known("example.com", 1100), "expired");
        assert!(s.is_known("a.b.sub.other.org", 1050));
        assert!(s.is_known("sub.other.org", 1050));
        assert!(!s.is_known("other.org", 1050), "parents are not covered");
        assert!(!s.is_known("notsub.other.org", 1050));
        s.record("example.com", p(0, false), 1060);
        assert!(!s.is_known("example.com", 1060), "max-age=0 deletes");
    }

    #[test]
    fn never_ip_hosts_or_public_suffixes() {
        let mut s = HstsStore::new(10);
        s.record("127.0.0.1", p(100, true), 0);
        s.record("[::1]", p(100, true), 0);
        s.record("com", p(100, true), 0);
        s.record("co.uk", p(100, true), 0);
        assert_eq!(s.len(), 0);
        assert!(!s.is_known("127.0.0.1", 1));
    }

    #[test]
    fn capacity_evicts_the_soonest_expiring() {
        let mut s = HstsStore::new(2);
        s.record("a.example", p(50, false), 0);
        s.record("b.example", p(500, false), 0);
        s.record("c.example", p(100, false), 0);
        assert!(!s.is_known("a.example", 1));
        assert!(s.is_known("b.example", 1) && s.is_known("c.example", 1));
    }

    /// A site with a certificate for all of its subdomains, and the longest lifetime.
    #[test]
    fn one_site_cannot_push_out_the_others() {
        let mut s = HstsStore::new(200);
        for i in 0..150 {
            s.record(&format!("bank{i}.example"), p(1000, false), 0);
        }
        s.record("evil.test", p(10, true), 0);
        for i in 0..5000 {
            s.record(&format!("a{i}.evil.test"), p(MAX_AGE_CAP, false), 0);
        }
        assert!((0..150).all(|i| s.is_known(&format!("bank{i}.example"), 1)));
        assert!(s.is_known("evil.test", 1), "the site itself is not one of the hosts that make room");
        assert_eq!(s.len(), 200);
        // Another site gets a place, at the cost of the one with the most.
        s.record("new.example", p(5, false), 0);
        assert!(s.is_known("new.example", 1) && s.len() == 200);
        assert!((0..150).all(|i| s.is_known(&format!("bank{i}.example"), 1)));
        // Without a full table there is a limit as well, and the counts stay right.
        let mut s = HstsStore::new(4096);
        for round in 0..3 {
            for i in 0..200 {
                s.record(&format!("a{i}.evil.test"), p(100, false), round);
            }
            assert_eq!(s.len(), MAX_PER_SITE);
            let t = HstsStore::decode(&s.encode(round), 4096, round);
            assert_eq!((t.len(), &t.sites), (MAX_PER_SITE, &s.sites));
            s.clear(Some("evil.test"));
            assert!(s.len() == 0 && s.sites.is_empty());
        }
        s.record("a.evil.test", p(100, false), 0);
        s.record("a.evil.test", p(50, false), 0);
        s.record("a.evil.test", p(0, false), 0);
        assert!(s.sites.is_empty());
    }

    #[test]
    fn file_roundtrip_and_damage() {
        let mut s = HstsStore::new(10);
        s.record("a.example", p(100, true), 1000);
        s.record("old.example", p(1, true), 1000);
        let bytes = s.encode(1000);
        let t = HstsStore::decode(&bytes, 10, 1050);
        assert!(t.is_known("x.a.example", 1050));
        assert!(!t.is_known("old.example", 1050), "expired entries are dropped at load");
        for cut in 0..bytes.len() {
            assert_eq!(HstsStore::decode(&bytes[..cut], 10, 1050).len(), 0);
        }
        let mut bad = bytes.clone();
        let mid = bad.len() / 2;
        bad[mid] ^= 0x55;
        assert_eq!(HstsStore::decode(&bad, 10, 1050).len(), 0);
        assert_eq!(HstsStore::decode(b"garbage", 10, 0).len(), 0);
    }
}
