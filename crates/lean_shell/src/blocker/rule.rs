//! One line of a filter list. What is not understood is left out as a whole: a rule that is
//! only half understood would refuse too much or too little.

/// It lets through what other rules refuse.
pub(super) const ALLOW: u16 = 1;
/// No exception counts against it.
pub(super) const IMPORTANT: u16 = 2;
/// `||`: the pattern begins at a label of the host.
pub(super) const HOST: u16 = 4;
/// `|` in front: it begins with the address.
pub(super) const START: u16 = 8;
/// `|` behind: it ends with the address.
pub(super) const END: u16 = 16;
/// Only for requests to other sites.
pub(super) const THIRD: u16 = 32;
/// Only for those to the site of the document.
pub(super) const FIRST: u16 = 64;
/// Capital letters count.
pub(super) const CASE: u16 = 128;
/// It is a selector of what is hidden.
pub(super) const HIDE: u16 = 256;
/// It is one of what is not hidden after all.
pub(super) const UNHIDE: u16 = 512;
/// It holds for some documents only, by their hosts.
pub(super) const DOMAINS: u16 = 1024;
/// A selector that holds on every site but some.
pub(super) const GENERIC: u16 = 2048;

/// What a request is for, one bit each.
pub(super) const SCRIPT: u16 = 1;
pub(super) const IMAGE: u16 = 2;
pub(super) const STYLE: u16 = 4;
pub(super) const FONT: u16 = 8;
pub(super) const MEDIA: u16 = 16;
pub(super) const OBJECT: u16 = 32;
pub(super) const XHR: u16 = 64;
pub(super) const SOCKET: u16 = 128;
pub(super) const PING: u16 = 256;
pub(super) const FRAME: u16 = 512;
pub(super) const OTHER: u16 = 1024;
/// All of these.
pub(super) const REQUESTS: u16 = 0x7ff;
/// What an exception can say of a whole document: nothing is refused in it, nothing is hidden,
/// none of the general selectors hold, or none of those for its site.
pub(super) const DOCUMENT: u16 = 0x800;
pub(super) const NO_HIDING: u16 = 0x1000;
pub(super) const NO_GENERIC: u16 = 0x2000;
pub(super) const NO_SPECIFIC: u16 = 0x4000;
pub(super) const OF_PAGES: u16 = DOCUMENT | NO_HIDING | NO_GENERIC | NO_SPECIFIC;

const MAX_LINE: usize = 64 << 10;
const MAX_PATTERN: usize = 1024;
const MAX_SELECTOR: usize = 1024;
/// Sites that one rule can name.
const MAX_DOMAINS: usize = 8192;

/// A rule for requests.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Net {
    pub flags: u16,
    pub kinds: u16,
    /// In small letters unless they count, with `*` and `^`.
    pub pattern: String,
    /// See [`domain`], sorted.
    pub domains: Vec<u32>,
}

/// A selector to hide, or not to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Hide<'a> {
    pub not: bool,
    pub selector: &'a str,
    /// See [`domain`], sorted.
    pub domains: Vec<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Line<'a> {
    /// A comment, or nothing.
    Nothing,
    /// A rule that is not understood.
    Left,
    Net(Net),
    /// It takes the same rule out.
    Bad(Net),
    Hide(Hide<'a>),
}

/// 32 bits for a text; `kind` keeps texts of different kinds apart.
pub(super) fn hash(kind: u8, text: &str) -> u32 {
    let step = |h: u32, b: u8| (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
    let mut h = text.bytes().fold(step(0x811c_9dc5, kind), step);
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ h >> 16
}

/// The number for a host in the list of a rule. The last bit says that the rule does not hold
/// there.
pub(super) fn domain(host: &str, not: bool) -> u32 {
    hash(b'd', host) & !1 | u32::from(not)
}

/// The host and those above it, the longest first.
pub(super) fn hosts_above(host: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(host).filter(|h| !h.is_empty()), |h| h.split_once('.').map(|(_, rest)| rest)).take(16)
}

fn is_host(text: &str) -> bool {
    let label = |l: &str| !l.is_empty() && l.len() < 64 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    text.len() < 254 && text.split('.').all(label)
}

/// `a.com` alone in a line means the host, not any address with these letters in it.
fn is_name(text: &str) -> bool {
    const FILES: [&str; 14] = ["js", "css", "php", "html", "htm", "gif", "png", "jpg", "jpeg", "webp", "svg", "swf", "asp", "aspx"];
    let last = text.rsplit_once('.').map(|(_, last)| last);
    is_host(text) && last.is_some_and(|l| l.len() > 1 && l.bytes().all(|b| b.is_ascii_alphabetic()) && !FILES.contains(&l))
}

