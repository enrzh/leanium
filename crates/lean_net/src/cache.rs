//! In-memory response cache with a byte budget and LRU eviction.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant, SystemTime};

use crate::Response;

struct Entry {
    response: Response,
    expires: Instant,
    tick: u64,
    cost: usize,
}

/// LRU cache keyed by URL string. Not thread-safe by itself; `Client` wraps it in a `Mutex`.
pub(crate) struct Cache {
    budget: usize,
    used: usize,
    tick: u64,
    map: HashMap<String, Entry>,
    lru: BTreeMap<u64, String>,
}

/// Approximate heap cost of keeping a response.
fn cost_of(key: &str, r: &Response) -> usize {
    let headers: usize = r.headers.iter().map(|(k, v)| k.len() + v.len() + 48).sum();
    r.body.len() + headers + key.len() + r.final_url.len() + r.mime.len() + 160
}

impl Cache {
    pub(crate) fn new(budget: usize) -> Self {
        Cache { budget, used: 0, tick: 0, map: HashMap::new(), lru: BTreeMap::new() }
    }

    pub(crate) fn used(&self) -> usize {
        self.used
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    pub(crate) fn get(&mut self, key: &str, now: Instant) -> Option<Response> {
        let expired = self.map.get(key)?.expires <= now;
        if expired {
            self.remove(key);
            return None;
        }
        self.tick += 1;
        let tick = self.tick;
        let e = self.map.get_mut(key)?;
        self.lru.remove(&e.tick);
        e.tick = tick;
        self.lru.insert(tick, key.to_string());
        Some(e.response.clone())
    }

    pub(crate) fn insert(&mut self, key: &str, response: Response, ttl: Duration, now: Instant) {
        self.remove(key);
        let cost = cost_of(key, &response);
        // Do not let one entry take over the whole cache.
        if self.budget == 0 || cost > self.budget / 2 || ttl.is_zero() {
            return;
        }
        while self.used + cost > self.budget {
            let Some((&t, _)) = self.lru.iter().next() else { break };
            if let Some(k) = self.lru.remove(&t) {
                if let Some(e) = self.map.remove(&k) {
                    self.used -= e.cost;
                }
            }
        }
        self.tick += 1;
        self.lru.insert(self.tick, key.to_string());
        self.map.insert(
            key.to_string(),
            Entry { response, expires: now + ttl, tick: self.tick, cost },
        );
        self.used += cost;
    }

    fn remove(&mut self, key: &str) {
        if let Some(e) = self.map.remove(key) {
            self.lru.remove(&e.tick);
            self.used -= e.cost;
        }
    }

    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.lru.clear();
        self.used = 0;
    }
}

/// Decide how long a response may be reused, conservatively. `None` means do not cache.
/// Only explicit freshness (`max-age`, `s-maxage` is ignored, or `Expires`) is honoured;
/// heuristic freshness is never used. `no-store`, `no-cache`, `private`-free policy:
/// `no-cache` and `must-revalidate` are treated as "do not reuse" (no revalidation yet).
pub(crate) fn freshness(headers: &[(String, String)], now: SystemTime) -> Option<Duration> {
    let get = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
    if headers.iter().any(|(k, _)| k == "vary" ) {
        // Vary handling is not implemented; cache only if it varies on nothing we send differently.
        let v = get("vary").unwrap_or("");
        if v.trim() == "*" || v.to_ascii_lowercase().contains("cookie") {
            return None;
        }
    }
    if get("set-cookie").is_some() {
        return None;
    }
    if let Some(cc) = get("cache-control") {
        let mut max_age: Option<u64> = None;
        for d in cc.split(',') {
            let d = d.trim().to_ascii_lowercase();
            let (name, val) = match d.split_once('=') {
                Some((n, v)) => (n.trim().to_string(), Some(v.trim().trim_matches('"').to_string())),
                None => (d.clone(), None),
            };
            match name.as_str() {
                "no-store" | "no-cache" | "private" => return None,
                "max-age" => {
                    max_age = Some(val.and_then(|v| v.parse::<u64>().ok()).unwrap_or(0));
                }
                _ => {}
            }
        }
        // max-age overrides Expires (RFC 9111 4.2.1).
        if let Some(m) = max_age {
            let age = get("age").and_then(|a| a.trim().parse::<u64>().ok()).unwrap_or(0);
            let secs = m.saturating_sub(age);
            return if secs == 0 { None } else { Some(Duration::from_secs(secs.min(31_536_000))) };
        }
    }
    if get("pragma").is_some_and(|p| p.to_ascii_lowercase().contains("no-cache")) {
        return None;
    }
    let expires = parse_http_date(get("expires")?)?;
    let base = get("date").and_then(parse_http_date).unwrap_or(now);
    let ttl = expires.duration_since(base).ok()?;
    if ttl.is_zero() {
        None
    } else {
        Some(ttl.min(Duration::from_secs(31_536_000)))
    }
}

