//! The blocking [`Client`].

use std::io::Read;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use url::Url;

use crate::cache::{freshness, Cache};
use crate::decode::{read_limited, wrap_decoders};
use crate::mime::{parse_content_type, sniff_mime};
use crate::NetError;

/// Maximum number of redirects followed per fetch.
pub const MAX_REDIRECTS: usize = 20;

/// Hook for a future cookie jar. The client calls [`CookieJar::cookies_for`] before
/// each HTTP(S) hop and [`CookieJar::store`] with every `Set-Cookie` value of each
/// response. No implementation ships yet; set [`ClientConfig::cookie_jar`] to plug one in.
pub trait CookieJar: Send + Sync {
    /// Value for the `Cookie` request header for `url`, if any.
    fn cookies_for(&self, url: &Url) -> Option<String>;
    /// Called with all `Set-Cookie` header values of a response received from `url`.
    fn store(&self, url: &Url, set_cookie: &[String]);
}

/// Client configuration.
#[derive(Clone)]
pub struct ClientConfig {
    /// Default `User-Agent` header.
    pub user_agent: String,
    /// Default `Accept` header.
    pub accept: String,
    /// Allow `file:` URLs.
    pub allow_file: bool,
    /// Cache byte budget; `0` disables the cache. Default 16 MB.
    pub cache_budget_bytes: usize,
    /// Timeout used when a request has none. Default 30 s; `None` means no timeout.
    pub default_timeout: Option<Duration>,
    /// Size limit used when a request has none. Default 256 MB.
    pub default_max_response_bytes: usize,
    /// Idle connections kept for reuse (total). Default 16.
    pub max_idle_connections: usize,
    /// Optional cookie jar hook (none by default).
    pub cookie_jar: Option<Arc<dyn CookieJar>>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        ClientConfig {
            user_agent: format!("Mozilla/5.0 (compatible; Leanium/{}; +https://leanium.invalid)", env!("CARGO_PKG_VERSION")),
            accept: "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".to_string(),
            allow_file: true,
            cache_budget_bytes: 16 * 1024 * 1024,
            default_timeout: Some(Duration::from_secs(30)),
            default_max_response_bytes: 256 * 1024 * 1024,
            max_idle_connections: 16,
            cookie_jar: None,
        }
    }
}

/// A fetch request.
#[derive(Debug, Clone)]
pub struct Request {
    /// Absolute URL.
    pub url: String,
    /// HTTP method, upper case (`GET`, `POST`, ...).
    pub method: String,
    /// Extra request headers (names are case-insensitive).
    pub headers: Vec<(String, String)>,
    /// Request body.
    pub body: Vec<u8>,
    /// Overall deadline including redirects and body; `None` uses the client default.
    pub timeout: Option<Duration>,
    /// Maximum decoded body size; `None` uses the client default.
    pub max_response_bytes: Option<usize>,
    /// Referring URL; sent as `Referer` (without fragment and credentials, never on https to http).
    pub referrer: Option<String>,
}

impl Request {
    /// A GET request for `url` with defaults.
    pub fn get(url: impl Into<String>) -> Self {
        Request {
            url: url.into(),
            method: "GET".into(),
            headers: Vec::new(),
            body: Vec::new(),
            timeout: None,
            max_response_bytes: None,
            referrer: None,
        }
    }
}

/// A completed response. Bodies are already content-decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// HTTP status (200 for `file:`, `data:`, `about:`).
    pub status: u16,
    /// Header names (lower case) and values. `content-encoding` and `content-length` are removed.
    pub headers: Vec<(String, String)>,
    /// Decoded body.
    pub body: Vec<u8>,
    /// URL after redirects.
    pub final_url: String,
    /// MIME essence, lower case; from `Content-Type` or sniffed.
    pub mime: String,
    /// Charset label from `Content-Type`, lower case.
    pub charset: Option<String>,
}

impl Response {
    /// First header value with this (case-insensitive) name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Blocking HTTP client. `Send + Sync`; share it through an `Arc` or a reference.
pub struct Client {
    agent: ureq::Agent,
    config: ClientConfig,
    cache: Mutex<Cache>,
}

impl Client {
    /// Create a client.
    pub fn new(config: ClientConfig) -> Client {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(provider)
            .root_certs(ureq::tls::RootCerts::WebPki)
            .build();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .tls_config(tls)
            .max_idle_connections(config.max_idle_connections)
            .max_idle_connections_per_host(config.max_idle_connections.min(6))
            .build()
            .into();
        let cache = Mutex::new(Cache::new(config.cache_budget_bytes));
        Client { agent, config, cache }
    }

