//! `<meta http-equiv=refresh>`: a page that leads elsewhere, or to itself, after
//! some time.
//!
//! It is the document that navigates, as with `location.replace`: whether a
//! frame may show what comes is asked where all its navigations are. A sandbox
//! without scripts has none of this, as the standard says of everything that
//! happens by itself.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document};

use lean_js::{MutationRecord, Mutations};

use super::{connected, resolve_link, PageSession, Update};

/// So many pages may lead on at once until the user does something.
const MANY: u32 = 10;
/// Each of those after them, and a page that shows itself again and again, gets
/// this much time.
const SELF: Duration = Duration::from_secs(1);
/// Nobody waits longer.
const LONGEST: f64 = 1e8;

/// What a page wants with itself.
#[derive(Default)]
pub(super) enum Again {
    /// It is not here yet.
    #[default]
    Unknown,
    /// It says nothing. A script may still have it say something.
    Nothing,
    Never,
    At(Instant, Box<lean_style::Url>),
}

/// The seconds and the address of `content`, as the standard reads it.
fn parse(content: &str) -> Option<(f64, Option<&str>)> {
    let space = |c: char| c.is_ascii_whitespace();
    let s = content.trim_start_matches(space);
    let digits = s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 && !s.starts_with('.') {
        return None;
    }
    let time = s[..digits].parse::<f64>().unwrap_or(0.0).min(LONGEST);
    let s = s[digits..].trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    if s.is_empty() {
        return Some((time, None));
    }
    if !s.starts_with(|c: char| space(c) || c == ';' || c == ',') {
        return None;
    }
    let s = s.trim_start_matches(space);
    let s = s.strip_prefix([';', ',']).unwrap_or(s).trim_start_matches(space);
    if s.is_empty() {
        return Some((time, None));
    }
    let named = s.get(..3).filter(|u| u.eq_ignore_ascii_case("url")).and_then(|_| {
        s[3..].trim_start_matches(space).strip_prefix('=').map(|s| s.trim_start_matches(space))
    });
    let url = named.unwrap_or(s);
    let url = match url.chars().next() {
        Some(q @ ('"' | '\'')) => url[1..].split(q).next().unwrap_or_default(),
        _ => url,
    };
    Some((time, Some(url)))
}

/// The first one in the document that says something.
fn wanted(doc: &Document) -> Option<(f64, Option<String>)> {
    doc.descendants(doc.root()).filter(|&n| doc.tag(n) == Some(a::META)).find_map(|n| {
        let refresh = doc.attr(n, a::HTTP_EQUIV)?.eq_ignore_ascii_case("refresh");
        // What is meant for browsers without scripts is not for us.
        let mut up = std::iter::successors(doc.parent(n), |&p| doc.parent(p));
        if !refresh || up.any(|p| doc.tag_name(p) == Some("noscript")) {
            return None;
        }
        let (time, url) = parse(doc.attr(n, a::CONTENT)?)?;
        Some((time, url.map(str::to_owned)))
    })
}

impl PageSession<'_> {
    pub(super) fn again_at(&self, now: Instant) -> Option<Instant> {
        match &self.again {
            Again::Unknown => self.is_loaded().then_some(now),
            Again::Nothing | Again::Never => None,
            Again::At(at, _) => Some(*at),
        }
    }

    /// Counts from the moment the page is complete, and goes when it is time.
    pub(super) fn go_again(&mut self, now: Instant) {
        if matches!(self.again, Again::Unknown) && self.is_loaded() {
            self.again = self.plan_again(now);
        }
        if !matches!(&self.again, Again::At(at, _) if now >= *at) {
            return;
        }
        if let Again::At(_, url) = std::mem::replace(&mut self.again, Again::Never) {
            let mut to = self.navigation(*url, None, None, false);
            // Nobody has clicked.
            to.touched = None;
            to.refreshes = self.refreshes() + 1;
            self.updates.push(Update::Navigate { to, new_tab: false, replace: true });
        }
    }

    fn refreshes(&self) -> u32 {
        if self.services.borrow().acted { 0 } else { self.options.refreshes }
    }

    /// A script has changed something. In a page that says nothing yet, a new
    /// element or attribute may.
    pub(super) fn look_again(&mut self, m: &Mutations) {
        if !matches!(self.again, Again::Nothing) {
            return;
        }
        let new = m.overflowed || self.engine.doc(|d| {
            let meta = |n| d.tag(n) == Some(a::META);
            // Those inside of another new one are looked at with that.
            let mut seen = HashSet::new();
            m.records.iter().any(|r| match *r {
                MutationRecord::ChildInserted { parent, child } => {
                    let first = seen.insert(child) && !seen.contains(&parent);
                    first && connected(d, child) && (meta(child) || d.descendants(child).any(meta))
                }
                MutationRecord::Attribute { element, .. } => meta(element) && connected(d, element),
                _ => false,
            })
        });
        if new {
            self.again = Again::Unknown;
        }
    }

    fn plan_again(&self, now: Instant) -> Again {
        match self.engine.doc(wanted) {
            Some((seconds, href)) => self.time_again(seconds, href, now).unwrap_or(Again::Never),
            None => Again::Nothing,
        }
    }

    fn time_again(&self, seconds: f64, href: Option<String>, now: Instant) -> Option<Again> {
        if self.sandboxed("allow-scripts") {
            return None;
        }
        let url = match href.filter(|h| !h.is_empty()) {
            Some(href) => resolve_link(&self.page_url, &self.base, &href)?,
            // One that script has made is the same again.
            None if self.url.scheme() == "blob" => return None,
            None if matches!(self.page_url.scheme(), "http" | "https" | "file") => self.url.clone(),
            None => return None,
        };
        let least = if url == self.url || self.refreshes() >= MANY { SELF } else { Duration::ZERO };
        Some(Again::At(now + Duration::from_secs_f64(seconds).max(least), Box::new(url)))
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn contents() {
        for (content, want) in [
            ("5", Some((5.0, None))),
            (" 0;url=/a", Some((0.0, Some("/a")))),
            ("1.9, URL = '/a b' rest", Some((1.0, Some("/a b")))),
            (".5 /next", Some((0.0, Some("/next")))),
            ("3;\"x\"y", Some((3.0, Some("x")))),
            ("3;urlx", Some((3.0, Some("urlx")))),
            ("3 ; ", Some((3.0, None))),
            ("1;\u{fc}\u{fc}", Some((1.0, Some("\u{fc}\u{fc}")))),
            ("99999999999999999999999", Some((1e8, None))),
            ("5x;url=/a", None),
            ("-1;url=/a", None),
            ("url=/a", None),
            ("", None),
        ] {
            assert_eq!(parse(content), want, "{content}");
        }
    }
}
