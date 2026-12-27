//! Proxies: which one a URL goes through, and the handshakes that open a tunnel (HTTP `CONNECT`,
//! RFC 9110 section 9.3.6; SOCKS5, RFC 1928, with passwords, RFC 1929).
//!
//! The handshakes run on the plain socket right after it is connected, so everything above (TLS,
//! HTTP/2, WebSockets) works through a proxy as it does without. Only `http:` through an HTTP proxy
//! has no tunnel: those requests name the whole URL (RFC 9112 section 3.2.2), because many proxies
//! allow `CONNECT` to port 443 alone.

use std::io::{self, Read, Write};
use std::net::{IpAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use ureq::http::Uri;

use crate::NetError;

/// Longest answer to a `CONNECT` that is read.
const MAX_CONNECT_HEAD: usize = 16 * 1024;
/// What [`NetError::is_proxy_auth`] looks for.
pub(crate) const AUTH_NEEDED: &str = "the proxy wants a user name and password";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Http,
    Socks5,
}

/// A proxy server.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyServer {
    kind: Kind,
    /// Without brackets.
    host: String,
    port: u16,
    auth: Option<(String, String)>,
}

impl std::fmt::Debug for ProxyServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self}{}", if self.auth.is_some() { " (with password)" } else { "" })
    }
}

/// The address, without the password.
impl std::fmt::Display for ProxyServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}://{}:{}", if self.kind == Kind::Http { "http" } else { "socks5" }, bracket(&self.host), self.port)
    }
}

impl ProxyServer {
    /// Reads `http://host:port`, `socks5://host:port` (`socks5h` is the same: the proxy always
    /// resolves the names) or plain `host:port` (HTTP), each with an optional percent-encoded
    /// `user:password@`. The ports default to 80 and 1080.
    ///
    /// # Errors
    ///
    /// [`NetError::InvalidUrl`] for anything else. Proxies that are spoken to over TLS (`https://`),
    /// SOCKS4 and configuration scripts are not supported.
    pub fn parse(address: &str) -> Result<ProxyServer, NetError> {
        let address = address.trim();
        // The address may hold a password: say what is wrong, not with what.
        let bad = |why: &str| NetError::InvalidUrl(format!("proxy address: {why}"));
        let with_scheme = if address.contains("://") { address.to_string() } else { format!("http://{address}") };
        let u = url::Url::parse(&with_scheme).map_err(|e| bad(&e.to_string()))?;
        let (kind, port) = match u.scheme() {
            "http" => (Kind::Http, 80),
            "socks5" | "socks5h" => (Kind::Socks5, 1080),
            other => return Err(bad(&format!("{other} proxies are not supported"))),
        };
        let host = u.host_str().filter(|h| !h.is_empty()).ok_or_else(|| bad("no host"))?;
        let host = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
        let server = ProxyServer { kind, host, port: u.port().unwrap_or(port), auth: None };
        let decode = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
        match (u.username(), u.password()) {
            ("", None) => Ok(server),
            (user, password) => server.with_auth(&decode(user), &decode(password.unwrap_or(""))),
        }
    }

    /// With a user name and password (Basic authentication for HTTP).
    ///
    /// # Errors
    ///
    /// When the proxy protocol cannot carry them.
    pub fn with_auth(mut self, user: &str, password: &str) -> Result<ProxyServer, NetError> {
        let ok = match self.kind {
            Kind::Http => !user.contains(':') && !user.chars().chain(password.chars()).any(char::is_control),
            Kind::Socks5 => (1..=255).contains(&user.len()) && password.len() <= 255,
        };
        if !ok {
            return Err(NetError::InvalidUrl("proxy: user name or password not usable".into()));
        }
        self.auth = Some((user.into(), password.into()));
        Ok(self)
    }

