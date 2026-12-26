//! Which documents may fill the screen (Permissions Policy, `fullscreen`).
//!
//! * A page may, unless its own `Permissions-Policy` forbids it.
//! * A document in a frame may if the one around it may, if the header of that
//!   one does not leave its origin out, and if the frame lets it: with `allow`
//!   or `allowfullscreen`, or without either if both are of the same origin and
//!   the frame was meant to show that.
//!   Each document answers for the one below it, so all of a chain have to
//!   agree.
//!
//! WPT's `document-fullscreen-enabled-setting-allowfullscreen-timing.sub.html`
//! wants a frame of the same origin without either to be refused. That is not
//! what the standard says, whose default is `self`, nor what WPT's own
//! `document-fullscreen-enabled.html` wants.
//!
//! Origins are the real ones, after sandboxes: an opaque one is the same as no
//! other, and only `*` lets it in. What cannot be understood lets nobody in.

use lean_ipc::frame_want::{Lets, MAX_LET};
use lean_style::Url;

use super::origin::Origin;

const FEATURE: &str = "fullscreen";

/// Origins that something is for.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct List {
    all: bool,
    origins: Vec<Origin>,
}

impl List {
    fn has(&self, origin: &Origin) -> bool {
        self.all || self.origins.contains(origin)
    }

    fn add(&mut self, text: &str) {
        if let Ok(url) = Url::parse(text) {
            let origin = Origin::of(&url);
            // `https://a.test/x` and `https://*.a.test` are no origins.
            if !origin.is_opaque() && matches!(url.path(), "" | "/") && url.query().is_none() && !text.contains('*') {
                self.origins.push(origin);
            }
        }
    }
}

/// What a document may do itself, and hand on.
#[derive(Clone, Debug)]
pub(super) struct Fullscreen {
    /// It may.
    pub allowed: bool,
    /// Its header. All of them have to agree. A document that is in the page
    /// (`srcdoc`) has those of the one around it.
    lists: Vec<List>,
}

impl Fullscreen {
    /// For a document of this origin with these headers.
    pub fn new(own: &Origin, headers: &[(String, String)]) -> Fullscreen {
        let lists = header_lists(FEATURE, own, headers);
        Fullscreen { allowed: lists.iter().all(|l| l.has(own)), lists }
    }

    fn admits(&self, origin: &Origin) -> bool {
        self.lists.iter().all(|l| l.has(origin))
    }

    /// Takes it from a document of the origin `own` in a frame of `by`, unless
    /// all agree.
    pub fn enclose(&mut self, own: &Origin, by: (&Fullscreen, &Origin), frame: &Grant) {
        let (around, origin) = by;
        let let_in = match frame {
            Grant::Same => !own.is_opaque() && own == origin,
            Grant::Lists(lists) => lists.iter().all(|l| l.has(own)),
        };
        self.allowed = around.allowed && around.admits(own) && self.admits(own) && let_in;
    }
}

/// What the headers of a document of the origin `own` say about a feature.
fn header_lists(feature: &str, own: &Origin, headers: &[(String, String)]) -> Vec<List> {
    let values = headers.iter().filter(|h| h.0.eq_ignore_ascii_case("permissions-policy"));
    let members = values.flat_map(|h| split(&h.1, ','));
    members
        .filter_map(|m| {
            let (name, value) = m.split_once('=').unwrap_or((m, ""));
            // Parameters may follow, which mean nothing here.
            let name = name.split(';').next().unwrap_or("").trim();
            (name == feature).then(|| header_list(value.trim(), own))
        })
        .collect()
}

/// Whether the headers of a document leave it a feature that is its own without them.
pub(super) fn keeps(feature: &str, own: &Origin, headers: &[(String, String)]) -> bool {
    header_lists(feature, own, headers).iter().all(|l| l.has(own))
}

/// `*`, `self`, `"https://a.test"`, or several of these in parentheses.
fn header_list(value: &str, own: &Origin) -> List {
    let mut list = List::default();
    let items = match value.strip_prefix('(').and_then(|v| v.split_once(')')) {
        Some((inner, _)) => inner,
        None => value.split(';').next().unwrap_or(""),
    };
    for item in items.split_ascii_whitespace() {
        match item {
            "*" => list.all = true,
            "self" => list.origins.push(own.clone()),
            _ => {
                if let Some(text) = item.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
                    list.add(text);
                }
            }
        }
    }
    list
}

