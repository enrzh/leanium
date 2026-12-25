//! In-memory HTTP cache (RFC 9111) with a byte budget and LRU eviction.
//!
//! * Freshness: `max-age`, `Expires`, and heuristic freshness (10 % of the time since
//!   `Last-Modified`, at most one day) for responses without explicit lifetime.
//! * Validation: stale entries with an `ETag` or `Last-Modified` are revalidated with
//!   `If-None-Match` / `If-Modified-Since`; a `304` refreshes the entry.
//! * `Vary`: one variant per URL; the request header values named by `Vary` are stored
//!   with the entry and must match, else the entry counts as a miss and is replaced.
//! * `no-cache` entries are kept but always revalidated; `no-store` is never stored.
//!   `stale-while-revalidate` is served from the memory tier (see `Client`); `stale-if-error` is not recognised.
//! * Responses with `Set-Cookie` are never stored (conservative).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use lean_mem::PageVec;

use crate::body::Stored;
use crate::{AddressSpace, Response};

/// Validators of a stored response, sent back in a conditional request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Validators {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

impl Validators {
    pub(crate) fn from_headers(headers: &[(String, String)]) -> Validators {
        Validators::from_pairs(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())))
    }

    fn from_pairs<'a>(headers: impl Iterator<Item = (&'a str, &'a str)> + Clone) -> Validators {
        let get = |n: &str| headers.clone().find(|(k, _)| *k == n).map(|(_, v)| v.trim().to_string()).filter(|v| !v.is_empty());
        Validators { etag: get("etag"), last_modified: get("last-modified") }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.etag.is_none() && self.last_modified.is_none()
    }

    /// Headers for the conditional request.
    pub(crate) fn request_headers(&self) -> Vec<(String, String)> {
        let mut v = Vec::new();
        if let Some(e) = &self.etag {
            v.push(("If-None-Match".to_string(), e.clone()));
        }
        // RFC 9110 13.1.3: If-Modified-Since is ignored when If-None-Match is present, but
        // sending both helps old servers.
        if let Some(l) = &self.last_modified {
            v.push(("If-Modified-Since".to_string(), l.clone()));
        }
        v
    }
}

/// The request header values a response varied on, in `Vary` order.
pub(crate) type VaryValues = Vec<(String, Option<String>)>;

/// The head of a stored response in two allocations (the text of the URL, type, charset and every
/// header name and value back to back, and where each ends) instead of two dozen small strings.
/// A seven-header response took about 700 bytes as `Vec<(String, String)>` and takes about 250 here;
/// [`unpack`](Self::unpack) allocates what cloning the strings did on every hit before.
struct PackedHead {
    status: u16,
    has_charset: bool,
    text: Box<str>,
    /// End offsets in `text`: final URL, MIME type, charset, then name and value of each header.
    ends: Box<[u32]>,
}

impl PackedHead {
    fn pack(head: &Response) -> PackedHead {
        let mut text = String::with_capacity(
            head.final_url.len() + head.mime.len() + head.charset.as_ref().map_or(0, String::len) + head.headers.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>(),
        );
        let mut ends = Vec::with_capacity(3 + 2 * head.headers.len());
        let mut put = |s: &str| {
            text.push_str(s);
            ends.push(text.len() as u32);
        };
        put(&head.final_url);
        put(&head.mime);
        put(head.charset.as_deref().unwrap_or(""));
        for (k, v) in &head.headers {
            put(k);
            put(v);
        }
        PackedHead { status: head.status, has_charset: head.charset.is_some(), text: text.into_boxed_str(), ends: ends.into_boxed_slice() }
    }

    fn piece(&self, i: usize) -> &str {
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        &self.text[start..self.ends[i] as usize]
    }

    fn final_url(&self) -> &str {
        self.piece(0)
    }

    fn headers(&self) -> impl Iterator<Item = (&str, &str)> + Clone {
        (0..(self.ends.len() - 3) / 2).map(|n| (self.piece(3 + 2 * n), self.piece(4 + 2 * n)))
    }

    fn unpack(&self) -> Response {
        Response {
            status: self.status,
            headers: self.headers().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            body: Vec::new(),
            final_url: self.piece(0).to_string(),
            mime: self.piece(1).to_string(),
            charset: self.has_charset.then(|| self.piece(2).to_string()),
        }
    }
}

