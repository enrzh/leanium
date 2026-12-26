//! Content Security Policy Level 3: parsing and matching.

use std::sync::Arc;

use lean_net::parse_content_type;
use lean_style::Url;

use super::integrity::{parse_integrity, Hash};
use super::origin::Origin;

/// What a policy is asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CspUse {
    /// Script elements and modules.
    Script,
    /// Event handler attributes.
    ScriptAttribute,
    /// `javascript:` URLs.
    JavascriptUrl,
    /// Style sheets and `<style>`.
    Style,
    /// `style` attributes.
    StyleAttribute,
    /// Images.
    Image,
    /// `<audio>` and `<video>`.
    Media,
    /// `fetch` and `XMLHttpRequest`.
    Connect,
    /// Fonts.
    Font,
    /// Plugins.
    Object,
    /// Nested documents.
    Frame,
    /// The script a worker consists of.
    Worker,
}

impl CspUse {
    /// The one that violations name, whichever has decided.
    pub(super) fn directive(self) -> &'static str {
        self.directives()[0]
    }

    /// The directives that govern it; the first one present decides.
    pub(super) fn directives(self) -> &'static [&'static str] {
        match self {
            CspUse::Script | CspUse::JavascriptUrl => &["script-src-elem", "script-src", "default-src"],
            CspUse::ScriptAttribute => &["script-src-attr", "script-src", "default-src"],
            CspUse::Style => &["style-src-elem", "style-src", "default-src"],
            CspUse::StyleAttribute => &["style-src-attr", "style-src", "default-src"],
            CspUse::Image => &["img-src", "default-src"],
            CspUse::Media => &["media-src", "default-src"],
            CspUse::Connect => &["connect-src", "default-src"],
            CspUse::Font => &["font-src", "default-src"],
            CspUse::Object => &["object-src", "default-src"],
            CspUse::Frame => &["frame-src", "child-src", "default-src"],
            CspUse::Worker => &["worker-src", "child-src", "script-src", "default-src"],
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Source {
    Any,
    SelfOrigin,
    Scheme(String),
    Host(HostSource),
    Nonce(String),
    Hash(Hash),
    UnsafeInline,
    UnsafeEval,
    WasmUnsafeEval,
    UnsafeHashes,
    StrictDynamic,
    /// Allows nothing.
    ReportSample,
}

#[derive(Clone, Debug, PartialEq)]
struct HostSource {
    scheme: Option<String>,
    /// Without the `*.` of a wildcard.
    host: String,
    subdomains: bool,
    /// `*` alone as host.
    any_host: bool,
    port: Option<String>,
    path: String,
}

/// One policy: directives by name with their sources.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Policy {
    /// As it was given.
    pub(super) text: Arc<str>,
    directives: Vec<(String, Vec<Source>)>,
    /// Only watched, not enforced.
    pub report_only: bool,
    /// Came from a `<meta>` element.
    pub from_meta: bool,
    upgrade: bool,
    /// The allowances of the `sandbox` directive, if there is one.
    sandbox: Option<Vec<String>>,
    /// `require-trusted-types-for 'script'`.
    needs_types: bool,
    /// What `trusted-types` has, if it is there.
    types: Option<Vec<String>>,
}

/// A request or element a policy decides about.
#[derive(Clone, Copy, Debug, Default)]
pub struct CspSubject<'a> {
    /// The `nonce` attribute.
    pub nonce: &'a str,
    /// The `integrity` attribute.
    pub integrity: &'a str,
    /// The element comes from the document, not from a script.
    pub parser_inserted: bool,
    /// The URL that was asked for, if the request was redirected; paths are then
    /// not compared.
    pub redirected_from: Option<&'a Url>,
    /// A style sheet wants it, which may be one that the page cannot read.
    pub of_sheet: bool,
}