    /// Bytes currently held by the response cache.
    pub fn memory_usage(&self) -> usize {
        self.cache().used()
    }

    /// Drop every cached response.
    pub fn clear_cache(&self) {
        self.cache().clear();
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Fetch a resource.
    pub fn fetch(&self, req: &Request) -> Result<Response, NetError> {
        let url = Url::parse(req.url.trim())
            .map_err(|e| NetError::InvalidUrl(format!("{}: {e}", req.url)))?;
        let limit = req.max_response_bytes.unwrap_or(self.config.default_max_response_bytes);
        match url.scheme() {
            "http" | "https" => self.fetch_http(req, url, limit),
            "data" => self.fetch_data(&url, limit),
            "about" => {
                if url.path() == "blank" {
                    Ok(Response {
                        status: 200,
                        headers: vec![("content-type".into(), "text/html;charset=utf-8".into())],
                        body: Vec::new(),
                        final_url: "about:blank".into(),
                        mime: "text/html".into(),
                        charset: Some("utf-8".into()),
                    })
                } else {
                    Err(NetError::UnsupportedScheme(format!("about:{}", url.path())))
                }
            }
            "file" => self.fetch_file(&url, limit),
            other => Err(NetError::UnsupportedScheme(other.to_string())),
        }
    }

    fn fetch_data(&self, url: &Url, limit: usize) -> Result<Response, NetError> {
        match crate::data::decode_data_url(url.as_str(), limit) {
            Ok(Some(d)) => Ok(Response {
                status: 200,
                headers: vec![(
                    "content-type".into(),
                    match &d.charset {
                        Some(c) => format!("{};charset={c}", d.mime),
                        None => d.mime.clone(),
                    },
                )],
                body: d.body,
                final_url: url.to_string(),
                mime: d.mime,
                charset: d.charset,
            }),
            Ok(None) => Err(NetError::InvalidUrl("malformed data: URL".into())),
            Err(limit) => Err(NetError::TooLarge { limit }),
        }
    }

    fn fetch_file(&self, url: &Url, limit: usize) -> Result<Response, NetError> {
        if !self.config.allow_file {
            return Err(NetError::UnsupportedScheme("file (disabled)".into()));
        }
        let path = url
            .to_file_path()
            .map_err(|_| NetError::InvalidUrl(format!("not a local file path: {url}")))?;
        let mut f = std::fs::File::open(&path).map_err(|e| NetError::Io(format!("{}: {e}", path.display())))?;
        let meta = f.metadata().map_err(|e| NetError::Io(e.to_string()))?;
        if meta.is_dir() {
            return Err(NetError::Io(format!("{} is a directory", path.display())));
        }
        if meta.len() > limit as u64 {
            return Err(NetError::TooLarge { limit });
        }
        let mut body = Vec::new();
        (&mut f)
            .take(limit as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|e| NetError::Io(e.to_string()))?;
        if body.len() > limit {
            return Err(NetError::TooLarge { limit });
        }
        let (mime, charset) = resolve_mime(None, &body, url.path());
        Ok(Response {
            status: 200,
            headers: Vec::new(),
            body,
            final_url: url.to_string(),
            mime,
            charset,
        })
    }

    fn fetch_http(&self, req: &Request, start: Url, limit: usize) -> Result<Response, NetError> {
        let method = req.method.to_ascii_uppercase();
        let cacheable_req = method == "GET"
            && req.body.is_empty()
            && !req.headers.iter().any(|(k, _)| {
                k.eq_ignore_ascii_case("authorization")
                    || k.eq_ignore_ascii_case("range")
                    || k.eq_ignore_ascii_case("cookie")
            })
            && self.config.cookie_jar.is_none();
        let cache_key = {
            let mut u = start.clone();
            u.set_fragment(None);
            u.to_string()
        };
        if cacheable_req {
            if let Some(mut r) = self.cache().get(&cache_key, Instant::now()) {
                if r.body.len() <= limit {
                    r.final_url = with_fragment_of(&r.final_url, &start);
                    return Ok(r);
                }
            }
        }

        let timeout = req.timeout.or(self.config.default_timeout);
        let deadline = timeout.map(|t| Instant::now() + t);

        let mut url = start;
        let mut method = method;
        let mut body: Vec<u8> = req.body.clone();
        let mut headers: Vec<(String, String)> = req.headers.clone();
        let mut redirects = 0usize;

        loop {
            let hop_timeout = match deadline {
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        return Err(NetError::Timeout);
                    }
                    Some(d - now)
                }
                None => None,
            };
            let (resp, set_cookies) =
                self.one_hop(&url, &method, &headers, &body, req.referrer.as_deref(), hop_timeout, limit)?;
            if let Some(jar) = &self.config.cookie_jar {
                if !set_cookies.is_empty() {
                    jar.store(&url, &set_cookies);
                }
            }
            let status = resp.status;
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = resp.header("location").map(str::to_owned) {
                    redirects += 1;
                    if redirects > MAX_REDIRECTS {
                        return Err(NetError::TooManyRedirects);
                    }
                    let next = url
                        .join(loc.trim())
                        .map_err(|e| NetError::InvalidUrl(format!("redirect target {loc:?}: {e}")))?;
                    if !matches!(next.scheme(), "http" | "https") {
                        return Err(NetError::UnsupportedScheme(next.scheme().to_string()));
                    }
                    // Method rewrite (Fetch standard, HTTP redirect fetch).
                    let to_get = (status == 303 && method != "GET" && method != "HEAD")
                        || (matches!(status, 301 | 302) && method == "POST");
                    if to_get {
                        method = "GET".into();
                        body.clear();
                        headers.retain(|(k, _)| {
                            !(k.eq_ignore_ascii_case("content-type")
                                || k.eq_ignore_ascii_case("content-length")
                                || k.eq_ignore_ascii_case("content-encoding")
                                || k.eq_ignore_ascii_case("content-language")
                                || k.eq_ignore_ascii_case("content-location"))
                        });
                    }
                    if next.origin() != url.origin() {
                        headers.retain(|(k, _)| {
                            !(k.eq_ignore_ascii_case("authorization")
                                || k.eq_ignore_ascii_case("cookie")
                                || k.eq_ignore_ascii_case("proxy-authorization"))
                        });
                    }
                    url = next;
                    continue;
                }
            }
            // Final response.
            if cacheable_req && status == 200 {
                if let Some(ttl) = freshness(&resp.headers, SystemTime::now()) {
                    self.cache().insert(&cache_key, resp.clone(), ttl, Instant::now());
                }
            }
            return Ok(resp);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn one_hop(
        &self,
        url: &Url,
        method: &str,
        extra: &[(String, String)],
        body: &[u8],
        referrer: Option<&str>,
        timeout: Option<Duration>,
        limit: usize,
    ) -> Result<(Response, Vec<String>), NetError> {
        let has = |name: &str| extra.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
        let mut b = ureq::http::Request::builder().method(method).uri(url.as_str());
        for (k, v) in extra {
            b = b.header(k.as_str(), v.as_str());
        }
        if !has("user-agent") {
            b = b.header("User-Agent", self.config.user_agent.as_str());
        }
        if !has("accept") {
            b = b.header("Accept", self.config.accept.as_str());
        }
        if !has("accept-encoding") {
            b = b.header("Accept-Encoding", "gzip, deflate, br");
        }
        if let Some(r) = referrer.and_then(|r| referrer_header(r, url)) {
            if !has("referer") {
                b = b.header("Referer", r);
            }
        }
        if let Some(jar) = &self.config.cookie_jar {
            if !has("cookie") {
                if let Some(c) = jar.cookies_for(url) {
                    b = b.header("Cookie", c);
                }
            }
        }
        // Bodiless methods send no body headers; POST/PUT/PATCH always send a sized body.
        let bodiless = body.is_empty() && matches!(method, "GET" | "HEAD" | "DELETE" | "OPTIONS");
        let response = if bodiless {
            let request = b
                .body(())
                .map_err(|e| NetError::InvalidUrl(format!("bad request: {e}")))?;
            let request = self.agent.configure_request(request).timeout_global(timeout).build();
            self.agent.run(request)
        } else {
            let request = b
                .body(body)
                .map_err(|e| NetError::InvalidUrl(format!("bad request: {e}")))?;
            let request = self.agent.configure_request(request).timeout_global(timeout).build();
            self.agent.run(request)
        }
        .map_err(|e| map_ureq_error(&e))?;

        let status = response.status().as_u16();
        let mut headers: Vec<(String, String)> = Vec::new();
        let mut set_cookies = Vec::new();
        for (name, value) in response.headers() {
            let v = String::from_utf8_lossy(value.as_bytes()).into_owned();
            if name.as_str() == "set-cookie" {
                set_cookies.push(v.clone());
            }
            headers.push((name.as_str().to_string(), v));
        }
        let get = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
        let encoding = get("content-encoding").unwrap_or_default();
        let identity = encoding.trim().is_empty() || encoding.trim().eq_ignore_ascii_case("identity");
        if identity {
            if let Some(len) = get("content-length").and_then(|l| l.trim().parse::<u64>().ok()) {
                if len > limit as u64 {
                    return Err(NetError::TooLarge { limit });
                }
            }
        }
        let is_redirect = matches!(status, 301 | 302 | 303 | 307 | 308) && get("location").is_some();
        let mut data = Vec::new();
        if method != "HEAD" && !is_redirect && status != 204 && status != 304 {
            let raw = response.into_body().into_with_config().limit(u64::MAX).reader();
            let mut r = wrap_decoders(Box::new(raw), &encoding)?;
            data = read_limited(&mut r, limit)?;
        }
        let content_type = get("content-type");
        headers.retain(|(k, _)| k != "content-encoding" && k != "content-length");
        let (mime, charset) = resolve_mime(content_type.as_deref(), &data, url.path());
        Ok((
            Response { status, headers, body: data, final_url: url.to_string(), mime, charset },
            set_cookies,
        ))
    }
}

fn with_fragment_of(final_url: &str, start: &Url) -> String {
    match (start.fragment(), Url::parse(final_url)) {
        (Some(f), Ok(mut u)) if u.fragment().is_none() => {
            u.set_fragment(Some(f));
            u.to_string()
        }
        _ => final_url.to_string(),
    }
}

/// Referer value: URL without fragment and credentials; omitted on https -> http.
fn referrer_header(referrer: &str, target: &Url) -> Option<String> {
    let mut r = Url::parse(referrer).ok()?;
    if !matches!(r.scheme(), "http" | "https") {
        return None;
    }
    if r.scheme() == "https" && target.scheme() == "http" {
        return None;
    }
    r.set_fragment(None);
    let _ = r.set_username("");
    let _ = r.set_password(None);
    Some(r.to_string())
}

/// Content-Type first, sniffing otherwise.
pub(crate) fn resolve_mime(content_type: Option<&str>, body: &[u8], path: &str) -> (String, Option<String>) {
    let (mime, charset) = content_type.map(parse_content_type).unwrap_or((None, None));
    match mime {
        Some(m) => (m, charset),
        None => (
            sniff_mime(body, path).unwrap_or("application/octet-stream").to_string(),
            charset,
        ),
    }
}

pub(crate) fn map_ureq_error(e: &ureq::Error) -> NetError {
    use ureq::Error as E;
    match e {
        E::Timeout(_) => NetError::Timeout,
        E::HostNotFound => NetError::Dns(e.to_string()),
        E::ConnectionFailed => NetError::Connect(e.to_string()),
        E::TooManyRedirects => NetError::TooManyRedirects,
        E::BadUri(s) => NetError::InvalidUrl(s.clone()),
        E::Tls(_) => NetError::Tls(e.to_string()),
        E::Io(io) => {
            use std::io::ErrorKind as K;
            let lower = io.to_string().to_ascii_lowercase();
            match io.kind() {
                K::TimedOut | K::WouldBlock => NetError::Timeout,
                _ if lower.contains("certificate") || lower.contains("handshake") => NetError::Tls(io.to_string()),
                K::InvalidData | K::UnexpectedEof => NetError::Protocol(io.to_string()),
                _ => {
                    let msg = io.to_string();
                    let l = msg.to_ascii_lowercase();
                    if l.contains("certificate") {
                        NetError::Tls(msg)
                    } else if l.contains("lookup address") || l.contains("not known") || l.contains("resolve") {
                        NetError::Dns(msg)
                    } else {
                        NetError::Connect(msg)
                    }
                }
            }
        }
        other => {
            let msg = other.to_string();
            let l = msg.to_ascii_lowercase();
            if l.contains("certificate") || l.contains("tls") || l.contains("pki") || l.contains("rustls") || l.contains("handshake") {
                NetError::Tls(msg)
            } else {
                NetError::Protocol(msg)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_is_send_sync() {
        fn is<T: Send + Sync>() {}
        is::<Client>();
    }

    #[test]
    fn referrer_rules() {
        let t = Url::parse("http://b/").unwrap();
        assert_eq!(referrer_header("http://u:p@a/x?y#f", &t).as_deref(), Some("http://a/x?y"));
        assert_eq!(referrer_header("https://a/", &t), None);
        assert_eq!(referrer_header("data:,x", &t), None);
    }

    #[test]
    fn mime_resolution() {
        assert_eq!(resolve_mime(Some("text/html; charset=GBK"), b"", "/").0, "text/html");
        assert_eq!(resolve_mime(Some("bogus"), b"<html>", "/").0, "text/html");
        assert_eq!(resolve_mime(None, b"zz", "/a.css").0, "text/css");
        assert_eq!(resolve_mime(None, b"\x00\x01", "/a").0, "application/octet-stream");
    }
}