struct Entry {
    head: PackedHead,
    body: Arc<PageVec<u8>>,
    expires: Instant,
    /// End of the `stale-while-revalidate` window.
    swr_until: Instant,
    /// Whether the response has an `ETag` or `Last-Modified` (the validators themselves are read
    /// from the stored headers when needed, not kept twice).
    has_validators: bool,
    vary: VaryValues,
    /// Where the response came from.
    space: Option<AddressSpace>,
    tick: u64,
    cost: usize,
}

impl Entry {
    fn stored(&self) -> Stored {
        Stored { head: self.head.unpack(), body: self.body.clone() }
    }
}

/// Result of a cache lookup.
pub(crate) enum Lookup {
    Miss,
    Fresh(Stored),
    /// Stored but stale: revalidate with these validators.
    Stale {
        response: Stored,
        validators: Validators,
        /// Within `stale-while-revalidate`: may be served now and refreshed in the background.
        swr_ok: bool,
    },
}

/// LRU cache keyed by URL string. Not thread-safe by itself; `Client` wraps it in a `Mutex`.
pub(crate) struct Cache {
    budget: usize,
    used: usize,
    tick: u64,
    /// Entries are boxed: a table slot holds 8 bytes, not the 250 of an `Entry`, and a table that is
    /// up to half empty costs next to nothing. The key is shared with `lru`.
    map: HashMap<Arc<str>, Box<Entry>>,
    lru: BTreeMap<u64, Arc<str>>,
}