    /// Value of `Proxy-Authorization`.
    pub(crate) fn authorization(&self) -> Option<String> {
        let (u, p) = self.auth.as_ref().filter(|_| self.kind == Kind::Http)?;
        Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}"))))
    }

    /// The proxy itself as something to resolve.
    pub(crate) fn uri(&self) -> Option<Uri> {
        format!("http://{}:{}/", bracket(&self.host), self.port).parse().ok()
    }

    /// Whether plain requests to `uri` name the whole URL instead of using a tunnel.
    pub(crate) fn forwards(&self, uri: &Uri) -> bool {
        self.kind == Kind::Http && uri.scheme_str() == Some("http")
    }

    /// Asks the proxy at the other end of `stream` for a connection to the host of `uri`.
    pub(crate) fn tunnel(&self, stream: &TcpStream, uri: &Uri, budget: Option<Duration>) -> Result<(), NetError> {
        let port = uri.port_u16().unwrap_or(if uri.scheme_str() == Some("https") { 443 } else { 80 });
        let host = uri.host().unwrap_or("").trim_start_matches('[').trim_end_matches(']');
        let mut s = Timed { stream, deadline: Instant::now() + budget.unwrap_or(Duration::from_secs(30)) };
        let r = match self.kind {
            Kind::Http => self.connect(&mut s, host, port),
            Kind::Socks5 => self.socks5(&mut s, host, port),
        };
        let r = r.map_err(|e| match e.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => NetError::Timeout,
            io::ErrorKind::UnexpectedEof => NetError::Connect(format!("proxy {self} closed the connection")),
            _ => NetError::Connect(format!("proxy {self}: {e}")),
        });
        // What follows sets its own.
        let _ = stream.set_read_timeout(None).and_then(|()| stream.set_write_timeout(None));
        r
    }

    fn connect(&self, s: &mut Timed<'_>, host: &str, port: u16) -> io::Result<()> {
        let to = format!("{}:{port}", bracket(host));
        let auth = self.authorization().map_or(String::new(), |a| format!("Proxy-Authorization: {a}\r\n"));
        s.write_all(format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n{auth}\r\n").as_bytes())?;
        // Byte by byte what belongs to the head and no more: the rest is the tunnel's.
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() >= MAX_CONNECT_HEAD {
                return Err(other("its answer is too long"));
            }
            let mut b = [0; 512];
            let n = s.peek(&mut b)?;
            let mut take = 0;
            while take < n && !head.ends_with(b"\r\n\r\n") {
                head.push(b[take]);
                take += 1;
            }
            s.read_exact(&mut b[..take.max(1)])?;
        }
        let status = head.strip_prefix(b"HTTP/1.").and_then(|h| h.get(2..5)).and_then(|d| std::str::from_utf8(d).ok()?.parse::<u16>().ok());
        match status {
            Some(200..=299) => Ok(()),
            Some(407) => Err(other(AUTH_NEEDED)),
            Some(n) => Err(other(&format!("it refused to connect to {to} (status {n})"))),
            None => Err(other("it does not speak HTTP")),
        }
    }

    fn socks5(&self, s: &mut Timed<'_>, host: &str, port: u16) -> io::Result<()> {
        s.write_all(if self.auth.is_some() { &[5, 2, 0, 2] } else { &[5, 1, 0] })?;
        let mut r = [0; 2];
        s.read_exact(&mut r)?;
        match (r, &self.auth) {
            ([5, 0], _) => {}
            ([5, 2], Some((user, password))) => {
                let mut m = vec![1, user.len() as u8];
                m.extend_from_slice(user.as_bytes());
                m.push(password.len() as u8);
                m.extend_from_slice(password.as_bytes());
                s.write_all(&m)?;
                s.read_exact(&mut r)?;
                if r[1] != 0 {
                    return Err(other(AUTH_NEEDED));
                }
            }
            ([5, _], _) => return Err(other(AUTH_NEEDED)),
            _ => return Err(other("it does not speak SOCKS5")),
        }
        let mut m = vec![5, 1, 0];
        match host.parse::<IpAddr>() {
            Ok(IpAddr::V4(a)) => {
                m.push(1);
                m.extend_from_slice(&a.octets());
            }
            Ok(IpAddr::V6(a)) => {
                m.push(4);
                m.extend_from_slice(&a.octets());
            }
            Err(_) => {
                let n = u8::try_from(host.len()).ok().filter(|n| *n > 0).ok_or_else(|| other("the host name is too long"))?;
                m.extend_from_slice(&[3, n]);
                m.extend_from_slice(host.as_bytes());
            }
        }
        m.extend_from_slice(&port.to_be_bytes());
        s.write_all(&m)?;
        let mut r = [0; 4];
        s.read_exact(&mut r)?;
        if r[0] != 5 {
            return Err(other("it does not speak SOCKS5"));
        }
        let why = match r[1] {
            0 => {
                // The address it connected from, which nobody needs.
                let n = match r[3] {
                    1 => 4,
                    4 => 16,
                    3 => {
                        let mut n = [0];
                        s.read_exact(&mut n)?;
                        n[0] as usize
                    }
                    _ => return Err(other("it does not speak SOCKS5")),
                };
                return s.read_exact(&mut [0; 257][..n + 2]);
            }
            2 => "not allowed by its rules",
            3 => "network unreachable",
            4 => "host unreachable",
            5 => "connection refused",
            6 => "timed out",
            _ => "it could not connect",
        };
        Err(other(why))
    }
}

