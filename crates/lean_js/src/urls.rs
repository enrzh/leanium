//! `URL` as script sees it: parsing, and what its setters do.
//!
//! The setters put the new text together and parse it, rather than to change
//! a parsed URL in place: the crate's own can leave one behind whose parts do
//! not fit its text, and reading that panics. What the text would turn into
//! something else is refused or escaped before.

use std::borrow::Cow;
use std::fmt::Write;

use encoding_rs::{EncoderResult, Encoding};
use url::Url;

fn special(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp" | "file")
}

fn slash(c: char, special: bool) -> bool {
    c == '/' || special && c == '\\'
}

/// Parses `text`, against `base` if there is one.
pub(crate) fn parse(text: &str, base: Option<&str>) -> Option<Url> {
    match base {
        None => fit(Url::parse(text).ok()?),
        Some(base) => join(&Url::parse(base).ok()?, text),
    }
}

/// What the crate leaves undone.
fn fit(url: Url) -> Option<Url> {
    // The last space before a query or fragment is escaped, so that the path
    // stays what it is when they go.
    if url.cannot_be_a_base() && url.path().ends_with(' ') {
        let path = url.path();
        let parts = Parts::of(&url);
        let path = format!("{}%20", &path[..path.len() - 1]);
        return Parts { path, ..parts }.url();
    }
    Some(url)
}

/// `text` as a URL that may be relative to `base`.
pub(crate) fn join(base: &Url, text: &str) -> Option<Url> {
    if let Ok(url) = base.join(text) {
        return fit(url);
    }
    // More slashes than two start a host too.
    let start = text.trim_start_matches(|c: char| c <= ' ');
    let rest = start.trim_start_matches(|c| slash(c, true));
    let scheme = base.scheme();
    if start.len() - rest.len() < 2 || !special(scheme) || scheme == "file" {
        return None;
    }
    Url::parse(&format!("{scheme}://{rest}")).ok()
}

/// The same for a link or form of a document in another encoding than UTF-8:
/// the query is written in it (of `http`, `https`, `file` and `ftp` URLs).
pub(crate) fn join_in(base: Option<&Url>, text: &str, encoding: &'static Encoding) -> Option<Url> {
    fn query<'t>(text: &'t str, encoding: &'static Encoding) -> Cow<'t, [u8]> {
        let mut encoder = encoding.new_encoder();
        let (mut out, mut rest) = (Vec::with_capacity(text.len()), text);
        loop {
            out.reserve(rest.len() + 16);
            let (result, read) = encoder.encode_from_utf8_to_vec_without_replacement(rest, &mut out, true);
            rest = rest.get(read..).unwrap_or("");
            match result {
                EncoderResult::InputEmpty => return Cow::Owned(out),
                EncoderResult::OutputFull => {}
                // As `&#N;`, which the server can tell from text.
                EncoderResult::Unmappable(c) => out.extend(format!("%26%23{}%3B", c as u32).into_bytes()),
            }
        }
    }
    let encoding = encoding.output_encoding();
    let parsed = Url::options().base_url(base).encoding_override(Some(&|text| query(text, encoding))).parse(text);
    match parsed {
        Ok(url) => fit(url),
        Err(_) => join(base?, text),
    }
}

struct Parts {
    scheme: String,
    username: String,
    password: String,
    host: Option<String>,
    port: Option<u16>,
    path: String,
    query: Option<String>,
    fragment: Option<String>,
}

impl Parts {
    fn of(url: &Url) -> Parts {
        Parts {
            scheme: url.scheme().to_owned(),
            username: url.username().to_owned(),
            password: url.password().unwrap_or("").to_owned(),
            host: url
                .has_authority()
                .then(|| url.host_str().unwrap_or("").to_owned()),
            port: url.port(),
            path: url.path().to_owned(),
            query: url.query().map(str::to_owned),
            fragment: url.fragment().map(str::to_owned),
        }
    }

    /// Whether there may be a user or a port.
    fn may_have_user(&self) -> bool {
        self.host.as_deref().is_some_and(|h| !h.is_empty()) && self.scheme != "file"
    }