/// Heap cost of keeping a response, as measured (`examples/cacheentries.rs`: 785 bytes beyond the
/// body for a seven-header response, which this gives within 5 %): the body and its `Arc`, the
/// packed head (text and end offsets), the key (in the table and the LRU list, one allocation),
/// the `Vary` values, the boxed entry, and a slot each in the table and the LRU list.
fn cost_of(key: &str, r: &Stored, vary: &VaryValues) -> usize {
    let head = &r.head;
    let text = head.final_url.len() + head.mime.len() + head.charset.as_ref().map_or(0, String::len) + head.headers.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>();
    let ends = 4 * (3 + 2 * head.headers.len());
    let vary: usize = vary.iter().map(|(k, v)| k.len() + v.as_ref().map_or(0, String::len) + 48).sum();
    r.body.len() + 64 + text + ends + vary + key.len() + 16 + 144 + 80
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

    /// Look up `key`. `current` yields the value the present request has for a `Vary` header.
    pub(crate) fn lookup(&mut self, key: &str, current: &dyn Fn(&str) -> Option<String>, now: Instant) -> Lookup {
        let Some(e) = self.map.get(key) else { return Lookup::Miss };
        if e.vary.iter().any(|(name, stored)| current(name) != *stored) {
            return Lookup::Miss;
        }
        let fresh = e.expires > now;
        if !fresh && !e.has_validators {
            self.remove(key);
            return Lookup::Miss;
        }
        self.tick += 1;
        let tick = self.tick;
        let Some(k) = self.map.get_key_value(key).map(|(k, _)| k.clone()) else { return Lookup::Miss };
        let Some(e) = self.map.get_mut(key) else { return Lookup::Miss };
        self.lru.remove(&e.tick);
        e.tick = tick;
        self.lru.insert(tick, k);
        if fresh {
            Lookup::Fresh(e.stored())
        } else {
            Lookup::Stale { response: e.stored(), validators: Validators::from_pairs(e.head.headers()), swr_ok: now < e.swr_until }
        }
    }

    /// Where the stored response came from.
    pub(crate) fn space(&self, key: &str) -> Option<AddressSpace> {
        self.map.get(key)?.space
    }

    pub(crate) fn set_space(&mut self, key: &str, space: Option<AddressSpace>) {
        if let Some(e) = self.map.get_mut(key) {
            e.space = space;
        }
    }

    /// Plain fresh lookup ignoring `Vary` (tests).
    #[cfg(test)]
    pub(crate) fn get(&mut self, key: &str, now: Instant) -> Option<Stored> {
        match self.lookup(key, &|_| None, now) {
            Lookup::Fresh(r) => Some(r),
            _ => None,
        }
    }

    pub(crate) fn insert(&mut self, key: &str, response: impl Into<Stored>, policy: Policy, vary: VaryValues, now: Instant) {
        self.remove(key);
        let response = response.into();
        let cost = cost_of(key, &response, &vary);
        // Do not let one entry take over the whole cache.
        if self.budget == 0 || cost > self.budget / 2 {
            return;
        }
        let has_validators = !Validators::from_headers(&response.head.headers).is_empty();
        if policy.fresh_for.is_zero() && !has_validators {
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
        let key: Arc<str> = Arc::from(key);
        self.lru.insert(self.tick, key.clone());
        self.map.insert(
            key,
            Box::new(Entry { head: PackedHead::pack(&response.head), body: response.body, expires: now + policy.fresh_for, swr_until: now + policy.fresh_for + policy.swr, has_validators, vary, space: None, tick: self.tick, cost }),
        );
        self.used += cost;
    }

    /// A `304` arrived for `key`: merge its headers into the stored response (RFC 9111 3.2),
    /// recompute freshness and return the updated response.
    pub(crate) fn refresh(&mut self, key: &str, not_modified: &[(String, String)], now: SystemTime, now_i: Instant) -> Option<Stored> {
        let e = self.map.get_mut(key)?;
        let mut merged = e.stored();
        merge_not_modified(&mut merged.head.headers, not_modified);
        e.head = PackedHead::pack(&merged.head);
        let pol = policy(&merged.head.headers, now);
        let fresh_for = pol.map_or(Duration::ZERO, |p| p.fresh_for);
        e.expires = now_i + fresh_for;
        e.swr_until = e.expires + pol.map_or(Duration::ZERO, |p| p.swr);
        e.has_validators = !Validators::from_headers(&merged.head.headers).is_empty();
        let r = merged;
        let (cost_old, tick_old) = (e.cost, e.tick);
        // Re-cost: header values may have changed length.
        let new_cost = cost_of(key, &r, &self.map.get(key)?.vary);
        self.used = self.used - cost_old + new_cost;
        if let Some((k, e)) = self.map.get_key_value(key).map(|(k, _)| k.clone()).zip(self.map.get_mut(key)) {
            e.cost = new_cost;
            self.tick += 1;
            self.lru.remove(&tick_old);
            e.tick = self.tick;
            self.lru.insert(self.tick, k);
        }
        if fresh_for.is_zero() && self.map.get(key).is_some_and(|e| !e.has_validators) {
            self.remove(key);
        }
        Some(r)
    }

    fn remove(&mut self, key: &str) {
        if let Some(e) = self.map.remove(key) {
            self.lru.remove(&e.tick);
            self.used -= e.cost;
        }
    }

    /// Drops the entries of `site` (a registrable domain): those stored under that partition and
    /// those whose URL belongs to it.
    pub(crate) fn clear_site(&mut self, site: &str) {
        use crate::profile::{site_of_key, site_of_url};
        let want = site_of_key(site);
        let victims: Vec<String> = self
            .map
            .iter()
            .filter(|(k, e)| {
                let (partition, url) = k.rsplit_once(' ').unwrap_or(("", k));
                (!partition.is_empty() && site_of_key(partition) == want) || site_of_url(url) == want || site_of_url(e.head.final_url()) == want
            })
            .map(|(k, _)| k.to_string())
            .collect();
        for k in victims {
            self.remove(&k);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.lru.clear();
        self.used = 0;
    }
}

/// Merges the headers of a `304` into the stored ones (RFC 9111 3.2): representation metadata
/// and framing stay as stored.
pub(crate) fn merge_not_modified(stored: &mut Vec<(String, String)>, not_modified: &[(String, String)]) {
    let told: Vec<&(String, String)> = not_modified
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "content-length" | "content-encoding" | "content-type" | "content-range" | "transfer-encoding" | "set-cookie"))
        .collect();
    // A header may have several lines: all the new ones take the place of all the old ones.
    stored.retain(|(sk, _)| !told.iter().any(|(k, _)| k == sk));
    stored.extend(told.into_iter().cloned());
}