impl Policy {
    /// Parses the value of a header (which may hold several policies) or a `<meta>` element.
    pub fn parse(value: &str, report_only: bool, from_meta: bool) -> Vec<Policy> {
        let parts = value.split(',').map(|part| {
            let mut policy = Policy { report_only, from_meta, text: part.trim().into(), ..Policy::default() };
            for directive in part.split(';') {
                let mut tokens = directive.split_ascii_whitespace();
                let Some(name) = tokens.next().map(str::to_ascii_lowercase) else { continue };
                if policy.directives.iter().any(|(n, _)| *n == name) {
                    continue; // The first one counts.
                }
                match name.as_str() {
                    "upgrade-insecure-requests" => policy.upgrade |= !report_only,
                    // Not allowed in `<meta>`.
                    "sandbox" if !from_meta && !report_only => {
                        policy.sandbox.get_or_insert(tokens.map(str::to_ascii_lowercase).collect());
                        continue;
                    }
                    // Their words are no sources.
                    "trusted-types" => {
                        policy.types = Some(tokens.by_ref().map(str::to_owned).collect());
                    }
                    "require-trusted-types-for" => {
                        policy.needs_types = tokens.by_ref().any(|t| t.eq_ignore_ascii_case("'script'"));
                    }
                    _ => {}
                }
                policy.directives.push((name, tokens.filter_map(parse_source).collect()));
            }
            policy
        });
        parts.filter(|p| !p.directives.is_empty() || p.sandbox.is_some()).collect()
    }

    /// Whether the directive that decides about source texts wants to have the
    /// start of those that it refuses.
    pub(super) fn wants_sample(&self, directives: &[&str]) -> bool {
        self.list(directives).is_some_and(|(_, sources)| sources.contains(&Source::ReportSample))
    }

    /// Whether text must be a trusted type to become script.
    pub(super) fn needs_trusted_types(&self) -> bool {
        self.needs_types
    }

    /// Whether script may make a policy for trusted types with this name;
    /// `again` if it has one already.
    pub(super) fn allows_trusted_policy(&self, name: &str, again: bool) -> bool {
        let Some(words) = &self.types else { return true };
        let has = |word: &str| words.iter().any(|w| w.eq_ignore_ascii_case(word));
        // 'none' says nothing beside other words, and is no name either.
        let named = words.iter().any(|w| w == "*" || (w == name && !w.starts_with('\'')));
        named && (!again || has("'allow-duplicates'"))
    }

    /// Whether `http:` sub-resources are fetched over `https:`.
    pub fn upgrades_requests(&self) -> bool {
        self.upgrade
    }

    /// Whether the policy gives the document an opaque origin.
    pub(crate) fn sandboxes(&self, allowance: &str) -> bool {
        self.sandbox.as_ref().is_some_and(|s| !s.iter().any(|a| a == allowance))
    }

    /// Whether there is a `sandbox` directive.
    pub(super) fn is_sandbox(&self) -> bool {
        self.sandbox.is_some()
    }

    /// The words of the `sandbox` directive.
    pub(super) fn sandbox_words(&self) -> Option<String> {
        self.sandbox.as_ref().map(|s| s.join(" "))
    }

    /// A policy of nothing but a `sandbox` directive with these words.
    pub(super) fn of_sandbox(words: &str) -> Policy {
        Policy { sandbox: Some(words.split_ascii_whitespace().map(str::to_ascii_lowercase).collect()), ..Policy::default() }
    }

    /// The `sandbox` directive alone.
    pub(super) fn only_sandbox(&self) -> Policy {
        Policy { sandbox: self.sandbox.clone(), ..Policy::default() }
    }

    /// Whether the document, whose origin is `own`, may be in one at `url`.
    /// `None` if the policy does not say (`frame-ancestors`).
    pub(super) fn allows_ancestor(&self, url: &Url, origin: &Origin, own: &Origin) -> Option<bool> {
        let (_, sources) = self.list(&["frame-ancestors"])?;
        // Only the origin is compared, and an opaque one is like no other.
        Some(!origin.is_opaque() && sources.iter().any(|s| s.matches(url, own, true)))
    }

    fn list(&self, names: &[&str]) -> Option<(&str, &[Source])> {
        names.iter().find_map(|name| {
            let found = self.directives.iter().find(|(n, _)| n == name)?;
            Some((found.0.as_str(), found.1.as_slice()))
        })
    }

