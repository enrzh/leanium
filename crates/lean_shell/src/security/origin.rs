//! Origins and sites, after the HTML standard, and referrer policies.

use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use lean_net::registrable_domain;
use lean_style::Url;

/// A random number that stays the same while the process runs.
pub(super) fn process_number() -> u64 {
    static NUMBER: OnceLock<u64> = OnceLock::new();
    *NUMBER.get_or_init(|| RandomState::new().hash_one(std::process::id()))
}

/// Who a document or resource belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Origin {
    /// Of `http:` and `https:` URLs.
    Tuple {
        /// `http` or `https`.
        scheme: String,
        /// Host as serialised in the URL (lower case, IPv6 in brackets).
        host: String,
        /// The port, default ports included.
        port: u16,
    },
    /// Equal to nothing but itself: `data:` and `file:` documents, sandboxed ones.
    Opaque(u64),
}

impl Origin {
    /// The origin of a URL. Each call for a URL without one gives a new opaque origin.
    pub fn of(url: &Url) -> Origin {
        match (url.scheme(), url.host_str(), url.port_or_known_default()) {
            (scheme @ ("http" | "https"), Some(host), Some(port)) => Origin::Tuple {
                scheme: scheme.to_owned(),
                host: host.to_owned(),
                port,
            },
            _ => Origin::opaque(),
        }
    }

    /// A new opaque origin.
    pub fn opaque() -> Origin {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        // Caches on disk outlive the process, so the numbers differ next time.
        Origin::Opaque(process_number().wrapping_add(NEXT.fetch_add(1, Ordering::Relaxed)))
    }

    /// Whether this is an opaque origin.
    pub fn is_opaque(&self) -> bool {
        matches!(self, Origin::Opaque(_))
    }

    /// Whether a URL has this origin.
    pub fn is_origin_of(&self, url: &Url) -> bool {
        !self.is_opaque() && *self == Origin::of(url)
    }

    /// Same scheme and same registrable domain ("schemefully same site").
    pub fn same_site(&self, other: &Origin) -> bool {
        match (self, other) {
            (Origin::Tuple { scheme: a, .. }, Origin::Tuple { scheme: b, .. }) => {
                a == b && self.same_site_any_scheme(other)
            }
            _ => self == other,
        }
    }

    /// Same registrable domain, whatever the scheme. Hosts without one (addresses, public
    /// suffixes) are a site of their own.
    pub fn same_site_any_scheme(&self, other: &Origin) -> bool {
        match (self, other) {
            (Origin::Tuple { host: a, .. }, Origin::Tuple { host: b, .. }) => {
                a == b || registrable_domain(a).is_some_and(|d| registrable_domain(b) == Some(d))
            }
            _ => self == other,
        }
    }

    /// The site as text, to key caches with.
    pub(crate) fn site(&self) -> String {
        match self {
            Origin::Tuple { scheme, host, .. } => {
                format!("{scheme}://{}", registrable_domain(host).unwrap_or(host))
            }
            Origin::Opaque(n) => format!("opaque:{n}"),
        }
    }
}

/// The serialisation used in the `Origin` header: `null` for opaque origins.
impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Origin::Tuple { scheme, host, port } => {
                write!(f, "{scheme}://{host}")?;
                if (scheme.as_str(), *port) != ("http", 80) && (scheme.as_str(), *port) != ("https", 443) {
                    write!(f, ":{port}")?;
                }
                Ok(())
            }
            Origin::Opaque(_) => f.write_str("null"),
        }
    }
}

/// Whether what comes from a URL cannot have been changed on the way (Secure Contexts,
/// "potentially trustworthy").
pub(crate) fn is_trustworthy(url: &Url) -> bool {
    match url.scheme() {
        "https" | "wss" | "file" | "data" => true,
        _ => match url.host_str() {
            Some(h) if h.starts_with("127.") && h.parse::<std::net::Ipv4Addr>().is_ok() => true,
            Some(h) => h == "[::1]" || h == "localhost" || h.ends_with(".localhost"),
            None => false,
        },
    }
}

/// How much of the page's address the `Referer` header tells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)] // The names are those of the standard.
pub enum ReferrerPolicy {
    NoReferrer,
    NoReferrerWhenDowngrade,
    SameOrigin,
    Origin,
    StrictOrigin,
    OriginWhenCrossOrigin,
    #[default]
    StrictOriginWhenCrossOrigin,
    UnsafeUrl,
}

impl ReferrerPolicy {
    /// The last known policy in a `Referrer-Policy` value.
    pub fn parse(value: &str) -> Option<ReferrerPolicy> {
        use ReferrerPolicy::*;
        value.split(',').rev().find_map(|token| {
            Some(match token.trim().to_ascii_lowercase().as_str() {
                "no-referrer" => NoReferrer,
                "no-referrer-when-downgrade" => NoReferrerWhenDowngrade,
                "same-origin" => SameOrigin,
                "origin" => Origin,
                "strict-origin" => StrictOrigin,
                "origin-when-cross-origin" => OriginWhenCrossOrigin,
                "strict-origin-when-cross-origin" => StrictOriginWhenCrossOrigin,
                "unsafe-url" => UnsafeUrl,
                _ => return None,
            })
        })
    }