/// How a response may be stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Policy {
    /// Time the response counts as fresh. Zero means: always revalidate before reuse.
    pub fresh_for: Duration,
    /// After that, how long a stale response may be served while it is revalidated in the
    /// background (`stale-while-revalidate`). Zero with `no-cache` and `must-revalidate`.
    pub swr: Duration,
}

/// The longest freshness granted, one year.
const MAX_FRESH: Duration = Duration::from_secs(31_536_000);
/// Cap of heuristic freshness, one day.
const MAX_HEURISTIC: Duration = Duration::from_secs(86_400);
/// Longest `stale-while-revalidate` window used, one day.
const MAX_SWR: Duration = Duration::from_secs(86_400);

/// Whether the response says `Cache-Control: immutable`.
pub(crate) fn is_immutable(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(k, v)| k == "cache-control" && v.split(',').any(|d| d.trim().eq_ignore_ascii_case("immutable")))
}

/// Names of the request headers a response varies on, lower case. `None` when
/// `Vary: *` (never reusable).
pub(crate) fn vary_names(headers: &[(String, String)]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for (k, v) in headers {
        if k == "vary" {
            for n in v.split(',') {
                let n = n.trim().to_ascii_lowercase();
                if n == "*" {
                    return None;
                }
                if !n.is_empty() && !out.contains(&n) {
                    out.push(n);
                }
            }
        }
    }
    Some(out)
}

/// Decide whether and for how long a response may be stored. `None` means do not store.
pub(crate) fn policy(headers: &[(String, String)], now: SystemTime) -> Option<Policy> {
    policy_with(headers, now, false)
}

/// [`policy`], optionally ignoring `Set-Cookie` (the caller strips it from what it stores).
pub(crate) fn policy_with(headers: &[(String, String)], now: SystemTime, allow_set_cookie: bool) -> Option<Policy> {
    let get = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
    // Lists may be spread over several lines (RFC 9110 5.3), all of which count.
    let lines = |n: &'static str| headers.iter().filter(move |(k, _)| k == n).map(|(_, v)| v.as_str());
    vary_names(headers)?;
    if !allow_set_cookie && get("set-cookie").is_some() {
        return None;
    }
    let validators = Validators::from_headers(headers);
    let mut max_age: Option<u64> = None;
    let mut no_cache = false;
    let mut must_revalidate = false;
    let mut swr: Option<u64> = None;
    for cc in lines("cache-control") {
        for d in cc.split(',') {
            let d = d.trim().to_ascii_lowercase();
            let (name, val) = match d.split_once('=') {
                Some((n, v)) => (n.trim().to_string(), Some(v.trim().trim_matches('"').to_string())),
                None => (d.clone(), None),
            };
            match name.as_str() {
                "no-store" => return None,
                // `private` is fine: this is a private (per-user-agent) cache.
                "no-cache" => no_cache = true,
                "must-revalidate" | "proxy-revalidate" => must_revalidate = true,
                "stale-while-revalidate" => swr = val.and_then(|v| v.parse::<u64>().ok()),
                "max-age" => {
                    // Of several the shortest.
                    let secs = val.and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                    max_age = Some(max_age.map_or(secs, |m| m.min(secs)));
                }
                _ => {}
            }
        }
    }
    let date = get("date").and_then(parse_http_date);
    let base = date.unwrap_or(now);
    let age = get("age").and_then(|a| a.trim().parse::<u64>().ok()).unwrap_or(0);
    let fresh = if no_cache {
        Duration::ZERO
    } else if let Some(m) = max_age {
        // max-age overrides Expires (RFC 9111 4.2.1).
        Duration::from_secs(m.saturating_sub(age))
    } else if let Some(exp) = get("expires") {
        // An invalid Expires (such as "0") means already expired.
        parse_http_date(exp).and_then(|e| e.duration_since(base).ok()).unwrap_or(Duration::ZERO).saturating_sub(Duration::from_secs(age))
    } else if lines("pragma").any(|p| p.to_ascii_lowercase().contains("no-cache")) {
        Duration::ZERO
    } else if let Some(lm) = get("last-modified").and_then(parse_http_date) {
        // Heuristic freshness: a tenth of the time since the last modification.
        base.duration_since(lm).map_or(Duration::ZERO, |d| (d / 10).min(MAX_HEURISTIC)).saturating_sub(Duration::from_secs(age))
    } else {
        Duration::ZERO
    };
    let fresh_for = fresh.min(MAX_FRESH);
    if fresh_for.is_zero() && validators.is_empty() {
        return None;
    }
    let swr = if no_cache || must_revalidate || validators.is_empty() { Duration::ZERO } else { Duration::from_secs(swr.unwrap_or(0)).min(MAX_SWR) };
    Some(Policy { fresh_for, swr })
}