    /// Whether a resource may be loaded. The error is the directive that forbids it.
    pub fn allows_url(&self, kind: CspUse, url: &Url, page: &Origin, subject: CspSubject) -> Result<(), String> {
        let Some((name, sources)) = self.list(kind.directives()) else { return Ok(()) };
        let by_url = || sources.iter().any(|s| s.matches(url, page, subject.redirected_from.is_some()));
        let ok = match kind {
            CspUse::Script => {
                has_nonce(sources, subject.nonce)
                    || has_hashes(sources, subject.integrity)
                    || if sources.contains(&Source::StrictDynamic) { !subject.parser_inserted } else { by_url() }
            }
            CspUse::Style => has_nonce(sources, subject.nonce) || by_url(),
            // Only then do the rules for scripts hold.
            CspUse::Worker if name == "script-src" && sources.contains(&Source::StrictDynamic) => !subject.parser_inserted,
            _ => by_url(),
        };
        ok.then_some(()).ok_or_else(|| name.to_owned())
    }

    /// Whether inline code, an event handler or inline style may be used.
    pub fn allows_inline(&self, kind: CspUse, nonce: &str, text: &str) -> Result<(), String> {
        let Some((name, sources)) = self.list(kind.directives()) else { return Ok(()) };
        let script = matches!(kind, CspUse::Script | CspUse::ScriptAttribute | CspUse::JavascriptUrl);
        let element = matches!(kind, CspUse::Script | CspUse::Style);
        // 'unsafe-inline' is for old browsers when something stricter is there too.
        let stricter = |s: &Source| {
            matches!(s, Source::Nonce(_) | Source::Hash(_)) || (script && *s == Source::StrictDynamic)
        };
        let all = sources.contains(&Source::UnsafeInline) && !sources.iter().any(stricter);
        let hashed = || {
            (element || sources.contains(&Source::UnsafeHashes))
                && sources.iter().any(|s| matches!(s, Source::Hash(h) if h.matches(text.as_bytes())))
        };
        let ok = all || (element && has_nonce(sources, nonce)) || hashed();
        ok.then_some(()).ok_or_else(|| name.to_owned())
    }

    /// Whether `eval`, `new Function` and timer strings may compile code.
    pub fn allows_eval(&self) -> bool {
        self.list(&["script-src", "default-src"])
            .is_none_or(|(_, sources)| sources.contains(&Source::UnsafeEval))
    }

    /// Whether WebAssembly may be compiled.
    pub fn allows_wasm(&self) -> bool {
        self.list(&["script-src", "default-src"]).is_none_or(|(_, sources)| {
            sources.iter().any(|s| matches!(s, Source::UnsafeEval | Source::WasmUnsafeEval))
        })
    }

    /// Whether `<base href>` may name this URL.
    pub fn allows_base(&self, url: &Url, page: &Origin) -> bool {
        self.list(&["base-uri"])
            .is_none_or(|(_, sources)| sources.iter().any(|s| s.matches(url, page, false)))
    }

    /// Whether a form may be sent to this URL. After a redirect paths do not
    /// count.
    pub fn allows_form_action(&self, url: &Url, page: &Origin, redirected: bool) -> bool {
        self.list(&["form-action"])
            .is_none_or(|(_, sources)| sources.iter().any(|s| s.matches(url, page, redirected)))
    }
}

fn has_nonce(sources: &[Source], nonce: &str) -> bool {
    !nonce.is_empty() && sources.iter().any(|s| matches!(s, Source::Nonce(n) if n == nonce))
}

/// Every hash of the `integrity` attribute is listed as a source.
fn has_hashes(sources: &[Source], integrity: &str) -> bool {
    if integrity.is_empty() {
        return false;
    }
    let hashes = parse_integrity(integrity);
    let listed = |h: &Hash| sources.iter().any(|s| matches!(s, Source::Hash(l) if l == h));
    !hashes.is_empty() && hashes.iter().all(listed)
}