/// Splits at a character that is not in quotes or parentheses.
fn split(text: &str, at: char) -> Vec<&str> {
    let (mut parts, mut from, mut quoted, mut depth, mut escaped) = (Vec::new(), 0, false, 0, false);
    for (i, c) in text.char_indices() {
        match c {
            _ if std::mem::take(&mut escaped) => {}
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            _ if quoted => {}
            '(' => depth += 1,
            ')' => depth -= 1,
            _ if c == at && depth <= 0 => {
                parts.push(text[from..i].trim());
                from = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(text[from..].trim());
    parts
}

/// What an `<iframe>` says about it.
#[derive(Clone, Debug, Default)]
pub(crate) enum Grant {
    /// Nothing, so it is for the origin of the document around alone.
    #[default]
    Same,
    /// All of these have to agree.
    Lists(Vec<List>),
}

impl Grant {
    /// Reads the attributes. `own` is the origin of the document with the
    /// frame, `src` that of what the frame is meant to show: a redirect
    /// elsewhere does not take the permission along.
    pub fn new(allow: Option<&str>, allowfullscreen: bool, own: &Origin, src: impl Fn() -> Option<Origin>) -> Grant {
        let list = |directive: &str| {
            let mut words = directive.split_ascii_whitespace();
            if !words.next()?.eq_ignore_ascii_case(FEATURE) {
                return None;
            }
            let words: Vec<&str> = words.collect();
            let mut list = List::default();
            if words.is_empty() {
                list.origins.extend(src());
            }
            for word in &words {
                match word.to_ascii_lowercase().as_str() {
                    "*" => list.all = true,
                    "'self'" => list.origins.push(own.clone()),
                    "'src'" => list.origins.extend(src()),
                    "'none'" => return Some(List::default()),
                    _ => list.add(word),
                }
            }
            Some(list)
        };
        let lists: Vec<List> = allow.unwrap_or("").split(';').filter_map(list).collect();
        match lists.is_empty() {
            false => Grant::Lists(lists),
            true if allowfullscreen => Grant::Lists(vec![List { all: true, origins: Vec::new() }]),
            // Only for a frame that is meant to show this origin, not for one
            // that somebody has led here.
            true if src().as_ref() == Some(own) => Grant::Same,
            true => Grant::Lists(vec![List::default()]),
        }
    }

    /// The same for another process: one list of those that all agree on. `own` is the
    /// origin of the document with the frame.
    pub fn lets(&self, own: &Origin) -> Lets {
        let origins = |all: &[Origin]| all.iter().filter(|o| !o.is_opaque()).map(Origin::to_string).take(MAX_LET).collect();
        match self {
            Grant::Same => Lets { all: false, origins: origins(std::slice::from_ref(own)) },
            Grant::Lists(lists) => match lists.iter().find(|l| !l.all) {
                None => Lets { all: true, origins: Vec::new() },
                Some(first) => {
                    let agreed: Vec<Origin> = first.origins.iter().filter(|o| lists.iter().all(|l| l.has(o))).cloned().collect();
                    Lets { all: false, origins: origins(&agreed) }
                }
            },
        }
    }
}

impl From<&Lets> for Grant {
    /// From another process. What is no origin there is nobody's.
    fn from(lets: &Lets) -> Grant {
        let mut list = List { all: lets.all, origins: Vec::new() };
        lets.origins.iter().for_each(|o| list.add(o));
        Grant::Lists(vec![list])
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Embedding, PageSecurity};
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn page(at: &str, policy: &str) -> PageSecurity {
        PageSecurity::new(&url(at), &headers(policy), None)
    }

    fn headers(policy: &str) -> Vec<(String, String)> {
        let some = |p: &str| ("Permissions-Policy".to_owned(), p.to_owned());
        if policy.is_empty() { Vec::new() } else { vec![some(policy)] }
    }

    #[test]
    fn the_header_of_a_page() {
        let may = |policy| page("https://a.test/", policy).allows_fullscreen();
        for yes in ["", "geolocation=()", "fullscreen=*", "fullscreen=self", "fullscreen=(self)", "fullscreen=(\"https://a.test\")",
            "x=\"a, fullscreen=()\", camera=(self \"https://b.test\")", "fullscreen=(self);report-to=x"] {
            assert!(may(yes), "{yes}");
        }
        for no in ["fullscreen=()", "camera=(), fullscreen=()", "fullscreen=(\"https://b.test\")", "fullscreen", "fullscreen=(self",
            "fullscreen=(\"https://*.a.test\")", "fullscreen=(self), fullscreen=()", "fullscreen=();x=1", "fullscreen=\"self\""] {
            assert!(!may(no), "{no}");
        }
    }

    /// Whether a document at `to` may, in a frame of `by` with `allow`.
    fn framed(by: &PageSecurity, to: &str, allow: Option<&str>, legacy: bool, sandbox: Option<&str>) -> PageSecurity {
        Embedding::new(by, sandbox).with_fullscreen(allow, legacy, || Some(url(to))).document(&url(to), &[], None)
    }

    #[test]
    fn a_frame_needs_to_be_let() {
        let a = page("https://a.test/", "");
        let may = |to: &str, allow, legacy| framed(&a, to, allow, legacy, None).allows_fullscreen();
        assert!(may("https://a.test/x", None, false), "the same origin");
        for other in ["https://b.test/", "http://a.test/", "https://a.test:444/", "https://x.a.test/", "data:text/html,x"] {
            assert!(!may(other, None, false), "{other}");
            assert!(may(other, None, true), "{other}");
            assert!(may(other, Some("fullscreen *"), false), "{other}");
            assert!(!may(other, Some("fullscreen 'none'"), true), "{other}");
            assert!(!may(other, Some("fullscreen 'self'"), true), "{other}");
            assert!(!may(other, Some("camera"), false), "{other}");
        }
        assert!(!may("https://a.test/x", Some("fullscreen 'none'"), true), "it says so, even for the same origin");
        assert!(may("https://b.test/", Some("camera; fullscreen"), false));
        assert!(may("https://b.test/", Some("fullscreen https://b.test"), false));
        assert!(!may("https://b.test/", Some("fullscreen https://c.test"), false));
        assert!(!may("https://b.test/", Some("fullscreen *; fullscreen 'none'"), false));
        assert!(!may("data:text/html,x", Some("fullscreen"), false), "nobody can be named that way");
    }

    #[test]
    fn a_redirect_does_not_take_it_along() {
        let a = page("https://a.test/", "");
        let to_b = |allow| Embedding::new(&a, None).with_fullscreen(Some(allow), false, || Some(url("https://b.test/")));
        assert!(to_b("fullscreen").document(&url("https://b.test/2"), &[], None).allows_fullscreen());
        assert!(!to_b("fullscreen").document(&url("https://c.test/"), &[], None).allows_fullscreen());
        assert!(!to_b("fullscreen 'src'").document(&url("https://a.test/"), &[], None).allows_fullscreen());
        // Without a word, going from there to the origin of the page gives nothing.
        let silent = |src: &'static str| Embedding::new(&page("https://a.test/", ""), None).with_fullscreen(None, false, move || Some(url(src)));
        assert!(!silent("https://b.test/").document(&url("https://a.test/"), &[], None).allows_fullscreen());
        assert!(silent("https://a.test/1").document(&url("https://a.test/2"), &[], None).allows_fullscreen());
    }

    #[test]
    fn it_is_the_same_in_another_process() {
        let a = Origin::of(&url("https://a.test/"));
        let there = |allow: Option<&str>, legacy, src: &str| Grant::from(&Grant::new(allow, legacy, &a, || Some(Origin::of(&url(src)))).lets(&a));
        let may = |grant: &Grant, to: &str| {
            let e = Embedding::new(&page("https://a.test/", ""), None).with_grant(grant.clone());
            e.document(&url(to), &[], None).allows_fullscreen()
        };
        let b = there(Some("fullscreen"), false, "https://b.test:8443/x");
        assert!(may(&b, "https://b.test:8443/y") && !may(&b, "https://b.test/") && !may(&b, "https://a.test/"));
        let all = there(None, true, "https://b.test/");
        assert!(may(&all, "https://c.test/") && may(&all, "data:text/html,x"));
        let none = there(None, false, "https://b.test/");
        assert!(!may(&none, "https://b.test/") && !may(&none, "https://a.test/"));
        let same = there(None, false, "https://a.test/");
        assert!(may(&same, "https://a.test/") && !may(&same, "https://b.test/"));
        let agreed = there(Some("fullscreen https://b.test https://c.test; fullscreen *; fullscreen https://c.test"), true, "https://b.test/");
        assert!(may(&agreed, "https://c.test/") && !may(&agreed, "https://b.test/"));
        let wild = Grant::from(&Lets { all: false, origins: vec!["*".into(), "https://b.test/x".into(), "null".into(), String::new()] });
        assert!(!may(&wild, "https://b.test/") && !may(&wild, "data:text/html,x"));
    }

    #[test]
    fn a_sandbox_leaves_no_origin() {
        let a = page("https://a.test/", "");
        let may = |allow, sandbox| framed(&a, "https://a.test/x", allow, false, Some(sandbox)).allows_fullscreen();
        assert!(may(None, "allow-scripts allow-same-origin"));
        assert!(!may(None, "allow-scripts"));
        assert!(!may(Some("fullscreen"), "allow-scripts"));
        assert!(!may(Some("fullscreen 'self' https://a.test"), "allow-scripts"));
        assert!(may(Some("fullscreen *"), "allow-scripts"));
        let inline = |by: &PageSecurity, sandbox| {
            let e = Embedding::new(by, sandbox).with_fullscreen(None, false, || None);
            e.inline(url("about:srcdoc"), url("https://a.test/")).allows_fullscreen()
        };
        assert!(inline(&a, None));
        assert!(!inline(&a, Some("allow-scripts")));
        let data = page("data:text/html,x", "");
        assert!(data.allows_fullscreen() && !inline(&data, None), "an opaque origin is nobody's");
    }

    #[test]
    fn all_of_a_chain_have_to_agree() {
        let deep = |policy: &str, middle: Option<&str>| {
            let a = page("https://a.test/", policy);
            let b = framed(&a, "https://b.test/", middle, false, None);
            framed(&b, "https://a.test/", Some("fullscreen *"), false, None).allows_fullscreen()
        };
        assert!(deep("", Some("fullscreen")));
        assert!(!deep("", None), "the origin of the page does not help below another one");
        assert!(!deep("fullscreen=()", Some("fullscreen")));
        assert!(!deep("fullscreen=(self)", Some("fullscreen")), "it does not hand it on");
        assert!(deep("fullscreen=(self \"https://b.test\")", Some("fullscreen")));

        // What the header leaves out stays out below a document in the page.
        let a = page("https://a.test/", "fullscreen=(self)");
        let inner = Embedding::new(&a, None).inline(url("about:srcdoc"), url("https://a.test/"));
        assert!(inner.allows_fullscreen());
        assert!(!framed(&inner, "https://b.test/", Some("fullscreen *"), true, None).allows_fullscreen());

        // The document in the frame can refuse as well.
        let e = || Embedding::new(&a, None).with_fullscreen(None, true, || Some(url("https://a.test/")));
        assert!(e().document(&url("https://a.test/"), &[], None).allows_fullscreen());
        assert!(!e().document(&url("https://a.test/"), &headers("fullscreen=()"), None).allows_fullscreen());
    }

    #[test]
    fn names_that_nobody_can_forge() {
        let name = |at: &str| page(at, "").name();
        assert_eq!(name("https://user:secret@a.test:8443/bank.test"), "a.test:8443");
        assert_eq!(name("https://\u{430}pple.com/"), "xn--pple-43d.com");
        assert_eq!(name("https://a.test:443/"), "a.test");
        assert_eq!(name("data:text/html,bank.test"), "This page");
        assert_eq!(name("file:///Users/me/x.html"), "A file on this computer");
        let a = page("https://a.test/", "");
        let data = framed(&a, "data:text/html,bank.test", Some("fullscreen *"), false, None);
        assert_eq!(data.name(), "a.test", "who shows it answers for it");
    }
}