/// Seconds since the Unix epoch for a civil date and time (UTC). `None` before 1970.
pub(crate) fn civil_to_unix(year: i64, month: i64, day: i64, h: u64, mi: u64, se: u64) -> Option<u64> {
    // Days from civil (Howard Hinnant's public-domain algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    if days < 0 {
        return None;
    }
    Some(days as u64 * 86_400 + h * 3600 + mi * 60 + se)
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
    if !(1..=31).contains(&day) || h > 23 || mi > 59 || se > 60 || !(1970..=9999).contains(&year) {
        // Four digits are all there can be, and later ones are no time that can be told.
        return None;
    }
    let secs = civil_to_unix(year, month, day as i64, h, mi, se)?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Response;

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

    fn pol(secs: u64) -> Policy {
        Policy { fresh_for: Duration::from_secs(secs), swr: Duration::ZERO }
    }

    /// A server decides about these.
    #[test]
    fn years_without_end_are_no_dates() {
        assert!(parse_http_date("Fri, 31 Dec 9999 23:59:60 GMT").is_some());
        for year in ["10000", "400000000000", "9223372036854775807", "-1", "99999999999999999999"] {
            let date = format!("Sun, 06 Nov {year} 08:49:37 GMT");
            assert_eq!(parse_http_date(&date), None, "{date}");
            for name in ["date", "expires", "last-modified"] {
                policy(&h(&[(name, &date), ("etag", "x")]), SystemTime::now());
            }
        }
    }

    fn fresh_for(v: &[(&str, &str)], now: SystemTime) -> Option<Duration> {
        policy(&h(v), now).map(|p| p.fresh_for)
    }

    #[test]
    fn lru_eviction_within_budget() {
        let now = Instant::now();
        let one = cost_of("k0", &resp(1000).into(), &vec![]);
        let mut c = Cache::new(one * 3 + one / 2);
        // budget/2 rule: each entry (one) must be <= budget/2.
        c.insert("k0", resp(1000), pol(60), vec![], now);
        c.insert("k1", resp(1000), pol(60), vec![], now);
        c.insert("k2", resp(1000), pol(60), vec![], now);
        assert_eq!(c.len(), 3);
        assert!(c.get("k0", now).is_some()); // k0 is now most recent; k1 is the LRU
        c.insert("k3", resp(1000), pol(60), vec![], now);
        assert_eq!(c.len(), 3);
        assert!(c.get("k1", now).is_none());
        assert!(c.get("k0", now).is_some());
        assert!(c.used() <= one * 3 + one / 2);
    }

    #[test]
    fn oversize_entries_and_expiry() {
        let now = Instant::now();
        let mut c = Cache::new(10_000);
        c.insert("big", resp(6000), pol(60), vec![], now);
        assert_eq!(c.len(), 0);
        c.insert("a", resp(10), pol(5), vec![], now);
        assert!(c.get("a", now + Duration::from_secs(4)).is_some());
        assert!(c.get("a", now + Duration::from_secs(6)).is_none());
        assert_eq!(c.used(), 0);
        let mut z = Cache::new(0);
        z.insert("a", resp(1), pol(5), vec![], now);
        assert_eq!(z.used(), 0);
        // No lifetime and no validator: not stored.
        let mut c = Cache::new(10_000);
        c.insert("a", resp(1), pol(0), vec![], now);
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn replace_same_key_keeps_accounting() {
        let now = Instant::now();
        let mut c = Cache::new(100_000);
        c.insert("a", resp(100), pol(5), vec![], now);
        let u = c.used();
        c.insert("a", resp(100), pol(5), vec![], now);
        assert_eq!(c.used(), u);
        c.clear();
        assert_eq!(c.used(), 0);
    }

    #[test]
    fn stale_entries_with_validators_are_offered_for_revalidation() {
        let now = Instant::now();
        let mut c = Cache::new(100_000);
        let mut r = resp(10);
        r.headers = h(&[("etag", "\"v1\""), ("last-modified", "Sun, 06 Nov 1994 08:49:37 GMT")]);
        c.insert("a", r, pol(5), vec![], now);
        assert!(matches!(c.lookup("a", &|_| None, now + Duration::from_secs(1)), Lookup::Fresh(_)));
        match c.lookup("a", &|_| None, now + Duration::from_secs(9)) {
            Lookup::Stale { validators, .. } => {
                assert_eq!(validators.etag.as_deref(), Some("\"v1\""));
                assert_eq!(validators.request_headers().len(), 2);
            }
            _ => panic!("expected stale"),
        }
        assert!(c.used() > 0);
    }

    #[test]
    fn vary_mismatch_is_a_miss() {
        let now = Instant::now();
        let mut c = Cache::new(100_000);
        c.insert("a", resp(10), pol(60), vec![("accept-language".into(), Some("de".into()))], now);
        assert!(matches!(c.lookup("a", &|_| Some("de".into()), now), Lookup::Fresh(_)));
        assert!(matches!(c.lookup("a", &|_| Some("en".into()), now), Lookup::Miss));
        assert!(matches!(c.lookup("a", &|_| None, now), Lookup::Miss));
    }

    #[test]
    fn refresh_merges_headers_and_extends_life() {
        let now = Instant::now();
        let sys = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let mut c = Cache::new(100_000);
        let mut r = resp(10);
        r.headers = h(&[("etag", "\"v1\""), ("cache-control", "max-age=5"), ("content-type", "text/plain")]);
        c.insert("a", r, pol(5), vec![], now);
        let later = now + Duration::from_secs(10);
        assert!(matches!(c.lookup("a", &|_| None, later), Lookup::Stale { .. }));
        let merged = c
            .refresh("a", &h(&[("cache-control", "max-age=100"), ("content-type", "ignored"), ("x-new", "1")]), sys, later)
            .unwrap();
        assert_eq!(merged.body.len(), 10);
        assert_eq!(merged.head.header("cache-control"), Some("max-age=100"));
        assert_eq!(merged.head.header("content-type"), Some("text/plain"));
        assert_eq!(merged.head.header("x-new"), Some("1"));
        assert!(matches!(c.lookup("a", &|_| None, later + Duration::from_secs(50)), Lookup::Fresh(_)));
    }

    #[test]
    fn freshness_rules() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        assert_eq!(fresh_for(&[("cache-control", "max-age=60")], now), Some(Duration::from_secs(60)));
        assert_eq!(fresh_for(&[("cache-control", "public, private, max-age=60"), ("age", "20")], now), Some(Duration::from_secs(40)));
        assert_eq!(fresh_for(&[("cache-control", "no-store, max-age=60")], now), None);
        assert_eq!(fresh_for(&[("cache-control", "max-age=0")], now), None);
        assert_eq!(fresh_for(&[("cache-control", "max-age=abc")], now), None);
        assert_eq!(fresh_for(&[], now), None);
        assert_eq!(fresh_for(&[("cache-control", "max-age=60"), ("set-cookie", "a=b")], now), None);
        assert_eq!(fresh_for(&[("cache-control", "max-age=60"), ("vary", "*")], now), None);
        // max-age wins over Expires
        assert_eq!(
            fresh_for(&[("cache-control", "max-age=10"), ("expires", "Sun, 06 Nov 1994 08:49:37 GMT")], now),
            Some(Duration::from_secs(10))
        );
        // no-cache and zero lifetime are stored only with a validator, and then always stale.
        assert_eq!(fresh_for(&[("cache-control", "no-cache")], now), None);
        assert_eq!(fresh_for(&[("cache-control", "no-cache"), ("etag", "\"x\"")], now), Some(Duration::ZERO));
        assert_eq!(fresh_for(&[("cache-control", "max-age=0"), ("etag", "\"x\"")], now), Some(Duration::ZERO));
        assert_eq!(fresh_for(&[("cache-control", "max-age=100"), ("pragma", "no-cache")], now), Some(Duration::from_secs(100)));
        assert_eq!(fresh_for(&[("pragma", "no-cache"), ("etag", "\"x\"")], now), Some(Duration::ZERO));
    }

    #[test]
    fn every_line_of_a_list_header_counts() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let cc = "cache-control";
        assert_eq!(fresh_for(&[(cc, "max-age=60"), (cc, "no-store"), ("etag", "\"x\"")], now), None);
        assert_eq!(fresh_for(&[(cc, "public"), (cc, "max-age=60")], now), Some(Duration::from_secs(60)));
        assert_eq!(fresh_for(&[(cc, "max-age=60"), (cc, "no-cache"), ("etag", "\"x\"")], now), Some(Duration::ZERO));
        assert_eq!(fresh_for(&[(cc, "max-age=60"), (cc, "max-age=5"), (cc, "max-age=30")], now), Some(Duration::from_secs(5)));
        let swr = policy(&h(&[(cc, "max-age=1, stale-while-revalidate=9"), (cc, "must-revalidate"), ("etag", "\"x\"")]), now);
        assert_eq!(swr.map(|p| p.swr), Some(Duration::ZERO));
        assert_eq!(fresh_for(&[(cc, "max-age=60"), ("vary", "accept"), ("vary", "*")], now), None);
        let modified = ("last-modified", "Sun, 06 Nov 1994 08:49:37 GMT");
        assert_eq!(fresh_for(&[("pragma", "x"), ("pragma", "no-cache"), modified], now), Some(Duration::ZERO));
        // A 304 replaces a header with all of its lines.
        let mut stored = h(&[(cc, "max-age=60"), ("etag", "\"x\""), (cc, "public"), ("content-type", "a/b")]);
        merge_not_modified(&mut stored, &h(&[(cc, "no-store"), (cc, "max-age=9"), ("content-type", "c/d")]));
        assert_eq!(stored, h(&[("etag", "\"x\""), ("content-type", "a/b"), (cc, "no-store"), (cc, "max-age=9")]));
    }

    #[test]
    fn heuristic_freshness_is_a_tenth_of_the_age_capped_at_a_day() {
        let date = "Sun, 06 Nov 1994 08:49:37 GMT"; // 784_111_777
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(784_111_777);
        // Modified 1000 s earlier: 100 s fresh.
        assert_eq!(
            fresh_for(&[("date", date), ("last-modified", "Sun, 06 Nov 1994 08:32:57 GMT")], now),
            Some(Duration::from_secs(100))
        );
        // Modified at the instant of the response: zero heuristic freshness, but storable for validation.
        assert_eq!(fresh_for(&[("date", date), ("last-modified", date)], now), Some(Duration::ZERO));
        // Modified long ago: capped at one day.
        assert_eq!(
            fresh_for(&[("date", "Sun, 06 Nov 2022 08:49:37 GMT"), ("last-modified", date)], now),
            Some(Duration::from_secs(86_400))
        );
        // Last-Modified in the future of Date: no heuristic, but the validator allows storing.
        assert_eq!(fresh_for(&[("date", date), ("last-modified", "Mon, 07 Nov 1994 08:49:37 GMT")], now), Some(Duration::ZERO));
    }

    #[test]
    fn expires_header() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(784_111_777); // 1994-11-06 08:49:37
        assert_eq!(fresh_for(&[("expires", "Sun, 06 Nov 1994 08:50:37 GMT")], now), Some(Duration::from_secs(60)));
        assert_eq!(fresh_for(&[("expires", "Sun, 06 Nov 1994 08:49:00 GMT")], now), None);
        assert_eq!(fresh_for(&[("expires", "0")], now), None);
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(784_111_777))
        );
        assert_eq!(parse_http_date("nonsense"), None);
    }

    #[test]
    fn vary_names_parse() {
        assert_eq!(vary_names(&h(&[("vary", "Accept-Encoding, Cookie"), ("vary", "accept-encoding")])), Some(vec!["accept-encoding".into(), "cookie".into()]));
        assert_eq!(vary_names(&h(&[("vary", "*")])), None);
        assert_eq!(vary_names(&h(&[])), Some(vec![]));
    }
}
