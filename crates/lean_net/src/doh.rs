//! DNS over HTTPS (RFC 8484): a stub resolver that asks one configured server, over a small client
//! of its own.
//!
//! Queries are padded to 128 bytes (RFC 8467), carry no cookies and are never redirected. A and AAAA
//! are asked in parallel, each on a thread of its own: requests keep state per thread, and the
//! resolver is called in the middle of one.

use std::net::{IpAddr, SocketAddr};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};

use crate::{CacheMode, Client, ClientConfig, IdleTimeout, ProxyConfig, RedirectMode, Request, RequestCookies};

/// Largest answer that is read.
const MAX_ANSWER: usize = 64 * 1024;
/// Once one address family has answered, the other has this long (RFC 8305 section 3).
const RESOLUTION_DELAY: Duration = Duration::from_millis(50);
const A: u16 = 1;
const AAAA: u16 = 28;

/// Settings for DNS over HTTPS ([`ClientConfig::doh`]).
///
/// Names without a dot, below `.local` and `.localhost`, and those of proxies are still asked of the
/// system: a public server cannot know them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DohConfig {
    /// The server, for example `https://dns.example/dns-query`. Without a URI template.
    pub url: String,
    /// Addresses of the server. Empty: the system resolves its name, once in a while.
    pub bootstrap: Vec<IpAddr>,
    /// Ask the system when the server cannot be reached. Off: such lookups fail, so nothing leaks to
    /// the network's resolver. A name that does not exist is an answer and never asked again.
    pub fallback_to_system: bool,
    /// Longest wait for an answer.
    pub timeout: Duration,
}

impl DohConfig {
    /// Asks `url`: no bootstrap addresses, no fallback, 5 s.
    pub fn new(url: impl Into<String>) -> DohConfig {
        DohConfig { url: url.into(), bootstrap: Vec::new(), fallback_to_system: false, timeout: Duration::from_secs(5) }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// Perhaps none, and how long that holds.
    Addresses(Vec<IpAddr>, Duration),
    NoSuchName,
    Failed(String),
}

pub(crate) struct Doh {
    pub config: DohConfig,
    make: Box<dyn Fn() -> Client + Send + Sync>,
    client: OnceLock<Arc<Client>>,
}

impl Doh {
    /// `parent`: the client the resolver is for; its proxy, timeouts and test settings apply.
    pub(crate) fn new(config: DohConfig, parent: &ClientConfig, proxy: &ProxyConfig) -> Doh {
        let host = url::Url::parse(&config.url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
        let (bootstrap, test) = (config.bootstrap.clone(), parent.test_resolver.clone());
        let base = ClientConfig {
            allow_file: false,
            cache_budget_bytes: 0,
            max_connections_per_host: 2,
            max_connections_total: 2,
            max_idle_connections: 1,
            connect_timeout: Some(config.timeout),
            read_timeout: Some(config.timeout),
            proxy: Some(proxy.clone()),
            http2: parent.http2,
            http3: false,
            test_root_certs: parent.test_root_certs.clone(),
            test_resolver: Some(Arc::new(move |name: &str, port| {
                if name.eq_ignore_ascii_case(&host) && !bootstrap.is_empty() {
                    return Some(bootstrap.iter().map(|a| SocketAddr::new(*a, port)).collect());
                }
                test.as_ref().and_then(|t| t(name, port))
            })),
            ..ClientConfig::default()
        };
        Doh { config, make: Box::new(move || Client::new(base.clone())), client: OnceLock::new() }
    }

    /// Whether `host` is one to ask the server for.
    pub(crate) fn covers(&self, host: &str) -> bool {
        let h = host.trim_end_matches('.').to_ascii_lowercase();
        h.contains('.') && !h.starts_with('[') && h.parse::<IpAddr>().is_err() && ![".local", ".localhost"].iter().any(|s| h.ends_with(s))
    }

    /// Closes the connection to the server.
    pub(crate) fn trim(&self) {
        if let Some(c) = self.client.get() {
            c.trim_idle(lean_mem::MemoryPressure::Critical);
        }
    }

    pub(crate) fn lookup(&self, host: &str) -> Answer {
        let client = self.client.get_or_init(|| Arc::new((self.make)()));
        let (tx, rx) = mpsc::channel();
        let mut asked = 0;
        for kind in [AAAA, A] {
            let Some(q) = query(host, kind) else { return Answer::NoSuchName };
            let (client, tx, url, timeout) = (client.clone(), tx.clone(), self.config.url.clone(), self.config.timeout);
            let spawned = std::thread::Builder::new().name("lean-doh".into()).spawn(move || {
                let _ = tx.send(ask(&client, url, q, kind, timeout));
            });
            asked += usize::from(spawned.is_ok());
        }
        drop(tx);
        let (mut found, mut ttl, mut failed) = (Vec::new(), Duration::MAX, None);
        let mut until = Instant::now() + self.config.timeout + Duration::from_millis(100);
        let mut answered = false;
        for _ in 0..asked {
            match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Answer::Addresses(a, t)) => {
                    answered = true;
                    if !a.is_empty() {
                        until = until.min(Instant::now() + RESOLUTION_DELAY);
                        ttl = ttl.min(t);
                        found.extend(a);
                    }
                }
                Ok(Answer::NoSuchName) => return Answer::NoSuchName,
                Ok(Answer::Failed(e)) => failed = Some(e),
                Err(_) => failed = failed.or(Some("no answer in time".into())),
            }
        }
        // IPv6 first, as the system does; connecting alternates anyway.
        found.sort_by_key(IpAddr::is_ipv4);
        match failed {
            Some(e) if found.is_empty() => Answer::Failed(e),
            None if !answered => Answer::Failed("could not start".into()),
            _ => Answer::Addresses(found, ttl),
        }
    }
}