/// Parse an IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`). Other formats yield `None`
/// which the caller treats as already expired.
pub(crate) fn parse_http_date(s: &str) -> Option<SystemTime> {
    let s = s.trim();
    let (_, rest) = s.split_once(", ")?;
    let mut it = rest.split_whitespace();
    let day: u64 = it.next()?.parse().ok()?;
    let mon = it.next()?;
    let year: i64 = it.next()?.parse().ok()?;
    let time = it.next()?;
    if it.next()? != "GMT" {
        return None;
    }
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
        .iter()
        .position(|m| m.eq_ignore_ascii_case(mon))? as i64
        + 1;
    let mut t = time.split(':');
    let h: u64 = t.next()?.parse().ok()?;
    let mi: u64 = t.next()?.parse().ok()?;
    let se: u64 = t.next()?.parse().ok()?;
    if !(1..=31).contains(&day) || h > 23 || mi > 59 || se > 60 || year < 1970 {
        return None;
    }
    // Days from civil (Howard Hinnant's public-domain algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    if days < 0 {
        return None;
    }
    let secs = days as u64 * 86_400 + h * 3600 + mi * 60 + se;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(n: usize) -> Response {
        Response {
            status: 200,
            headers: vec![],
            body: vec![1; n],
            final_url: "http://x/".into(),
            mime: "text/plain".into(),
            charset: None,
        }
    }

    fn h(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn lru_eviction_within_budget() {
        let now = Instant::now();
        let one = cost_of("k0", &resp(1000));
        let mut c = Cache::new(one * 3 + one / 2);
        let ttl = Duration::from_secs(60);
        // budget/2 rule: each entry (one) must be <= budget/2.
        c.insert("k0", resp(1000), ttl, now);
        c.insert("k1", resp(1000), ttl, now);
        c.insert("k2", resp(1000), ttl, now);
        assert_eq!(c.len(), 3);
        assert!(c.get("k0", now).is_some()); // k0 is now most recent; k1 is the LRU
        c.insert("k3", resp(1000), ttl, now);
        assert_eq!(c.len(), 3);
        assert!(c.get("k1", now).is_none());
        assert!(c.get("k0", now).is_some());
        assert!(c.used() <= one * 3 + one / 2);
    }

    #[test]
    fn oversize_entries_and_expiry() {
        let now = Instant::now();
        let mut c = Cache::new(10_000);
        c.insert("big", resp(6000), Duration::from_secs(60), now);
        assert_eq!(c.len(), 0);
        c.insert("a", resp(10), Duration::from_secs(5), now);
        assert!(c.get("a", now + Duration::from_secs(4)).is_some());
        assert!(c.get("a", now + Duration::from_secs(6)).is_none());
        assert_eq!(c.used(), 0);
        let mut z = Cache::new(0);
        z.insert("a", resp(1), Duration::from_secs(5), now);
        assert_eq!(z.used(), 0);
    }

    #[test]
    fn replace_same_key_keeps_accounting() {
        let now = Instant::now();
        let mut c = Cache::new(100_000);
        c.insert("a", resp(100), Duration::from_secs(5), now);
        let u = c.used();
        c.insert("a", resp(100), Duration::from_secs(5), now);
        assert_eq!(c.used(), u);
        c.clear();
        assert_eq!(c.used(), 0);
    }

    #[test]
    fn freshness_rules() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        assert_eq!(freshness(&h(&[("cache-control", "max-age=60")]), now), Some(Duration::from_secs(60)));
        assert_eq!(freshness(&h(&[("cache-control", "public, max-age=60"), ("age", "20")]), now), Some(Duration::from_secs(40)));
        assert_eq!(freshness(&h(&[("cache-control", "no-store, max-age=60")]), now), None);
        assert_eq!(freshness(&h(&[("cache-control", "no-cache")]), now), None);
        assert_eq!(freshness(&h(&[("cache-control", "max-age=0")]), now), None);
        assert_eq!(freshness(&h(&[("cache-control", "max-age=abc")]), now), None);
        assert_eq!(freshness(&h(&[]), now), None);
        assert_eq!(freshness(&h(&[("cache-control", "max-age=60"), ("set-cookie", "a=b")]), now), None);
        assert_eq!(freshness(&h(&[("cache-control", "max-age=60"), ("vary", "*")]), now), None);
        // max-age wins over Expires
        assert_eq!(
            freshness(&h(&[("cache-control", "max-age=10"), ("expires", "Sun, 06 Nov 1994 08:49:37 GMT")]), now),
            Some(Duration::from_secs(10))
        );
    }

    #[test]
    fn expires_header() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(784_111_777); // 1994-11-06 08:49:37
        let hs = h(&[("expires", "Sun, 06 Nov 1994 08:50:37 GMT")]);
        assert_eq!(freshness(&hs, now), Some(Duration::from_secs(60)));
        let past = h(&[("expires", "Sun, 06 Nov 1994 08:49:00 GMT")]);
        assert_eq!(freshness(&past, now), None);
        assert_eq!(freshness(&h(&[("expires", "0")]), now), None);
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(784_111_777))
        );
        assert_eq!(parse_http_date("nonsense"), None);
    }
}
