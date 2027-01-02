//! Match patterns: which addresses an extension means, such as `https://*.example.org/*`.

/// Letters of a pattern.
const MAX_LENGTH: usize = 2000;

/// A pattern that was read.
#[derive(Clone, Debug, PartialEq)]
pub struct Pattern {
    scheme: Scheme,
    host: Host,
    port: Option<u16>,
    path: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Scheme {
    Web,
    Http,
    Https,
}

#[derive(Clone, Debug, PartialEq)]
enum Host {
    Any,
    One(String),
    /// With all that end in it.
    Below(String),
}

/// The parts of an address as the browser writes them.
struct Address<'a> {
    https: bool,
    host: &'a str,
    port: Option<u16>,
    path: &'a str,
}

fn address(url: &str) -> Option<Address<'_>> {
    let (https, rest) = match url.strip_prefix("https://") {
        Some(rest) => (true, rest),
        None => (false, url.strip_prefix("http://")?),
    };
    let rest = rest.split('#').next()?;
    let (place, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let place = place.rsplit('@').next()?;
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let (host, port) = match place.rsplit_once(':') {
        Some((host, port)) if digits(port) => (host, Some(port.parse().ok()?)),
        _ => (place, None),
    };
    (!host.is_empty()).then_some(Address { https, host, port, path: if path.is_empty() { "/" } else { path } })
}

/// Whether a text fits a pattern in which `*` stands for anything. Takes time in proportion to the
/// product of the lengths at most.
pub fn fits(pattern: &str, text: &str) -> bool {
    fits_with(pattern, text, false)
}

/// The same where `?` stands for any one letter, as in `include_globs`.
pub fn fits_glob(pattern: &str, text: &str) -> bool {
    fits_with(pattern, text, true)
}

fn fits_with(pattern: &str, text: &str, one: bool) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut i, mut k) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while k < t.len() {
        if p.get(i) == Some(&b'*') {
            star = Some((i + 1, k));
            i += 1;
        } else if p.get(i).is_some() && (p.get(i) == t.get(k) || one && p.get(i) == Some(&b'?')) {
            (i, k) = (i + 1, k + 1);
        } else if let Some((after, from)) = star {
            star = Some((after, from + 1));
            (i, k) = (after, from + 1);
        } else {
            return false;
        }
    }
    p.get(i..).unwrap_or_default().iter().all(|b| *b == b'*')
}

impl Pattern {
    /// Reads a pattern. Those for anything but `http` and `https` are not taken.
    pub fn parse(text: &str) -> Option<Pattern> {
        if text.len() > MAX_LENGTH {
            return None;
        }
        if text == "<all_urls>" {
            return Some(Pattern { scheme: Scheme::Web, host: Host::Any, port: None, path: "/*".into() });
        }
        let (scheme, rest) = text.split_once("://")?;
        let scheme = match scheme {
            "*" => Scheme::Web,
            "http" => Scheme::Http,
            "https" => Scheme::Https,
            _ => return None,
        };
        let (place, path) = rest.split_at(rest.find('/')?);
        let (host, port) = match place.rsplit_once(':') {
            Some((host, "*")) => (host, None),
            Some((host, port)) if !port.contains(']') => (host, Some(port.parse().ok()?)),
            _ => (place, None),
        };
        let host = host.to_ascii_lowercase();
        let host = match host.strip_prefix("*.") {
            _ if host == "*" => Host::Any,
            Some(rest) if !rest.is_empty() && !rest.contains('*') => Host::Below(rest.to_owned()),
            None if !host.is_empty() && !host.contains('*') => Host::One(host),
            _ => return None,
        };
        Some(Pattern { scheme, host, port, path: path.to_owned() })
    }

    /// Whether it means this address, which has the form that the browser gives it.
    pub fn matches(&self, url: &str) -> bool {
        let Some(a) = address(url) else { return false };
        let scheme = match self.scheme {
            Scheme::Web => true,
            Scheme::Http => !a.https,
            Scheme::Https => a.https,
        };
        let usual = if a.https { 443 } else { 80 };
        scheme && self.port.is_none_or(|p| p == a.port.unwrap_or(usual)) && self.takes_host(a.host) && fits(&self.path, a.path)
    }