/// Unknown sources match nothing and are dropped, `'none'` with them.
fn parse_source(token: &str) -> Option<Source> {
    if let Some(quoted) = token.strip_prefix('\'').and_then(|t| t.strip_suffix('\'')) {
        let lower = quoted.to_ascii_lowercase();
        return Some(match lower.as_str() {
            "self" => Source::SelfOrigin,
            "unsafe-inline" => Source::UnsafeInline,
            "unsafe-eval" => Source::UnsafeEval,
            "wasm-unsafe-eval" => Source::WasmUnsafeEval,
            "unsafe-hashes" => Source::UnsafeHashes,
            "strict-dynamic" => Source::StrictDynamic,
            "report-sample" => Source::ReportSample,
            _ if lower.starts_with("nonce-") && quoted.len() > 6 => Source::Nonce(quoted.get(6..)?.to_owned()),
            _ => Source::Hash(Hash::parse(quoted)?),
        });
    }
    if token == "*" {
        return Some(Source::Any);
    }
    let is_scheme = |s: &str| {
        s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
    };
    if let Some(scheme) = token.strip_suffix(':').filter(|s| is_scheme(s)) {
        return Some(Source::Scheme(scheme.to_ascii_lowercase()));
    }
    let (scheme, rest) = match token.split_once("://") {
        Some((scheme, rest)) if is_scheme(scheme) => (Some(scheme.to_ascii_lowercase()), rest),
        Some(_) => return None,
        None => (None, token),
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    // The brackets of an IPv6 address contain colons too.
    let split = authority.rfind(':').filter(|&i| !authority[i..].contains(']'));
    let (host, port) = match split {
        Some(i) => (&authority[..i], Some(authority[i + 1..].to_owned())),
        None => (authority, None),
    };
    let (host, subdomains) = match host.strip_prefix("*.") {
        Some(rest) => (rest, true),
        None => (host, false),
    };
    let any_host = host == "*" && !subdomains;
    let valid = |b: u8| b.is_ascii_alphanumeric() || b"-._[]:".contains(&b);
    if !any_host && (host.is_empty() || !host.bytes().all(valid)) {
        return None;
    }
    Some(Source::Host(HostSource {
        scheme,
        host: host.to_ascii_lowercase(),
        subdomains,
        any_host,
        port,
        path: path.split(['?', '#']).next().unwrap_or("").to_owned(),
    }))
}

/// A source with scheme `http` also stands for the secure variant, and either
/// for WebSockets.
fn scheme_matches(source: &str, actual: &str) -> bool {
    source == actual
        || matches!(
            (source, actual),
            ("http", "https" | "ws" | "wss") | ("https", "wss") | ("ws", "wss" | "http" | "https") | ("wss", "https")
        )
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        _ => None,
    }
}

impl Source {
    fn matches(&self, url: &Url, page: &Origin, redirected: bool) -> bool {
        match self {
            Source::Any => matches!(url.scheme(), "http" | "https" | "ws" | "wss"),
            Source::Scheme(s) => scheme_matches(s, url.scheme()),
            Source::Host(h) => h.matches(url, page, redirected),
            Source::SelfOrigin => {
                let Origin::Tuple { scheme, host, port } = page else { return false };
                let (Some(actual), Some(there)) = (url.port_or_known_default(), url.host_str()) else { return false };
                let to = url.scheme();
                let defaults = default_port(scheme) == Some(*port) && default_port(to) == Some(actual);
                host == there && scheme_matches(scheme, to) && (*port == actual || defaults)
            }
            _ => false,
        }
    }
}

impl HostSource {
    fn matches(&self, url: &Url, page: &Origin, redirected: bool) -> bool {
        let scheme = match (&self.scheme, page) {
            (Some(s), _) => s.as_str(),
            (None, Origin::Tuple { scheme, .. }) => scheme.as_str(),
            (None, Origin::Opaque(_)) => "http",
        };
        let Some(host) = url.host_str() else { return false };
        let host_ok = if self.any_host {
            true
        } else if self.subdomains {
            host.strip_suffix(self.host.as_str()).is_some_and(|h| h.ends_with('.') && h.len() > 1)
        } else {
            host == self.host
        };
        let actual = url.port_or_known_default();
        let port_ok = match self.port.as_deref() {
            Some("*") => true,
            Some(p) => {
                let wanted = p.parse::<u16>().ok();
                wanted.is_some() && (wanted == actual || (wanted == Some(80) && actual == Some(443)))
            }
            None => actual == default_port(url.scheme()),
        };
        scheme_matches(scheme, url.scheme()) && host_ok && port_ok && (redirected || self.path_matches(url.path()))
    }

