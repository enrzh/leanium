//! The user's bookmarks: the list, what matches typed text, and the page that
//! shows them.

use std::collections::HashSet;

use lean_style::Url;

use crate::pages::{data_url, escape, STYLE};
use crate::visits::Match;

const MOST: usize = 10_000;
const MAX_URL: usize = 8 << 10;
const MAX_TITLE: usize = 200;
/// Bytes of all of them together.
const MAX_ALL: usize = 4 << 20;
/// Bytes of the file.
pub(crate) const MAX_FILE: usize = 8 << 20;
const HEAD: &str = "leanium-bookmarks 1";

#[derive(Debug, PartialEq)]
pub(crate) struct Bookmark {
    pub url: String,
    pub title: String,
    pub folder: String,
}

#[derive(Default)]
pub(crate) struct Bookmarks {
    list: Vec<Bookmark>,
    urls: HashSet<String>,
    bytes: usize,
}

/// The address as it is kept, if it is one that may be bookmarked.
fn address(url: &str) -> Option<String> {
    let url = Url::parse(url).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?;
    Some(String::from(url)).filter(|u| u.len() <= MAX_URL)
}

/// A line of text of limited length.
pub(crate) fn line(text: &str) -> String {
    let spaced = text.chars().map(|c| if c.is_control() { ' ' } else { c });
    spaced.take(MAX_TITLE).collect::<String>().trim().to_owned()
}

/// How well a page matches what was typed, in lower case, if it has all words of that: 0 if its
/// address begins with it, 1 if its title does.
pub(crate) fn rank(url: &str, title: &str, typed: &str, words: &[&str]) -> Option<u8> {
    if words.is_empty() {
        return None;
    }
    let (url, title) = (url.to_lowercase(), title.to_lowercase());
    if !words.iter().all(|w| url.contains(w) || title.contains(w)) {
        return None;
    }
    let host = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
    let host = host.strip_prefix("www.").unwrap_or(host);
    Some(if host.starts_with(typed) || url.starts_with(typed) {
        0
    } else if title.starts_with(typed) {
        1
    } else {
        2
    })
}

impl Bookmarks {
    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn contains(&self, url: &str) -> bool {
        address(url).is_some_and(|u| self.urls.contains(&u))
    }

    /// Adds one at the end. False if it is there already, is no web address,
    /// or there is no room.
    pub fn add(&mut self, url: &str, title: &str, folder: &str) -> bool {
        let Some(url) = address(url) else { return false };
        let (title, folder) = (line(title), line(folder));
        let size = url.len() + title.len() + folder.len();
        if self.list.len() >= MOST || self.bytes.saturating_add(size) > MAX_ALL || !self.urls.insert(url.clone()) {
            return false;
        }
        self.bytes += size;
        self.list.push(Bookmark { url, title, folder });
        true
    }

    pub fn remove(&mut self, url: &str) -> bool {
        let Some(url) = address(url) else { return false };
        if !self.urls.remove(&url) {
            return false;
        }
        self.list.retain(|b| b.url != url);
        self.bytes = self.list.iter().map(|b| b.url.len() + b.title.len() + b.folder.len()).sum();
        true
    }

    /// Up to `most` pages that have every word of
    /// `typed`, those that begin with it first.
    pub fn matching(&self, typed: &str, most: usize) -> Vec<Match> {
        let typed = typed.trim().to_lowercase();
        let words: Vec<&str> = typed.split_whitespace().collect();
        let mut found: Vec<(u8, &Bookmark)> =
            self.list.iter().filter_map(|b| Some((rank(&b.url, &b.title, &typed, &words)?, b))).collect();
        found.sort_by_key(|f| f.0);
        let whole = |(rank, b): (u8, &Bookmark)| Match { rank, weight: 1, url: b.url.clone(), title: b.title.clone() };
        found.into_iter().take(most).map(whole).collect()
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = format!("{HEAD}\n");
        for b in &self.list {
            out.push_str(&format!("{}\t{}\t{}\n", b.url, b.title, b.folder));
        }
        out.into_bytes()
    }

    pub fn parse(bytes: &[u8]) -> Bookmarks {
        let text = String::from_utf8_lossy(bytes);
        let mut lines = text.lines();
        let mut all = Bookmarks::default();
        if lines.next() == Some(HEAD) {
            for l in lines {
                let mut fields = l.split('\t');
                let url = fields.next().unwrap_or("");
                all.add(url, fields.next().unwrap_or(""), fields.next().unwrap_or(""));
            }
        }
        all
    }

    /// The contents of `about:bookmarks`.
    pub fn page(&self) -> String {
        let mut html = format!("<!doctype html><meta charset=utf-8><title>Bookmarks</title>{STYLE}<main><h1>Bookmarks</h1>");
        if self.list.is_empty() {
            html.push_str(
                "<p>Press Cmd+D (Ctrl+D) on a page to keep it here, or type \
                 <code>about:bookmarks?import=/path/to/bookmarks.html</code> in the address bar.</p>",
            );
        }
        let mut folder = "";
        for b in &self.list {
            if b.folder != folder {
                folder = &b.folder;
                html.push_str(&format!("<h2>{}</h2>", escape(folder)));
            }
            let title = if b.title.is_empty() { &b.url } else { &b.title };
            html.push_str(&format!(
                "<p><a href=\"{}\">{}</a><br><small>{}</small></p>",
                escape(&b.url),
                escape(title),
                escape(&b.url)
            ));
        }
        data_url(&html)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_addresses_are_kept() {
        let mut all = Bookmarks::default();
        for bad in ["javascript:alert(1)", "data:text/html,x", "file:///etc/passwd", "about:newtab", "x"] {
            assert!(!all.add(bad, "", ""), "{bad}");
        }
        assert!(all.add("https://a.test", "A\tand\nB", ""));
        assert!(!all.add("https://a.test/", "again", ""));
        let again = Bookmarks::parse(&all.to_bytes());
        assert_eq!(again.list, all.list);
        assert_eq!(again.list[0].title, "A and B");
        assert!(all.remove("https://a.test") && all.len() == 0 && all.bytes == 0);
    }

    #[test]
    fn the_start_of_an_address_comes_first() {
        let mut all = Bookmarks::default();
        all.add("https://x.test/rust", "Other", "");
        all.add("https://y.test/", "Rust book", "");
        all.add("https://www.rust-lang.org/", "Home", "");
        let urls: Vec<String> = all.matching("Rust", 8).into_iter().map(|m| m.url).collect();
        assert_eq!(urls, ["https://www.rust-lang.org/", "https://y.test/", "https://x.test/rust"]);
        assert!(all.matching(" ", 8).is_empty() && all.matching("rust nothing", 8).is_empty());
    }

    #[test]
    fn a_title_cannot_inject_markup() {
        let mut all = Bookmarks::default();
        all.add("https://a.test/?\"<x>", "<script>x</script>", "<img>");
        let page = crate::pages::percent_decode(&all.page());
        assert!(!page.contains("<script>") && !page.contains("<img>") && !page.contains("<x>"));
    }
}