/// The hosts in the list of a rule. `None` if one of them is not understood.
fn domains<'a>(all: impl Iterator<Item = &'a str>) -> Option<Vec<u32>> {
    let mut out = Vec::new();
    for one in all.map(str::trim) {
        let (not, name) = one.strip_prefix('~').map_or((false, one), |name| (true, name));
        let name = name.to_ascii_lowercase();
        if !is_host(&name) || out.len() >= MAX_DOMAINS {
            return None;
        }
        out.push(domain(&name, not));
    }
    out.sort_unstable();
    out.dedup();
    Some(out)
}

pub(super) fn read(line: &str) -> Line<'_> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('!') || line.starts_with('[') && line.ends_with(']') {
        return Line::Nothing;
    }
    if line.len() > MAX_LINE {
        return Line::Left;
    }
    if let Some((sites, mark, selector)) = selector_of(line) {
        return hiding(sites, mark, selector);
    }
    if line.starts_with('#') {
        // As in files of hosts.
        return Line::Nothing;
    }
    request(line)
}

/// The parts of a rule with a selector: the sites, what stands between the two `#`, and what
/// follows.
fn selector_of(line: &str) -> Option<(&str, &str, &str)> {
    for (at, _) in line.match_indices('#').take(4) {
        let rest = &line[at + 1..];
        let Some(end) = rest.find(|c| !matches!(c, '@' | '?' | '$' | '%')) else { continue };
        if end > 3 || !rest[end..].starts_with('#') {
            continue;
        }
        let sites = &line[..at];
        // An address can have such signs, too.
        let good = |c: char| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ',' | '~' | '*' | ' ');
        return sites.chars().all(good).then_some((sites, &rest[..end], &rest[end + 1..]));
    }
    None
}

fn hiding<'a>(sites: &str, mark: &str, selector: &'a str) -> Line<'a> {
    let not = match mark {
        "" => false,
        "@" => true,
        _ => return Line::Left,
    };
    let selector = selector.trim();
    if !is_safe(selector) {
        return Line::Left;
    }
    let sites = sites.trim();
    if matches!(sites, "" | "*") {
        return Line::Hide(Hide { not, selector, domains: Vec::new() });
    }
    // Of `a.com,b.*` the first one is still of use, but a site that is left out must not be lost.
    let known = |s: &&str| s.trim().starts_with('~') || is_host(s.trim());
    let domains = domains(sites.split(',').filter(known)).filter(|d| !d.is_empty());
    domains.map_or(Line::Left, |domains| Line::Hide(Hide { not, selector, domains }))
}

/// Whether a selector stays one wherever it is put in a style sheet, and is none that only
/// blockers with scripts understand.
fn is_safe(selector: &str) -> bool {
    const OTHERS: [&str; 17] = [
        ":-abp-", ":has-text(", ":contains(", ":matches-", ":min-text-length(", ":others(", ":upward(", ":nth-ancestor(", ":watch-attr", ":xpath(",
        ":remove", ":style(", ":if(", ":if-not(", ":shadow(", "/*", "*/",
    ];
    if selector.is_empty() || selector.len() > MAX_SELECTOR || selector.starts_with(['@', '^', '+']) || OTHERS.iter().any(|o| selector.contains(o)) {
        return false;
    }
    let mut open: Vec<u8> = Vec::new();
    let mut quote = None;
    let mut bytes = selector.bytes();
    while let Some(b) = bytes.next() {
        match b {
            0..=31 | 127 | b'{' | b'}' => return false,
            b'\\' => match bytes.next() {
                Some(next) if next >= b' ' => {}
                _ => return false,
            },
            _ if quote.is_some() => quote = quote.filter(|q| *q != b),
            b';' => return false,
            b'"' | b'\'' => quote = Some(b),
            b'(' => open.push(b')'),
            b'[' => open.push(b']'),
            b')' | b']' if open.pop() != Some(b) => return false,
            _ => {}
        }
        if open.len() > 16 {
            return false;
        }
    }
    open.is_empty() && quote.is_none()
}