    /// A path that ends in `/` stands for everything below it.
    fn path_matches(&self, path: &str) -> bool {
        if self.path.is_empty() {
            return true;
        }
        let decode = |s: &str| percent_decode(s.as_bytes());
        let (wanted, actual) = (decode(&self.path), decode(path));
        wanted == actual || (wanted.ends_with(b"/") && actual.starts_with(&wanted))
    }
}

fn percent_decode(bytes: &[u8]) -> Vec<u8> {
    let hex = |b: u8| char::from(b).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        let pair = (bytes.get(i + 1).copied().and_then(hex), bytes.get(i + 2).copied().and_then(hex));
        if let (b'%', (Some(hi), Some(lo))) = (b, pair) {
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(b);
            i += 1;
        }
    }
    out
}

/// The type a server declared, without parameters; `None` if it is missing or malformed.
pub(crate) fn declared_type(headers: &[(String, String)]) -> Option<String> {
    let value = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-type"))?;
    parse_content_type(&value.1).0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn policy(text: &str) -> Policy {
        Policy::parse(text, false, false).remove(0)
    }

    #[test]
    fn source_matching() {
        let page = Origin::of(&u("https://a.test/"));
        // sources, URL, allowed
        let cases = [
            ("'none'", "https://a.test/x", false),
            ("", "https://a.test/x", false),
            ("'self'", "https://a.test/x", true),
            ("'SELF'", "https://a.test/x", true),
            ("'self'", "http://a.test/x", false),
            ("'self'", "https://a.test:444/x", false),
            ("'self'", "https://b.a.test/x", false),
            ("'self'", "data:,x", false),
            ("*", "https://b.test/x", true),
            ("*", "http://b.test/x", true),
            ("*", "data:,x", false),
            ("data:", "data:,x", true),
            ("https:", "https://b.test", true),
            ("https:", "http://b.test", false),
            ("http:", "https://b.test", true),
            ("b.test", "https://b.test/x", true),
            ("b.test", "http://b.test/x", false), // takes the scheme of the page
            ("http://b.test", "https://b.test/x", true),
            ("b.test", "https://b.test:8443/x", false),
            ("b.test:8443", "https://b.test:8443/x", true),
            ("b.test:*", "https://b.test:8443/x", true),
            ("http://b.test:80", "https://b.test/x", true),
            ("b.test:99999", "https://b.test/x", false),
            ("*.b.test", "https://b.test/", false),
            ("*.b.test", "https://x.y.b.test/", true),
            ("*.b.test", "https://xb.test/", false),
            ("B.TEST", "https://b.test/", true),
            // No valid name to IDNA, but the same one in both places.
            ("XN--A.test", "https://xn--A.test/", true),
            ("xn--a.test", "https://xn--b.test/", false),
            ("b.test/dir/", "https://b.test/dir/x.js", true),
            ("b.test/dir/", "https://b.test/other/x.js", false),
            ("b.test/dir", "https://b.test/dir/x.js", false),
            ("b.test/x.js", "https://b.test/x.js?q=1", true),
            ("b.test/a%20b", "https://b.test/a%20b", true),
            ("b.test/", "https://b.test/any", true),
            ("[::1]:80", "https://[::1]/", true),
            ("https://*:444", "https://b.test:444/", true),
            ("'bogus' ;;; ://x : * a://", "https://b.test/", false),
            ("'nonce-' 'sha256-' 'nonce-é' é", "https://b.test/", false),
        ];
        for (sources, url, want) in cases {
            let p = policy(&format!("img-src {sources}"));
            let got = p.allows_url(CspUse::Image, &u(url), &page, CspSubject::default());
            assert_eq!(got.is_ok(), want, "{sources} against {url}");
        }
        // After a redirect the path is ignored, so that it does not leak.
        let p = policy("img-src b.test/dir/");
        let subject = CspSubject { redirected_from: Some(&u("https://b.test/")), ..CspSubject::default() };
        assert!(p.allows_url(CspUse::Image, &u("https://b.test/other"), &page, subject).is_ok());
        // An http page may load its own things over https, an opaque origin has no self.
        let p = policy("default-src 'self'");
        let http = Origin::of(&u("http://a.test/"));
        assert!(p.allows_url(CspUse::Font, &u("https://a.test/"), &http, CspSubject::default()).is_ok());
        assert!(p.allows_url(CspUse::Font, &u("https://a.test/"), &Origin::opaque(), CspSubject::default()).is_err());
    }

    #[test]
    fn fallback_chains() {
        let page = Origin::of(&u("https://a.test/"));
        let all = [
            CspUse::Script, CspUse::ScriptAttribute, CspUse::Style, CspUse::StyleAttribute, CspUse::Image,
            CspUse::Media, CspUse::Connect, CspUse::Font, CspUse::Object, CspUse::Frame, CspUse::Worker,
        ];
        for kind in all {
            for (i, name) in kind.directives().iter().enumerate() {
                let p = policy(&format!("{name} 'none'"));
                let r = p.allows_url(kind, &u("https://a.test/"), &page, CspSubject::default());
                assert_eq!(r, Err((*name).to_owned()), "{kind:?}");
                // A more specific directive wins, even if it comes later.
                if i > 0 {
                    let p = policy(&format!("{name} 'none'; {} *", kind.directives()[0]));
                    assert!(p.allows_url(kind, &u("https://a.test/"), &page, CspSubject::default()).is_ok());
                }
            }
            let p = policy("form-action 'none'");
            assert!(p.allows_url(kind, &u("https://x.test/"), &page, CspSubject::default()).is_ok());
        }
    }

    #[test]
    fn scripts() {
        let page = Origin::of(&u("https://a.test/"));
        let sha = "sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0="; // of "abc"
        let hash = format!("script-src '{sha}'");
        // policy, nonce, integrity, from the parser, allowed
        let cases = [
            ("script-src 'nonce-n1'", "n1", "", true, true),
            ("script-src 'nonce-n1'", "N1", "", true, false),
            ("script-src 'nonce-n1'", "", "", true, false),
            ("script-src 'nonce-n1' 'strict-dynamic' https:", "", "", true, false),
            ("script-src 'nonce-n1' 'strict-dynamic' https:", "", "", false, true),
            ("script-src 'nonce-n1' 'strict-dynamic'", "n1", "", true, true),
            ("script-src https:", "", "", true, true),
            (hash.as_str(), "", sha, true, true),
            (hash.as_str(), "", "sha256-abcd", true, false),
            (hash.as_str(), "", "", true, false),
        ];
        for (text, nonce, integrity, parser_inserted, want) in cases {
            let subject = CspSubject { nonce, integrity, parser_inserted, ..CspSubject::default() };
            let got = policy(text).allows_url(CspUse::Script, &u("https://b.test/x.js"), &page, subject);
            assert_eq!(got.is_ok(), want, "{text} {nonce} {integrity}");
        }

        use CspUse::*;
        let hashes = format!("script-src 'unsafe-hashes' '{sha}'");
        // policy, use, nonce, allowed for the text "abc"
        let cases = [
            ("script-src 'self'", Script, "", false),
            ("script-src 'unsafe-inline'", Script, "", true),
            ("script-src 'unsafe-inline'", ScriptAttribute, "", true),
            ("script-src 'unsafe-inline' 'nonce-x'", Script, "", false),
            ("script-src 'unsafe-inline' 'nonce-x'", Script, "x", true),
            ("script-src 'nonce-x'", ScriptAttribute, "x", false),
            ("script-src 'unsafe-inline' 'strict-dynamic'", Script, "", false),
            ("style-src 'unsafe-inline' 'strict-dynamic'", Style, "", true),
            (hash.as_str(), Script, "", true),
            (hash.as_str(), ScriptAttribute, "", false),
            (hashes.as_str(), ScriptAttribute, "", true),
            ("style-src 'self'", StyleAttribute, "", false),
            ("style-src-attr 'unsafe-inline'; style-src 'self'", StyleAttribute, "", true),
            ("style-src-attr 'unsafe-inline'; style-src 'self'", Style, "", false),
            ("img-src 'none'", Script, "", true),
        ];
        for (text, kind, nonce, want) in cases {
            assert_eq!(policy(text).allows_inline(kind, nonce, "abc").is_ok(), want, "{text} {kind:?}");
        }
    }

    #[test]
    fn trusted_types() {
        for (text, needs) in [
            ("require-trusted-types-for 'script'", true),
            ("Require-Trusted-Types-For x 'SCRIPT'", true),
            ("require-trusted-types-for", false),
            ("require-trusted-types-for script", false),
            ("require-trusted-types-for 'style'; require-trusted-types-for 'script'", false),
            ("trusted-types a", false),
        ] {
            assert_eq!(policy(text).needs_trusted_types(), needs, "{text}");
            assert!(Policy::parse(text, true, true)[0].needs_trusted_types() == needs, "{text}");
        }
        // The words, a name, and whether the first and a second one may be made.
        for (words, name, first, second) in [
            ("a b", "a", true, false),
            ("a b", "A", false, false),
            ("a b", "c", false, false),
            ("a 'allow-duplicates'", "a", true, true),
            ("a 'Allow-Duplicates'", "b", false, false),
            ("'allow-duplicates'", "a", false, false),
            ("'allow-duplicates'", "'allow-duplicates'", false, false),
            ("*", "a", true, false),
            ("* 'allow-duplicates'", "a", true, true),
            ("", "a", false, false),
            ("'none'", "a", false, false),
            ("'none'", "'none'", false, false),
            ("'none' a", "a", true, false),
            ("'none' *", "a", true, false),
            ("a; trusted-types *", "b", false, false),
        ] {
            let p = policy(&format!("trusted-types {words}"));
            assert_eq!((p.allows_trusted_policy(name, false), p.allows_trusted_policy(name, true)), (first, second), "{words} {name}");
        }
        assert!(policy("default-src 'none'").allows_trusted_policy("a", true));
    }

    #[test]
    fn other_directives_and_parsing() {
        for (text, want) in [
            ("script-src 'self'", false),
            ("default-src 'self'", false),
            ("script-src 'unsafe-eval'; default-src 'self'", true),
            ("img-src 'self'", true),
        ] {
            assert_eq!(policy(text).allows_eval(), want, "{text}");
        }
        let page = Origin::of(&u("https://a.test/"));
        assert!(!policy("base-uri 'none'").allows_base(&u("https://a.test/"), &page));
        assert!(policy("base-uri 'self'").allows_base(&u("https://a.test/x/"), &page));
        assert!(policy("default-src 'none'").allows_base(&u("https://b.test/"), &page));

        let form = |text: &str, url: &str, redirected| policy(text).allows_form_action(&u(url), &page, redirected);
        assert!(!form("form-action 'none'", "https://a.test/", false) && !form("form-action", "https://a.test/", false));
        assert!(form("form-action 'self'", "https://a.test/x", false) && !form("form-action 'self'", "https://b.test/", false));
        assert!(form("default-src 'none'", "https://b.test/", false), "default-src says nothing about forms");
        let path = "form-action https://b.test/pay";
        assert!(form(path, "https://b.test/pay", false) && !form(path, "https://b.test/x", false) && form(path, "https://b.test/x", true));

        let two = Policy::parse("img-src a.test, , script-src 'none';IMG-SRC *;img-src 'none'", false, false);
        assert_eq!(two.len(), 2);
        let any = |p: &Policy| p.allows_url(CspUse::Image, &u("https://z.test/"), &page, CspSubject::default()).is_ok();
        assert_eq!((any(&two[0]), any(&two[1])), (false, true));
        assert!(Policy::parse(" ; ,; ", false, false).is_empty());

        assert!(policy("upgrade-insecure-requests").upgrades_requests());
        assert!(!Policy::parse("upgrade-insecure-requests", true, false)[0].upgrades_requests());
        let boxed = policy("sandbox allow-scripts");
        assert!(boxed.sandboxes("allow-same-origin") && !boxed.sandboxes("allow-scripts"));
        assert!(Policy::parse("sandbox", false, true)[0..].iter().all(|p| !p.sandboxes("allow-scripts")));
        assert!(!policy("img-src *").sandboxes("allow-scripts"));
    }
}