    fn url(&self) -> Option<Url> {
        let mut text = format!("{}:", self.scheme);
        match &self.host {
            Some(host) => {
                text.push_str("//");
                if !self.username.is_empty() || !self.password.is_empty() {
                    text.push_str(&self.username);
                    if !self.password.is_empty() {
                        text.push(':');
                        text.push_str(&self.password);
                    }
                    text.push('@');
                }
                text.push_str(host);
                if let Some(port) = self.port {
                    let _ = write!(text, ":{port}");
                }
            }
            None if self.path.starts_with("//") => text.push_str("/."),
            None => {}
        }
        text.push_str(&self.path);
        if let Some(query) = &self.query {
            text.push('?');
            text.push_str(query);
        }
        if let Some(fragment) = &self.fragment {
            text.push('#');
            text.push_str(fragment);
        }
        Url::parse(&text).ok()
    }
}

/// `text` with the characters for which `which` is true, and those the parser
/// would drop from the end, as `%XX`.
fn escape(text: &str, which: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c <= ' ' || c == '\x7f' || which(c) {
            let mut bytes = [0; 4];
            for byte in c.encode_utf8(&mut bytes).bytes() {
                let _ = write!(out, "%{byte:02X}");
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The URL after script has set a part of it to `value`; `None` if that
/// changes nothing.
pub(crate) fn set(url: &Url, part: &str, value: &str) -> Option<Url> {
    let mut parts = Parts::of(url);
    let is_special = special(&parts.scheme);
    // Nothing but the names and passwords keeps these.
    let clean: String = value
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    match part {
        "protocol" => {
            let scheme = clean.split(':').next()?.to_ascii_lowercase();
            let fits = scheme.starts_with(|c: char| c.is_ascii_lowercase())
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b));
            // Without a colon, there must not be anything after it.
            if !fits || special(&scheme) != is_special {
                return None;
            }
            let user = !parts.username.is_empty() || !parts.password.is_empty();
            if scheme == "file" && (user || parts.port.is_some())
                || parts.scheme == "file" && parts.host.as_deref().unwrap_or("").is_empty()
            {
                return None;
            }
            parts.scheme = scheme;
        }
        "username" | "password" => {
            if !parts.may_have_user() {
                return None;
            }
            let text = escape(value, |c| "/:;=@[\\]^|?`{}\"#<>'%".contains(c) && c != '%' && c != '\'' || !c.is_ascii());
            if part == "username" {
                parts.username = text;
            } else {
                parts.password = text;
            }
        }
        "host" | "hostname" => {
            if url.cannot_be_a_base() {
                return None;
            }
            let end = clean
                .find(|c| slash(c, is_special) || c == '?' || c == '#')
                .unwrap_or(clean.len());
            let text = &clean[..end];
            let mut bracket = false;
            let colon = text.find(|c| {
                bracket = c == '[' || bracket && c != ']';
                c == ':' && !bracket
            });
            let (host, port) = match colon {
                Some(at) => (&text[..at], Some(&text[at + 1..])),
                None => (text, None),
            };
            let file = parts.scheme == "file";
            // The parser would see a user, a drive or an end in these.
            // Only an opaque host may have other controls than these.
            let control = |c: char| c == ' ' || c == '\0' || is_special && c < ' ';
            if host.contains(|c: char| control(c) || "@/\\?#".contains(c) || file && c == '|')
                || port.is_some() && (file || host.is_empty() || part == "hostname")
            {
                return None;
            }
            let bound = !parts.username.is_empty() || !parts.password.is_empty() || parts.port.is_some();
            if host.is_empty() && (is_special && !file || bound) {
                return None;
            }
            parts.host = Some(if is_special { host.to_owned() } else { escape(host, |_| false) });
            // A port that is none leaves the old one, and the host changes.
            if let Some(port) = port.and_then(port_of) {
                parts.port = Some(port);
            }
        }
        "port" => {
            if !parts.may_have_user() {
                return None;
            }
            // Nothing but tabs and line breaks changes nothing.
            parts.port = if value.is_empty() {
                None
            } else if clean.is_empty() {
                return None;
            } else {
                Some(port_of(&clean)?)
            };
        }
        "pathname" => {
            if url.cannot_be_a_base() {
                return None;
            }
            let mut path = escape(&clean, |c| c == '?' || c == '#');
            let bare = path.is_empty() && !is_special && parts.host.is_some();
            if !bare && !path.starts_with(|c| slash(c, is_special)) {
                path.insert(0, '/');
            }
            parts.path = path;
        }
        "search" | "hash" => {
            let mark = if part == "search" { '?' } else { '#' };
            let text = clean.strip_prefix(mark).unwrap_or(&clean);
            let text = escape(text, |c| c == '#' && mark == '?');
            // For a lone mark, the part is there, and empty.
            let text = (!value.is_empty()).then_some(text);
            if mark == '?' {
                parts.query = text;
            } else {
                parts.fragment = text;
            }
        }
        _ => return None,
    }
    parts.url()
}

/// The digits that `text` starts with.
fn port_of(text: &str) -> Option<u16> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    // Leading zeros are of no matter, but would be too long for a number.
    let digits = text[..end].trim_start_matches('0');
    match digits {
        "" if end > 0 => Some(0),
        digits => digits.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setters() {
        for (url, part, value, wanted) in [
            ("https://example.net:8080/", "protocol", "http", "http://example.net:8080/"),
            ("http://example.net:443/", "protocol", "https:foo", "https://example.net/"),
            ("http://example.net", "protocol", "b", "http://example.net/"),
            ("file://localhost/", "protocol", "http", "file:///"),
            ("a://example.net", "protocol", "B+c", "b+c://example.net"),
            ("http://example.net/", "username", "a@b:c%d", "http://a%40b%3Ac%d@example.net/"),
            ("http://a:b@example.net/", "password", "", "http://a@example.net/"),
            ("http://a:b@example.net/", "host", "", "http://a:b@example.net/"),
            ("http://a:b@example.net/", "host", "x@y", "http://a:b@example.net/"),
            ("http://example.net:80/p", "host", "other:81/x", "http://other:81/p"),
            ("http://example.net:8/p", "host", "other:", "http://other:8/p"),
            ("http://example.net:8/p", "host", "other:65536", "http://other:8/p"),
            ("http://example.net:8/p", "hostname", "other:9", "http://example.net:8/p"),
            ("http://example.net/p", "host", "[::0:1]:3", "http://[::1]:3/p"),
            ("http://example.net/p", "host", "[::1", "http://example.net/p"),
            ("file:///p", "host", "C|", "file:///p"),
            ("file:///p", "host", "x:1", "file:///p"),
            ("file://x/p", "hostname", "localhost", "file:///p"),
            ("a://x/p", "hostname", "", "a:///p"),
            ("a:/p", "hostname", "h", "a://h/p"),
            ("mailto:me", "host", "h", "mailto:me"),
            ("http://example.net:8080", "port", "90x", "http://example.net:90/"),
            ("http://example.net:8080", "port", "x", "http://example.net:8080/"),
            ("http://example.net:8080", "port", "", "http://example.net/"),
            ("http://example.net:8080", "port", "0000000000080", "http://example.net/"),
            ("http://example.net:8080", "port", "0", "http://example.net:0/"),
            ("a:/", "pathname", "//p", "a:/.//p"),
            ("a://h/p", "pathname", "", "a://h"),
            ("http://h/p?q", "pathname", "?a#b ", "http://h/%3Fa%23b%20?q"),
            ("http://h/p?q", "search", "?a#b ", "http://h/p?a%23b%20"),
            ("http://h/p?q", "search", "?", "http://h/p?"),
            ("http://h/p?q#f", "search", "", "http://h/p#f"),
            ("http://h/p?q", "hash", "#a b", "http://h/p?q#a%20b"),
            ("data:a  #f", "hash", "", "data:a %20"),
            ("a://h:8/p", "port", "\n\t", "a://h:8/p"),
            ("a://h:8/", "host", "te\u{1f}st:9", "a://te%1Fst:9/"),
            ("a://h/", "hostname", "\u{1f}test", "a://%1Ftest/"),
            ("http://h/", "host", "te\u{1f}st", "http://h/"),
        ] {
            let url = parse(url, None).unwrap();
            let got = set(&url, part, value).unwrap_or(url);
            assert_eq!(got.as_str(), wanted, "{part} = {value:?}");
        }
        let joined = |text, base| parse(text, Some(base)).map(|u| u.to_string());
        assert_eq!(joined("///test", "http://a/b").as_deref(), Some("http://test/"));
        assert_eq!(joined("//", "http://a/b"), None);
        let opaque = joined("non-special:opaque  ?hi", "about:blank");
        assert_eq!(opaque.as_deref(), Some("non-special:opaque %20?hi"));
    }

    #[test]
    fn international_hosts() {
        for (host, wanted) in [
            ("fa\u{df}.de", Some("xn--fa-hia.de")),
            ("B\u{fc}cher.de", Some("xn--bcher-kva.de")),
            ("gOoGle.com", Some("google.com")),
            ("a\u{ad}b", Some("ab")),
            ("xn--a.\u{df}", None),
            ("\u{200d}.example", None),
        ] {
            let url = parse(&format!("https://{host}/x"), None);
            assert_eq!(url.as_ref().and_then(Url::host_str), wanted, "{host:?}");
        }
    }

    /// Of each group in `url/resources/IdnaTestV2.json` and `toascii.json` that
    /// `idna` refuses; the URL standard does not decode what is ASCII.
    #[test]
    fn hosts_in_ascii_only_become_lower_case() {
        for host in [
            "xn--a", "XN--A.De", "xn--", "xn--0.pt", "xn--0.com", "xn--ls8h=", "xn--ASCII-", "xn--unicode-.org",
            "xn--a.xn--zca", "xn--u-ccb", "xn--acom-0w1b", "xn--8i7caa", "a.b.xn--c-bcb.d", ".xn--ph4h", "xn--a.pt",
            "xn--zn7c.com", "14.xn--7hb713l3v90n.-", "xn--1ch", "xn--0ug.xn--hdh", "xn--ab-j1t", "xn--1ug.example",
            "xn--a-yoc", "xn--9ob.xn--4xa380e", "10.0.0.xN--pokxncvks", "r3---sn-4g5e6nez.a.test", "a_b.-c-.test",
            // A number beside a name from right to left.
            "123.xn--mgbh0fb.xn--wgbh1c",
        ] {
            let wanted = host.to_ascii_lowercase();
            let url = parse(&format!("https://{host}/x"), None).expect(host);
            assert_eq!(url.host_str(), Some(&*wanted), "{host}");
            // What is read again is the same place, and so is what a setter or a link makes.
            assert_eq!(Url::parse(url.as_str()).as_ref(), Ok(&url), "{host}");
            assert_eq!(join(&url, &format!("//{host}/x")).as_ref(), Some(&url), "{host}");
            let other = parse("https://a.test/x", None).unwrap();
            assert_eq!(set(&other, "hostname", host).as_ref(), Some(&url), "{host}");
        }
        // Escaped or not, what would end the host or is no text does not get in.
        for byte in (0..=b' ').chain(*b"#%/:<>?@[\\]^|\x7f") {
            for host in [format!("xn--a%{byte:02X}b.test"), format!("a%{byte:02X}b.test")] {
                assert_eq!(parse(&format!("https://{host}/x"), None), None, "{host}");
            }
        }
        for host in ["xn---%-u4o.xn--gff52t", "xn--a.1", "xn--a\u{fffd}", "xn--a.b\u{fc}", "xn--ASCII-.\u{df}"] {
            assert_eq!(parse(&format!("https://{host}/x"), None), None, "{host}");
        }
        for host in ["0x7F.1", "%30x7f.1", "\u{ff11}27.0.0.1"] {
            let url = parse(&format!("https://{host}/x"), None).expect(host);
            assert_eq!(url.host_str(), Some("127.0.0.1"), "{host}");
        }
    }

    #[test]
    fn names_as_people_write_them() {
        for (host, wanted) in [
            ("münchen.de", "xn--mnchen-3ya.de"),
            ("straße.de", "xn--strae-oqa.de"),
            ("中国.中国", "xn--fiqs8s.xn--fiqs8s"),
            ("台灣.tw", "xn--kpry57d.tw"),
            ("例え.テスト", "xn--r8jz45g.xn--zckzah"),
            ("한국.한국", "xn--3e0b707e.xn--3e0b707e"),
            ("пример.рф", "xn--e1afmkfd.xn--p1ai"),
            ("مثال.مصر", "xn--mgbh0fb.xn--wgbh1c"),
            ("ישראל.test", "xn--4dbrk0ce.test"),
            ("ไทย.ไทย", "xn--o3cw4h.xn--o3cw4h"),
            ("☕.example", "xn--53h.example"),
            ("i❤.ws", "xn--i-7iq.ws"),
            ("ελλάδα.gr", "xn--hxakic4aa.gr"),
        ] {
            let host_of = |host: &str| parse(&format!("https://{host}/"), None)?.host_str().map(str::to_owned);
            assert_eq!(host_of(host).as_deref(), Some(wanted), "{host}");
            assert_eq!(host_of(wanted).as_deref(), Some(wanted), "{host}");
        }
    }

    #[test]
    fn a_query_is_written_in_the_encoding_of_the_document() {
        let base = Url::parse("https://a.test/d/").unwrap();
        let to = |href, encoding| String::from(join_in(Some(&base), href, encoding).unwrap());
        assert_eq!(to("ä?ä&あ#ä", encoding_rs::WINDOWS_1252), "https://a.test/d/%C3%A4?%E4&%26%2312354%3B#%C3%A4");
        assert_eq!(to("?あ", encoding_rs::UTF_16LE), "https://a.test/d/?%E3%81%82");
        assert_eq!(to("?a %", encoding_rs::EUC_KR), "https://a.test/d/?a%20%");
        assert_eq!(to("?\u{e}A", encoding_rs::ISO_2022_JP), "https://a.test/d/?%26%2365533%3BA");
        let bare = join_in(None, "ws://h/?ä", encoding_rs::WINDOWS_1252).unwrap();
        assert_eq!(bare.as_str(), "ws://h/?%C3%A4");
    }

    /// Whatever is set to whatever: the parts must fit the text.
    #[test]
    fn no_setter_breaks_a_url() {
        let pieces = [
            "", "/", "//", "\\", ":", "@", "?", "#", " ", "\t", ".", "..", "/..//", "%", "%2e", "[", "]", "[::1]", "|",
            "C|", "C:", "a", "localhost", "80", "65536", "\0", "é", "\u{fffd}", "xn--", "1.2.3", "&", "'",
        ];
        let starts = [
            "http://u:p@h:1/a/b?q#f", "https://h", "file:///C:/x", "file://h/", "a://h", "a:/b", "a:/.//b", "a:b  #x",
            "a:///p", "a://u@h:4/p?", "javascript:1", "ws://[::1]:5/",
        ];
        let names = [
            "protocol", "username", "password", "host", "hostname", "port", "pathname", "search", "hash",
        ];
        let mut seed = 7u32;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % n
        };
        for round in 0..20_000 {
            let mut url = parse(starts[round % starts.len()], None).unwrap();
            for _ in 0..6 {
                let value: String = (0..next(4)).map(|_| pieces[next(pieces.len())]).collect();
                let part = names[next(names.len())];
                let Some(changed) = set(&url, part, &value) else { continue };
                let again = Url::parse(changed.as_str());
                assert_eq!(again.as_ref(), Ok(&changed), "{url} {part} {value:?}");
                url = changed;
            }
        }
    }
}