    /// The `Referer` header for a request from `page` to `target`. Never has a fragment or
    /// credentials.
    pub fn referer(self, page: &Url, target: &Url) -> Option<String> {
        self.reduce(page.clone(), target).map(String::from)
    }

    /// Fetch main fetch writes this result back to the request. A later
    /// redirect policy can only work with what the previous hop retained.
    pub(super) fn reduce(self, mut page: Url, target: &Url) -> Option<Url> {
        use ReferrerPolicy::*;
        if !matches!(page.scheme(), "http" | "https") {
            return None;
        }
        let from = self::Origin::of(&page);
        let same = from.is_origin_of(target);
        let downgrade = is_trustworthy(&page) && !is_trustworthy(target);
        let full = match self {
            NoReferrer => return None,
            SameOrigin if !same => return None,
            NoReferrerWhenDowngrade | StrictOrigin | StrictOriginWhenCrossOrigin if downgrade => {
                return None
            }
            Origin | StrictOrigin => false,
            OriginWhenCrossOrigin | StrictOriginWhenCrossOrigin => same,
            NoReferrerWhenDowngrade | SameOrigin | UnsafeUrl => true,
        };
        page.set_fragment(None);
        // These fail only for URLs without a host, which http(s) URLs have.
        let _ = page.set_username("");
        let _ = page.set_password(None);
        if !full || page.as_str().len() > 4096 {
            page.set_query(None);
            page.set_path("/");
        }
        Some(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn o(s: &str) -> Origin {
        Origin::of(&u(s))
    }

    #[test]
    fn origins_and_sites() {
        // a, b, same origin, same site, same site with any scheme
        let cases = [
            ("https://a.test/x", "https://a.test:443/y", true, true, true),
            ("https://a.test", "http://a.test", false, false, true),
            ("https://a.test", "https://a.test:8443", false, true, true),
            ("https://www.a.test", "https://img.a.test", false, true, true),
            ("https://a.test", "https://b.test", false, false, false),
            ("https://a.co.uk", "https://b.co.uk", false, false, false),
            ("https://a.github.io", "https://b.github.io", false, false, false),
            ("http://127.0.0.1:1", "http://127.0.0.1:2", false, true, true),
            ("http://127.0.0.1", "http://1.0.0.1", false, false, false),
            ("http://[::1]", "http://[::1]:81", false, true, true),
        ];
        for (a, b, origin, site, any) in cases {
            assert_eq!(o(a) == o(b), origin, "{a} {b}");
            assert_eq!(o(a).same_site(&o(b)), site, "{a} {b}");
            assert_eq!(o(a).same_site_any_scheme(&o(b)), any, "{a} {b}");
        }
        for opaque in ["data:text/html,x", "file:///tmp/x", "about:blank"] {
            let a = o(opaque);
            assert!(a.is_opaque() && a == a.clone() && a != o(opaque) && !a.is_origin_of(&u(opaque)));
            assert!(a.same_site(&a) && !a.same_site(&o("https://a.test")));
            assert_eq!(a.to_string(), "null");
        }
        assert_eq!(o("https://A.test:443/x").to_string(), "https://a.test");
        assert_eq!(o("http://[::1]:81/x").to_string(), "http://[::1]:81");
    }

    #[test]
    fn referrers() {
        let page = "https://u:p@a.test/dir?q=1#f";
        let full = Some("https://a.test/dir?q=1");
        let origin = Some("https://a.test/");
        // policy, to the same origin, cross-origin, https to http
        let cases = [
            ("", full, origin, None),
            ("bogus", full, origin, None),
            ("no-referrer", None, None, None),
            ("no-referrer-when-downgrade", full, full, None),
            ("same-origin", full, None, None),
            ("origin", origin, origin, origin),
            ("strict-origin", origin, origin, None),
            ("origin-when-cross-origin", full, origin, origin),
            ("unsafe-url", full, full, full),
            ("unsafe-url, no-referrer, future-policy", None, None, None),
        ];
        for (policy, same, cross, down) in cases {
            let p = ReferrerPolicy::parse(policy).unwrap_or_default();
            for (to, want) in [("https://a.test/z", same), ("https://b.test/", cross), ("http://b.test/", down)] {
                assert_eq!(p.referer(&u(page), &u(to)).as_deref(), want, "{policy} {to}");
            }
        }
        let p = ReferrerPolicy::UnsafeUrl;
        assert_eq!(p.referer(&u("file:///etc/x"), &u("https://a.test")), None);
        assert_eq!(p.referer(&u("data:,x"), &u("https://a.test")), None);
    }
}