    /// The same for an origin with a slash, whatever way the pattern names.
    pub fn matches_origin(&self, origin: &str) -> bool {
        Pattern { path: "/*".into(), ..self.clone() }.matches(origin)
    }

    /// Whether this means all that the other one does.
    pub fn covers(&self, other: &Pattern) -> bool {
        let scheme = self.scheme == Scheme::Web || self.scheme == other.scheme;
        let host = match (&self.host, &other.host) {
            (Host::Any, _) => true,
            (Host::Below(all), Host::One(h) | Host::Below(h)) => h.strip_suffix(all.as_str()).is_some_and(|before| before.is_empty() || before.ends_with('.')),
            (Host::One(all), Host::One(h)) => all == h,
            _ => false,
        };
        // The rights to a site do not depend on the way.
        scheme && host && (self.port.is_none() || self.port == other.port)
    }

    fn takes_host(&self, host: &str) -> bool {
        match &self.host {
            Host::Any => true,
            Host::One(h) => h == host,
            Host::Below(h) => host.strip_suffix(h.as_str()).is_some_and(|before| before.is_empty() || before.ends_with('.')),
        }
    }

    /// Whether it means the hosts below that of [`Pattern::site`] too.
    pub fn is_below(&self) -> bool {
        matches!(self.host, Host::Below(_))
    }

    /// The host as the user reads it, or `None` for all sites.
    pub fn site(&self) -> Option<&str> {
        match &self.host {
            Host::Any => None,
            Host::One(h) | Host::Below(h) => Some(h),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_mean_what_they_say() {
        let is = |p: &str, url: &str| Pattern::parse(p).unwrap().matches(url);
        assert!(is("<all_urls>", "http://a.test"));
        assert!(!is("<all_urls>", "file:///x") && !is("<all_urls>", "about:settings"));
        assert!(is("*://*/*", "https://a.test:8443/x?y#z"));
        assert!(is("https://*.a.test/*", "https://a.test/") && is("https://*.a.test/*", "https://b.c.a.test/"));
        assert!(!is("https://*.a.test/*", "https://ba.test/") && !is("https://*.a.test/*", "http://a.test/"));
        assert!(!is("https://a.test/*", "https://a.test.evil.test/") && !is("https://a.test/*", "https://a.test@evil.test/"));
        assert!(!is("https://a.test/*", "https://evil.test/?https://a.test/") && !is("https://a.test/*", "https://evil.test?a.test/"));
        assert!(is("*://a.test/x*y", "http://a.test/xabcy") && !is("*://a.test/x*y", "http://a.test/xabc"));
        assert!(is("http://a.test:81/*", "http://a.test:81/") && !is("http://a.test:81/*", "http://a.test/"));
        assert!(is("http://localhost/*", "http://localhost:5000/") && is("https://a.test:443/*", "https://a.test/"));
        assert!(is("http://[::1]/*", "http://[::1]:80/"));
        for bad in ["", "*", "a.test", "https://a.test", "https://*a.test/*", "https://a.*/*", "file:///*", "https:///x", "https://a.test:x/*", "*://*./*"] {
            assert_eq!(Pattern::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn one_means_more_than_another() {
        let covers = |a: &str, b: &str| Pattern::parse(a).unwrap().covers(&Pattern::parse(b).unwrap());
        assert!(covers("<all_urls>", "http://a.test/*") && covers("*://*.a.test/*", "https://b.a.test/x") && covers("https://a.test/*", "https://a.test/*"));
        assert!(!covers("https://*/*", "http://a.test/*") && !covers("https://*/*", "*://a.test/*") && !covers("https://a.test/*", "https://*.a.test/*"));
        assert!(!covers("https://*.a.test/*", "https://ba.test/*") && !covers("https://a.test:81/*", "https://a.test/*"));
        assert!(Pattern::parse("https://a.test/x").unwrap().matches_origin("https://a.test/"));
    }

    #[test]
    fn stars_do_not_take_forever() {
        assert!(!fits(&"*a".repeat(900), &"a".repeat(800)));
        assert!(fits("a*b*c", "axxbyyc") && fits("*", "") && !fits("", "a") && fits("**", "x"));
    }
}