fn request(line: &str) -> Line<'_> {
    let (allow, rest) = line.strip_prefix("@@").map_or((false, line), |rest| (true, rest));
    if let Some((address, host)) = rest.split_once(char::is_whitespace).filter(|_| !allow) {
        // A line of a file of hosts.
        let host = host.split('#').next().unwrap_or("").trim().to_ascii_lowercase();
        return match address {
            "0.0.0.0" | "127.0.0.1" | "::" | "::1" if is_name(&host) => {
                Line::Net(Net { flags: HOST, kinds: REQUESTS, pattern: host + "^", domains: Vec::new() })
            }
            "0.0.0.0" | "127.0.0.1" | "255.255.255.255" | "::" | "::1" | "fe80::1%lo0" | "ff00::0" | "ff02::1" | "ff02::2" => Line::Nothing,
            _ => Line::Left,
        };
    }
    if rest.contains(char::is_whitespace) {
        return Line::Left;
    }
    let looks = |o: &str| !o.is_empty() && o.bytes().all(|b| b.is_ascii_alphanumeric() || b"~=,|._*-".contains(&b));
    let (pattern, options) = match rest.rsplit_once('$') {
        Some((pattern, options)) if looks(options) => (pattern, options),
        // Options that are not known, or a part of the address.
        Some((_, options)) if options.contains('=') && !options.contains(['/', '&', '?']) => return Line::Left,
        _ => (rest, ""),
    };
    if pattern.len() > 1 && pattern.starts_with('/') && pattern.ends_with('/') {
        // A regular expression.
        return Line::Left;
    }
    let Some(o) = read_options(options, allow) else { return Line::Left };
    let mut flags = o.flags | if allow { ALLOW } else { 0 };
    let mut p = pattern;
    if let Some(rest) = p.strip_prefix("||") {
        (p, flags) = (rest, flags | HOST);
    } else if let Some(rest) = p.strip_prefix('|') {
        (p, flags) = (rest, flags | START);
    }
    if let Some(rest) = p.strip_suffix('|') {
        (p, flags) = (rest, flags | END);
    }
    if p.starts_with('*') {
        flags &= !(HOST | START);
    }
    if p.ends_with('*') {
        flags &= !END;
    }
    let p = p.trim_matches('*');
    if p.len() > MAX_PATTERN || !p.is_ascii() {
        return Line::Left;
    }
    let mut pattern = String::with_capacity(p.len() + 1);
    for c in p.chars().filter(|c| !c.is_ascii_control()) {
        if c != '*' || !pattern.ends_with('*') {
            pattern.push(if o.flags & CASE != 0 { c } else { c.to_ascii_lowercase() });
        }
    }
    if flags & (HOST | START | END) == 0 && is_name(&pattern) {
        flags |= HOST;
        pattern.push('^');
    }
    // One that holds for every address has to name the sites that it is for.
    let everything = pattern.bytes().all(|b| matches!(b, b'^' | b'*' | b'.' | b'/' | b':')) || matches!(pattern.as_str(), "http://" | "https://" | "http" | "https");
    if everything && o.domains.iter().all(|d| d & 1 != 0) {
        return Line::Left;
    }
    if !o.domains.is_empty() {
        flags |= DOMAINS;
    }
    let net = Net { flags, kinds: o.kinds, pattern, domains: o.domains };
    if o.bad { Line::Bad(net) } else { Line::Net(net) }
}

struct Options {
    flags: u16,
    kinds: u16,
    domains: Vec<u32>,
    bad: bool,
}