fn ask(client: &Client, url: String, query: Vec<u8>, kind: u16, timeout: Duration) -> Answer {
    let mut r = Request::get(url);
    r.method = "POST".into();
    r.headers = vec![("Content-Type".into(), "application/dns-message".into()), ("Accept".into(), "application/dns-message".into())];
    r.body = query;
    r.timeout = Some(timeout);
    r.max_response_bytes = Some(MAX_ANSWER);
    r.redirects = RedirectMode::Manual;
    r.cookies = RequestCookies::Omit;
    r.cache_mode = CacheMode::NoStore;
    r.idle_timeout = IdleTimeout::Default;
    match client.fetch(&r) {
        Ok(a) if a.status == 200 && a.mime == "application/dns-message" => parse(&a.body, kind),
        Ok(a) => Answer::Failed(format!("status {} from the DNS server", a.status)),
        Err(e) => Answer::Failed(e.to_string()),
    }
}

/// A query for `host`, padded; `None` if it is no DNS name.
fn query(host: &str, kind: u16) -> Option<Vec<u8>> {
    // Id 0 (the transport tells answers apart), recursion desired, one question, one extra record.
    let mut q = vec![0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 1];
    for label in host.trim_end_matches('.').split('.') {
        let n = u8::try_from(label.len()).ok().filter(|n| (1..=63).contains(n))?;
        q.push(n);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    if q.len() > 12 + 255 {
        return None;
    }
    q.extend_from_slice(&[(kind >> 8) as u8, kind as u8, 0, 1]);
    // OPT (RFC 6891): root name, type 41, 4096 bytes, no flags; then the padding option (12).
    let fixed = q.len() + 11 + 4;
    let pad = (128 - fixed % 128) % 128;
    q.extend_from_slice(&[0, 0, 41, 16, 0, 0, 0, 0, 0]);
    q.extend_from_slice(&((pad + 4) as u16).to_be_bytes());
    q.extend_from_slice(&[0, 12]);
    q.extend_from_slice(&(pad as u16).to_be_bytes());
    q.resize(q.len() + pad, 0);
    Some(q)
}

/// Reads the addresses out of an answer. Aliases (CNAME) were followed by the server; only their
/// lifetime matters here.
pub(crate) fn parse(m: &[u8], kind: u16) -> Answer {
    parse_records(m, kind).unwrap_or_else(|| Answer::Failed("malformed DNS answer".into()))
}

fn parse_records(m: &[u8], kind: u16) -> Option<Answer> {
    let u16_at = |i: usize| Some(u16::from_be_bytes([*m.get(i)?, *m.get(i + 1)?]));
    if m.len() < 12 || m[2] & 0x80 == 0 {
        return None;
    }
    match m[3] & 0x0f {
        0 => {}
        3 => return Some(Answer::NoSuchName),
        code => return Some(Answer::Failed(format!("DNS error {code}"))),
    }
    let mut i = 12;
    for _ in 0..u16_at(4)? {
        i = skip_name(m, i)? + 4;
    }
    let (mut found, mut ttl) = (Vec::new(), u32::MAX);
    for _ in 0..u16_at(6)?.min(64) {
        i = skip_name(m, i)?;
        let (t, class) = (u16_at(i)?, u16_at(i + 2)?);
        let life = u32::from(u16_at(i + 4)?) << 16 | u32::from(u16_at(i + 6)?);
        let data = m.get(i + 10..i + 10 + u16_at(i + 8)? as usize)?;
        i += 10 + data.len();
        if class != 1 || (t != kind && t != 5) {
            continue;
        }
        ttl = ttl.min(life);
        if t == kind {
            found.push(match kind {
                A => IpAddr::from(<[u8; 4]>::try_from(data).ok()?),
                _ => IpAddr::from(<[u8; 16]>::try_from(data).ok()?),
            });
        }
    }
    Some(Answer::Addresses(found, Duration::from_secs(ttl.into())))
}

/// The position after a name. A pointer ends it, so there is nothing to follow and no loop.
fn skip_name(m: &[u8], mut i: usize) -> Option<usize> {
    loop {
        match *m.get(i)? {
            0 => return Some(i + 1),
            n if n & 0xc0 == 0xc0 => return Some(i + 2),
            n if n & 0xc0 == 0 => i += 1 + n as usize,
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(records: &[(u16, u32, &[u8])]) -> Vec<u8> {
        let mut m = vec![0, 0, 0x81, 0x80, 0, 1, 0, records.len() as u8, 0, 0, 0, 0];
        m.extend_from_slice(b"\x01a\x04test\x00\x00\x01\x00\x01");
        for (t, ttl, data) in records {
            m.extend_from_slice(&[0xc0, 12, (t >> 8) as u8, *t as u8, 0, 1]);
            m.extend_from_slice(&ttl.to_be_bytes());
            m.extend_from_slice(&(data.len() as u16).to_be_bytes());
            m.extend_from_slice(data);
        }
        m
    }

    #[test]
    fn queries_are_padded() {
        let q = query("www.example.com", A).unwrap();
        assert_eq!(q.len(), 128);
        assert_eq!(&q[12..33], b"\x03www\x07example\x03com\x00\x00\x01\x00\x01"[..].get(..21).unwrap());
        assert_eq!(query(&format!("{}.test", "a.".repeat(60).trim_end_matches('.')), AAAA).unwrap().len() % 128, 0);
        assert!(query("a..b", A).is_none() && query("", A).is_none());
        assert!(query(&"a".repeat(64), A).is_none() && query(&"a.".repeat(130), A).is_none());
    }

    #[test]
    fn answers() {
        let v4 = |s: &str| s.parse::<IpAddr>().unwrap();
        let m = answer(&[(5, 30, b"\xc0\x0c"), (1, 300, &[1, 2, 3, 4]), (1, 60, &[5, 6, 7, 8]), (28, 1, &[0; 16])]);
        assert_eq!(parse(&m, A), Answer::Addresses(vec![v4("1.2.3.4"), v4("5.6.7.8")], Duration::from_secs(30)));
        // Every way to cut it short is an error, none a panic.
        for n in 0..m.len() {
            assert!(matches!(parse(&m[..n], A), Answer::Failed(_)), "{n}");
        }
        assert!(matches!(parse(&answer(&[]), A), Answer::Addresses(a, _) if a.is_empty()));
        assert!(matches!(parse(&answer(&[(1, 1, &[1, 2, 3])]), A), Answer::Failed(_)));
        let mut no = answer(&[]);
        no[3] = 0x83;
        assert_eq!(parse(&no, A), Answer::NoSuchName);
        no[3] = 0x82;
        assert!(matches!(parse(&no, A), Answer::Failed(_)));
        let mut many = answer(&[]);
        (many[6], many[7]) = (0xff, 0xff);
        assert!(matches!(parse(&many, A), Answer::Failed(_)));
    }

    #[test]
    fn local_names_stay_with_the_system() {
        let d = Doh::new(DohConfig::new("https://d.test/q"), &ClientConfig::default(), &ProxyConfig::direct());
        assert!(d.covers("a.test") && d.covers("a.test.") && !d.covers("printer") && !d.covers("nas.local") && !d.covers("x.localhost") && !d.covers("1.2.3.4") && !d.covers("[::1]"));
    }
}