fn other(m: &str) -> io::Error {
    io::Error::other(m.to_string())
}

fn bracket(host: &str) -> String {
    if host.contains(':') { format!("[{host}]") } else { host.to_string() }
}

/// A socket on which everything together has to end by `deadline`.
struct Timed<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
}

impl Timed<'_> {
    fn left(&self) -> io::Result<Option<Duration>> {
        let d = self.deadline.saturating_duration_since(Instant::now());
        if d.is_zero() { Err(io::ErrorKind::TimedOut.into()) } else { Ok(Some(d)) }
    }
    fn write_all(&mut self, b: &[u8]) -> io::Result<()> {
        self.stream.set_write_timeout(self.left()?)?;
        (&mut &*self.stream).write_all(b)
    }
    fn read_exact(&mut self, mut b: &mut [u8]) -> io::Result<()> {
        while !b.is_empty() {
            self.stream.set_read_timeout(self.left()?)?;
            match (&mut &*self.stream).read(b) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => b = &mut b[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    fn peek(&mut self, b: &mut [u8]) -> io::Result<usize> {
        loop {
            self.stream.set_read_timeout(self.left()?)?;
            match self.stream.peek(b) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                r => return r,
            }
        }
    }
}

// ------------------------------------------------------------------ which proxy

/// The proxies of a client ([`ClientConfig::proxy`](crate::ClientConfig::proxy)): one for `http:`
/// and `ws:`, one for `https:` and `wss:`, and the hosts that are reached without. This machine
/// (`localhost`, 127.0.0.0/8, `::1`) is always reached directly.
///
/// The library asks no operating system for its settings; the caller reads them and passes them on.
///
/// ```
/// use lean_net::{ProxyConfig, ProxyServer};
/// # fn main() -> Result<(), lean_net::NetError> {
/// let server = ProxyServer::parse("proxy.example:3128")?.with_auth("me", "secret")?;
/// let proxy = ProxyConfig::new(Some(server.clone()), Some(server), "*.local, 169.254/16, intranet.example");
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyConfig {
    http: Choice,
    https: Choice,
    bypass: Vec<Rule>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Choice {
    #[default]
    Direct,
    Via(Arc<ProxyServer>),
    /// Configured, but not usable: requests fail instead of going around the proxy.
    Broken(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    host: HostRule,
    port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostRule {
    /// Names without a dot.
    Local,
    /// The name and everything below it.
    Domain(String),
    /// With `*` for any text.
    Glob(String),
    Net(IpAddr, u8),
}

impl ProxyConfig {
    /// No proxies.
    pub fn direct() -> ProxyConfig {
        ProxyConfig::default()
    }

    /// Whether there is none at all, not even one that cannot be used.
    pub fn is_direct(&self) -> bool {
        self.http == Choice::Direct && self.https == Choice::Direct
    }

    /// `no_proxy` lists what is reached directly, separated by commas, semicolons or spaces:
    /// `example.com` (with everything below it; `.example.com` and `*.example.com` mean the same),
    /// `10.0.0.0/8`, `169.254/16`, `192.168.1.7`, `[fe80::]/10`, `192.168.*`, `<local>` (names
    /// without a dot) and `*` (everything), each with an optional `:port`. What makes no sense is
    /// left out.
    pub fn new(http: Option<ProxyServer>, https: Option<ProxyServer>, no_proxy: &str) -> ProxyConfig {
        let choice = |p: Option<ProxyServer>| p.map_or(Choice::Direct, |p| Choice::Via(Arc::new(p)));
        ProxyConfig { http: choice(http), https: choice(https), bypass: rules(no_proxy) }
    }

    /// From the usual variables: `http_proxy`, `https_proxy`, `all_proxy` and `no_proxy`, in small
    /// letters first, then in capitals. `get` looks one up. If a proxy is set but cannot be used
    /// (see [`ProxyServer::parse`]), requests that need it fail; they do not go around it.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> ProxyConfig {
        let var = |n: &str| [n.to_string(), n.to_uppercase()].iter().find_map(|n| get(n).filter(|v| !v.trim().is_empty()));
        let choice = |n: &str| match var(n).or_else(|| var("all_proxy")).map(|v| ProxyServer::parse(&v)) {
            None => Choice::Direct,
            Some(Ok(p)) => Choice::Via(Arc::new(p)),
            Some(Err(e)) => Choice::Broken(e.to_string()),
        };
        ProxyConfig { http: choice("http_proxy"), https: choice("https_proxy"), bypass: rules(&var("no_proxy").unwrap_or_default()) }
    }

    /// The proxy for `uri` (`http` or `https`); `None`: none.
    pub(crate) fn route(&self, uri: &Uri) -> Result<Option<&Arc<ProxyServer>>, NetError> {
        let https = uri.scheme_str() == Some("https");
        let choice = if https { &self.https } else { &self.http };
        if *choice == Choice::Direct {
            return Ok(None);
        }
        let host = uri.host().unwrap_or("").trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
        let port = uri.port_u16().unwrap_or(if https { 443 } else { 80 });
        let ip = host.parse::<IpAddr>().ok().map(|a| a.to_canonical());
        if ip.is_some_and(|a| a.is_loopback()) || host == "localhost" || host.ends_with(".localhost") || self.bypass.iter().any(|r| r.matches(&host, ip, port)) {
            return Ok(None);
        }
        match choice {
            Choice::Via(p) => Ok(Some(p)),
            Choice::Broken(why) => Err(NetError::Connect(format!("no connection without the proxy, whose setting is not usable ({why})"))),
            Choice::Direct => Ok(None),
        }
    }
}

fn rules(list: &str) -> Vec<Rule> {
    list.split([',', ';']).flat_map(str::split_whitespace).filter_map(rule).collect()
}

fn rule(r: &str) -> Option<Rule> {
    let r = r.to_ascii_lowercase();
    if r == "<local>" {
        return Some(Rule { host: HostRule::Local, port: None });
    }
    // A colon is a port unless there are several (an address without brackets).
    let (host, port) = match r.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') || h.ends_with(']') => (h, Some(p.parse().ok()?)),
        _ => (r.as_str(), None),
    };
    let host = host.replace(['[', ']'], "");
    let (address, bits) = match host.split_once('/') {
        Some((a, b)) => (a, Some(b.parse::<u8>().ok()?)),
        None => (host.as_str(), None),
    };
    // `169.254/16`: the missing parts are zero.
    let padded = match (bits, address.split('.').count()) {
        (Some(_), n @ 1..=3) if !address.contains(':') => format!("{address}{}", ".0".repeat(4 - n)),
        _ => address.to_string(),
    };
    let host = match (padded.parse::<IpAddr>(), bits) {
        (Ok(a), b) => {
            let most = if a.is_ipv4() { 32 } else { 128 };
            HostRule::Net(a, b.unwrap_or(most).min(most))
        }
        (Err(_), Some(_)) => return None,
        (Err(_), None) => {
            let name = address.strip_prefix("*.").unwrap_or(address).trim_matches('.');
            match address {
                "*" => HostRule::Glob("*".into()),
                _ if name.is_empty() => return None,
                _ if name.contains('*') => HostRule::Glob(address.into()),
                _ => HostRule::Domain(name.into()),
            }
        }
    };
    Some(Rule { host, port })
}

impl Rule {
    fn matches(&self, host: &str, ip: Option<IpAddr>, port: u16) -> bool {
        self.port.is_none_or(|p| p == port)
            && match &self.host {
                HostRule::Local => ip.is_none() && !host.contains('.'),
                HostRule::Domain(d) => host.strip_suffix(d.as_str()).is_some_and(|rest| rest.is_empty() || rest.ends_with('.')),
                HostRule::Glob(g) => glob(g.as_bytes(), host.as_bytes()),
                HostRule::Net(net, bits) => match (net, ip) {
                    (IpAddr::V4(n), Some(IpAddr::V4(a))) => u32::from(*n).checked_shr(32 - u32::from(*bits)) == u32::from(a).checked_shr(32 - u32::from(*bits)),
                    (IpAddr::V6(n), Some(IpAddr::V6(a))) => u128::from(*n).checked_shr(128 - u32::from(*bits)) == u128::from(a).checked_shr(128 - u32::from(*bits)),
                    _ => false,
                },
            }
    }
}

fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t, mut back) = (0, 0, None);
    while t < text.len() {
        if pattern.get(p) == Some(&b'*') {
            back = Some((p, t));
            p += 1;
        } else if pattern.get(p) == Some(&text[t]) {
            (p, t) = (p + 1, t + 1);
        } else if let Some((star, from)) = back {
            back = Some((star, from + 1));
            (p, t) = (star + 1, from + 1);
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let p = |s: &str| ProxyServer::parse(s).map(|p| (p.to_string(), p.auth));
        assert_eq!(p("proxy:3128").unwrap(), ("http://proxy:3128".into(), None));
        assert_eq!(p("http://u%40x:p%3Aw@Proxy.Example").unwrap(), ("http://proxy.example:80".into(), Some(("u@x".into(), "p:w".into()))));
        assert_eq!(p("socks5h://[::1]").unwrap().0, "socks5://[::1]:1080");
        assert_eq!(p("socks5://10.0.0.1:9").unwrap().0, "socks5://10.0.0.1:9");
        for bad in ["https://p:1", "socks4://p:1", "", "http://", "p:99999", "http://a%0d:b@p", "file:///x"] {
            assert!(p(bad).is_err(), "{bad}");
        }
        let e = ProxyServer::parse("https://me:hunter2@p").unwrap_err().to_string();
        let shown = format!("{:?}", ProxyServer::parse("me:hunter2@p").unwrap());
        assert!(!e.contains("hunter2") && !shown.contains("hunter2"));
    }

    #[test]
    fn who_goes_around() {
        let list = "example.com, .dot.test *.star.test;10.0.0.0/8 169.254/16,192.168.1.7 192.0.2.* [fd00::]/8 ::ffff:9.9.9.9 port.test:8443 <local> :: /3 nonsense/x 1.2.3.4/99";
        let p = Some(ProxyServer::parse("p").unwrap());
        let c = ProxyConfig::new(p.clone(), p.clone(), list);
        let direct = |u: &str| c.route(&u.parse().unwrap()).unwrap().is_none();
        for u in [
            "http://example.com/", "https://a.EXAMPLE.com./", "http://dot.test/", "http://x.dot.test/", "http://star.test/", "http://y.star.test/", "http://10.255.0.1/",
            "http://169.254.7.7/", "http://192.168.1.7:81/", "http://192.0.2.55/", "http://[fd12::1]/", "https://port.test:8443/", "http://printer/", "http://localhost:1/",
            "http://a.localhost/", "http://127.8.8.8/", "http://[::1]/", "http://1.2.3.4/",
        ] {
            assert!(direct(u), "{u}");
        }
        for u in ["http://notexample.com/", "http://example.com.evil.test/", "http://11.0.0.1/", "http://192.168.1.8/", "http://[fe80::1]/", "https://port.test/", "http://10.0.0.1.nip.test/"] {
            assert!(!direct(u), "{u}");
        }
        let all = ProxyConfig::new(p.clone(), p, "*");
        assert!(all.route(&"http://a.b/".parse().unwrap()).unwrap().is_none());
        assert!(glob(b"a*b*c", b"axxbyyc") && !glob(b"a*b", b"axxc") && glob(b"*", b"") && !glob(b"", b"a"));
    }

    #[test]
    fn variables() {
        let vars = |v: &'static [(&str, &str)]| ProxyConfig::from_vars(move |n| v.iter().find(|(k, _)| *k == n).map(|(_, v)| v.to_string()));
        let show = |c: &ProxyConfig, u: &str| c.route(&u.parse().unwrap()).map(|p| p.map_or("-".into(), |p| p.to_string())).unwrap_or("broken".into());
        let c = vars(&[("http_proxy", "a:1"), ("HTTP_PROXY", "b:1"), ("ALL_PROXY", "socks5://s"), ("NO_PROXY", "x.test")]);
        assert_eq!((show(&c, "http://h.test/"), show(&c, "https://h.test/"), show(&c, "https://x.test/")), ("http://a:1".into(), "socks5://s:1080".into(), "-".into()));
        let c = vars(&[("https_proxy", "https://p:1")]);
        assert_eq!((show(&c, "http://h.test/"), show(&c, "https://h.test/"), show(&c, "https://localhost/")), ("-".into(), "broken".into(), "-".into()));
        assert_eq!(vars(&[("http_proxy", "")]), ProxyConfig::direct());
    }
}