fn read_options(text: &str, allow: bool) -> Option<Options> {
    let mut out = Options { flags: 0, kinds: 0, domains: Vec::new(), bad: false };
    let (mut on, mut off, mut popups) = (0u16, 0u16, false);
    for option in text.split(',').filter(|o| !o.is_empty()) {
        let (not, option) = option.strip_prefix('~').map_or((false, option), |o| (true, o));
        let (name, value) = option.split_once('=').map_or((option, None), |(n, v)| (n, Some(v)));
        let name = name.to_ascii_lowercase();
        if value.is_some() != matches!(name.as_str(), "domain" | "from") {
            return None;
        }
        let kind = match name.as_str() {
            "script" => SCRIPT,
            "image" => IMAGE,
            "stylesheet" | "css" => STYLE,
            "font" => FONT,
            "media" => MEDIA,
            "object" | "object-subrequest" => OBJECT,
            "xmlhttprequest" | "xhr" => XHR,
            "websocket" => SOCKET,
            "ping" | "beacon" => PING,
            "subdocument" | "frame" => FRAME,
            "other" => OTHER,
            "all" if !not => REQUESTS,
            "document" | "doc" => DOCUMENT,
            "elemhide" | "ehide" => NO_HIDING,
            "generichide" | "ghide" => NO_GENERIC,
            "specifichide" | "shide" => NO_SPECIFIC,
            _ => 0,
        };
        match name.as_str() {
            _ if kind & OF_PAGES != 0 && !allow => {
                // What the user opens himself is never refused.
                popups |= !not;
            }
            _ if kind != 0 && not => off |= kind,
            _ if kind != 0 => on |= kind,
            "popup" | "popunder" => popups |= !not,
            "third-party" | "3p" => out.flags |= if not { FIRST } else { THIRD },
            "first-party" | "1p" => out.flags |= if not { THIRD } else { FIRST },
            "match-case" if !not => out.flags |= CASE,
            "important" if !not => out.flags |= IMPORTANT,
            "badfilter" if !not => out.bad = true,
            "domain" | "from" if !not && out.domains.is_empty() => {
                out.domains = domains(value.unwrap_or("").split('|'))?;
                if out.domains.is_empty() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    out.kinds = match on {
        // Only for windows that open.
        0 if popups => return None,
        0 => REQUESTS & !off,
        on => on & !off,
    };
    (out.kinds != 0 && out.flags & (THIRD | FIRST) != THIRD | FIRST).then_some(out)
}

/// Whether a byte is one of a word in an address: words are how rules are found.
pub(super) fn in_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'%'
}

impl Net {
    /// The host that an address must have, or one below it, if the pattern begins with all of it.
    pub fn host(&self) -> Option<&str> {
        let end = self.pattern.find(['/', '^', ':', '*']);
        let host = &self.pattern[..end.unwrap_or(self.pattern.len())];
        let whole = match end {
            Some(at) => self.pattern.as_bytes().get(at) != Some(&b'*'),
            None => self.flags & END != 0,
        };
        (self.flags & HOST != 0 && whole && is_host(host)).then_some(host)
    }

    /// The words that every address has that this matches.
    pub fn words(&self) -> impl Iterator<Item = &str> {
        let (bytes, flags) = (self.pattern.as_bytes(), self.flags);
        let mut at = 0;
        std::iter::from_fn(move || loop {
            while bytes.get(at).is_some_and(|b| !in_word(*b)) {
                at += 1;
            }
            let from = at;
            while bytes.get(at).is_some_and(|b| in_word(*b)) {
                at += 1;
            }
            if from == at {
                return None;
            }
            let begins = match from.checked_sub(1) {
                None => flags & (HOST | START) != 0,
                Some(before) => bytes.get(before) != Some(&b'*'),
            };
            let ends = match bytes.get(at) {
                None => flags & END != 0,
                Some(b) => *b != b'*',
            };
            if begins && ends && at - from > 1 {
                return self.pattern.get(from..at);
            }
        })
    }
}

/// The parts of a list of selectors.
pub(super) fn parts(selector: &str) -> impl Iterator<Item = &str> {
    let (mut depth, mut quote, mut escaped) = (0usize, None, false);
    selector
        .split(move |c: char| {
            if std::mem::take(&mut escaped) {
                return false;
            }
            match c {
                '\\' => escaped = true,
                _ if quote.is_some() => quote = quote.filter(|q| *q != c),
                '"' | '\'' => quote = Some(c),
                '(' | '[' => depth += 1,
                ')' | ']' => depth = depth.saturating_sub(1),
                ',' => return depth == 0,
                _ => {}
            }
            false
        })
        .map(str::trim)
        .filter(|p| !p.is_empty())
}

/// A name without which nothing in a document matches this selector: a class or an id, else that
/// of an attribute that few elements have.
pub(super) fn key_of(selector: &str) -> Option<&str> {
    // Any change in such a document would have it matched again.
    if selector.contains(":has(") {
        return None;
    }
    const COMMON: [&str; 24] = [
        "class", "id", "href", "src", "style", "title", "alt", "width", "height", "type", "name", "target", "rel", "onclick", "role", "lang", "dir", "value",
        "align", "border", "content", "data", "for", "action",
    ];
    let bytes = selector.as_bytes();
    let (mut names, mut attributes): (Option<&str>, Option<&str>) = (None, None);
    let (mut at, mut depth, mut quote) = (0, 0usize, None);
    let word = |from: usize| {
        let end = bytes[from..].iter().position(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | 128..))).map_or(bytes.len(), |n| from + n);
        // One with an escape in it is not looked at any closer.
        selector.get(from..end).filter(|w| !w.is_empty() && bytes.get(end) != Some(&b'\\'))
    };
    let longer = |old: Option<&str>, new: &str| old.is_none_or(|o| o.len() < new.len());
    while let Some(&b) = bytes.get(at) {
        at += 1;
        match b {
            b'\\' => at += 1,
            _ if quote.is_some() => quote = quote.filter(|q| *q != b),
            b'"' | b'\'' => quote = Some(b),
            b'.' | b'#' if depth == 0 => {
                if let Some(name) = word(at).filter(|n| longer(names, n)) {
                    names = Some(name);
                }
            }
            b'[' => {
                if let Some(name) = word(at).filter(|n| depth == 0 && !COMMON.contains(n) && longer(attributes, n) && !n.bytes().any(|b| b.is_ascii_uppercase())) {
                    attributes = Some(name);
                }
                depth += 1;
            }
            b'(' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    names.or(attributes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(line: &str) -> Net {
        match read(line) {
            Line::Net(net) => net,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn requests_are_read() {
        let n = net("||Ads.test^$script,third-party,domain=b.test|~x.b.test");
        assert_eq!((n.flags, n.kinds, n.pattern.as_str(), n.domains.len()), (HOST | THIRD | DOMAINS, SCRIPT, "ads.test^", 2));
        assert_eq!(n.host(), Some("ads.test"));
        let n = net("@@|https://a.test/Ad$~image,match-case");
        assert_eq!((n.flags, n.kinds, n.pattern.as_str()), (ALLOW | START | CASE, REQUESTS & !IMAGE, "https://a.test/Ad"));
        assert_eq!(net("0.0.0.0 ads.test # why"), net("||ads.test^"));
        assert_eq!(net("ads.test"), net("||ads.test^"));
        assert_eq!((net("/banner.js").flags, net("*/x/*y.gif|").pattern.as_str()), (0, "/x/*y.gif"));
        assert_eq!(net("/x$/y.gif").pattern, "/x$/y.gif");
    }

    #[test]
    fn what_is_not_understood_is_left_out() {
        for line in [
            "||a.test^$redirect=noop.js", "||a.test^$removeparam=x", "||a.test^$csp=script-src 'none'", "/ads[0-9]+/", "||a.test^$popup", "||a.test^$document", "*", "*$image",
            "@@*$script", "||a.test^$domain=a.*", "a.test##+js(x)", "a.test#?#div:has-text(x)", "a.test#$#body { color: red }", "##.a{} body", "##.a, [b", "##a[b=\"c]", "##div:style(x)",
            "##.a /* x", "b.*##.x", "||a.test^$unknown", "a b c", "##.a\\", "https://$script", "||\u{fc}.test^",
        ] {
            assert_eq!(read(line), Line::Left, "{line}");
        }
        for line in ["", "! x", "[Adblock Plus 2.0]", "# hosts", "127.0.0.1 localhost", "#"] {
            assert_eq!(read(line), Line::Nothing, "{line}");
        }
        assert!(matches!(read("||a.test^$script,badfilter"), Line::Bad(n) if n == net("||a.test^$script")));
    }

    #[test]
    fn words_are_whole() {
        let words = |line: &str| net(line).words().map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(words("/banner/ad.js"), ["banner", "ad"]);
        assert_eq!(words("||ads.test^x*yy/zz|"), ["ads", "test", "zz"]);
        assert!(words("adserver").is_empty() && words("-a-").is_empty());
        assert!(net("||ads.").host().is_none() && net("||ads*x").host().is_none());
    }

    #[test]
    fn selectors_have_keys() {
        let keys = |s| parts(s).map(key_of).collect::<Vec<_>>();
        assert_eq!(keys("div > .ad-box.x, #top[title=\",\"]"), [Some("ad-box"), Some("top")]);
        assert_eq!(keys("a[href^=\"http://ads.\"]"), [None]);
        assert_eq!(keys("div[data-ad-unit]"), [Some("data-ad-unit")]);
        assert_eq!(keys("div:not(.x)"), [None]);
        assert_eq!(keys(".a:has(.b)"), [None]);
        assert_eq!(keys(".a\\:b #cc"), [Some("cc")]);
        assert!(matches!(read("a.test,~b.a.test#@#.x"), Line::Hide(Hide { not: true, selector: ".x", domains }) if domains.len() == 2));
        assert!(matches!(read("###x"), Line::Hide(Hide { not: false, selector: "#x", .. })));
    }
}
