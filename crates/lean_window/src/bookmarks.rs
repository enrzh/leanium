//! The user's bookmarks: the list, what matches typed text, and the page that
//! shows them.

use std::collections::{HashMap, HashSet};

use lean_style::Url;

use crate::pages::{data_url, escape, STYLE};
use crate::settings::FORM;
use crate::urlbar::encode_query;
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
    urls: HashMap<String, HashSet<String>>,
    bytes: usize,
    /// Goes up with each change.
    revision: u64,
}

impl Bookmark {
    // A serialised web address has no literal space. Include the folder
    // in manager actions so a copy saved with all tabs can be edited alone.
    fn key(&self) -> String {
        format!("{} @{}", self.url, self.folder)
    }
}

/// What stands in the bookmark bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Stand<'a> {
    Page(&'a Bookmark),
    Folder(&'a str),
}

impl Stand<'_> {
    /// Different for each of them.
    fn name(&self) -> String {
        match self {
            Stand::Page(b) => format!("p{}", b.url),
            Stand::Folder(name) => format!("f{name}"),
        }
    }
}

/// One of those, by its address or its name.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Spot<'a> {
    Page(&'a str),
    Folder(&'a str),
}

/// What other browsers call their bar when they export it: what is in it stands in ours.
const BARS: [&str; 6] = ["Bookmarks bar", "Bookmarks Bar", "Bookmarks Toolbar", "Favorites bar", "Favorites Bar", "Lesezeichenleiste"];

/// The name of a folder in the bar; empty for the bar itself.
fn in_bar(folder: &str) -> &str {
    let rest = |bar: &&str| folder.strip_prefix(*bar).and_then(|r| if r.is_empty() { Some(r) } else { r.strip_prefix(" / ") });
    BARS.iter().find_map(rest).unwrap_or(folder)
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
    /// An unused name for the tabs of one window.
    pub fn fresh_folder(&self, name: &str) -> String {
        let taken: HashSet<_> = self.list.iter().map(|b| in_bar(&b.folder)).collect();
        let mut folder = name.to_owned();
        let mut n = 1;
        while taken.contains(folder.as_str()) {
            n += 1;
            folder = format!("{name} {n}");
        }
        folder
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn contains(&self, url: &str) -> bool {
        address(url).is_some_and(|u| self.urls.contains_key(&u))
    }

    /// Adds one at the end. False if it is there already, is no web address,
    /// or there is no room.
    pub fn add(&mut self, url: &str, title: &str, folder: &str) -> bool {
        !self.contains(url) && self.add_to_folder(url, title, folder)
    }

    /// A URL may already be saved elsewhere, once per folder.
    pub fn add_to_folder(&mut self, url: &str, title: &str, folder: &str) -> bool {
        let Some(url) = address(url) else { return false };
        let (title, folder) = (line(title), line(folder));
        let size = url.len() + title.len() + folder.len();
        if self.list.len() >= MOST
            || self.bytes.saturating_add(size) > MAX_ALL
            || !self
                .urls
                .entry(url.clone())
                .or_default()
                .insert(in_bar(&folder).to_owned())
        {
            return false;
        }
        self.bytes += size;
        self.revision += 1;
        self.list.push(Bookmark { url, title, folder });
        true
    }

    fn position(&self, key: &str) -> Option<usize> {
        let (url, folder) = key
            .split_once(" @")
            .map_or((key, None), |(u, f)| (u, Some(f)));
        let url = address(url)?;
        if folder.is_none() && self.urls.get(&url).is_some_and(|s| s.contains("")) {
            return self
                .list
                .iter()
                .position(|b| b.url == url && in_bar(&b.folder).is_empty());
        }
        self.list
            .iter()
            .position(|b| b.url == url && folder.is_none_or(|f| f == b.folder.as_str()))
    }

    fn unindex(&mut self, b: &Bookmark) {
        if let Some(folders) = self.urls.get_mut(&b.url) {
            folders.remove(in_bar(&b.folder));
            if folders.is_empty() {
                self.urls.remove(&b.url);
            }
        }
    }

    pub fn remove(&mut self, key: &str) -> bool {
        let Some(at) = self.position(key) else {
            return false;
        };
        let b = self.list.remove(at);
        self.unindex(&b);
        self.revision += 1;
        self.bytes -= b.url.len() + b.title.len() + b.folder.len();
        true
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn get(&self, url: &str) -> Option<&Bookmark> {
        self.list.get(self.position(url)?)
    }

    /// Changes the one with the address `was`, which stays at its place. False if there is none,
    /// the new address is none or that of another one, or there is no room.
    pub fn change(&mut self, was: &str, url: &str, title: &str, folder: &str) -> bool {
        let (Some(at), Some(url)) = (self.position(was), address(url)) else {
            return false;
        };
        let (title, folder) = (line(title), line(folder));
        let b = &self.list[at];
        let place = in_bar(&folder);
        if (url != b.url && self.urls.contains_key(&url))
            || (place != in_bar(&b.folder)
                && self.urls.get(&url).is_some_and(|s| s.contains(place)))
        {
            return false;
        }
        let size = |b: &Bookmark| b.url.len() + b.title.len() + b.folder.len();
        let new = Bookmark { url, title, folder };
        let bytes = self.bytes.saturating_sub(size(b)).saturating_add(size(&new));
        if bytes > MAX_ALL {
            return false;
        }
        let old = std::mem::replace(&mut self.list[at], new);
        self.unindex(&old);
        let b = &self.list[at];
        self.urls
            .entry(b.url.clone())
            .or_default()
            .insert(in_bar(&b.folder).to_owned());
        (self.bytes, self.revision) = (bytes, self.revision + 1);
        true
    }

    /// What stands in the bar: the pages in no folder, and each folder where its first page is.
    pub fn bar(&self) -> Vec<Stand<'_>> {
        let mut seen = HashSet::new();
        let all = self.list.iter();
        all.filter_map(|b| match in_bar(&b.folder) {
            "" => Some(Stand::Page(b)),
            folder => seen.insert(folder).then_some(Stand::Folder(folder)),
        })
        .collect()
    }

    /// Puts a page or a folder of the bar in front of another one there, or at the end. The pages
    /// of a folder go with it, in their order. False if there is no such thing, or nothing changes.
    pub fn put_before(&mut self, what: Spot, next: Option<Spot>) -> bool {
        let is = |b: &Bookmark, spot: &Spot| match spot {
            Spot::Page(url) => in_bar(&b.folder).is_empty() && b.url == *url,
            Spot::Folder(name) => !name.is_empty() && in_bar(&b.folder) == *name,
        };
        if next.as_ref() == Some(&what) || next.as_ref().is_some_and(|n| !self.list.iter().any(|b| is(b, n))) {
            return false;
        }
        let before: Vec<String> = self.bar().iter().map(Stand::name).collect();
        let (moved, mut rest): (Vec<Bookmark>, Vec<Bookmark>) = std::mem::take(&mut self.list).into_iter().partition(|b| is(b, &what));
        let at = next.and_then(|n| rest.iter().position(|b| is(b, &n))).unwrap_or(rest.len());
        rest.splice(at..at, moved);
        self.list = rest;
        let changed = self.bar().iter().map(Stand::name).collect::<Vec<_>>() != before;
        self.revision += u64::from(changed);
        changed
    }

    /// The pages in a folder of the bar.
    pub fn in_folder<'a>(&'a self, folder: &'a str) -> impl Iterator<Item = &'a Bookmark> + 'a {
        self.list.iter().filter(move |b| in_bar(&b.folder) == folder)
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
                all.add_to_folder(
                    url,
                    fields.next().unwrap_or(""),
                    fields.next().unwrap_or(""),
                );
            }
        }
        all
    }

    /// The contents of `about:bookmarks`. `bar` is whether there is a bookmark bar.
    pub fn page(&self, bar: bool) -> String {
        let mut html = format!("<!doctype html><meta charset=utf-8><title>Bookmarks</title>{STYLE}<main><h1>Bookmarks</h1>");
        if self.list.is_empty() {
            html.push_str(
                "<p>Press Cmd+D (Ctrl+D) on a page to keep it here, or type \
                 <code>about:bookmarks?import=/path/to/bookmarks.html</code> in the address bar.</p>",
            );
        }
        let (switch, says) = if bar { ("off", "Hide the bookmark bar") } else { ("on", "Show the bookmark bar") };
        html.push_str(&format!("<p><a href=\"{FORM}?bookmark-bar={switch}\">{says}</a></p>"));
        // Each folder once, where its first page is.
        let mut places: HashMap<&str, usize> = HashMap::from([("", 0)]);
        let mut folders: Vec<(&str, Vec<&Bookmark>)> = vec![("", Vec::new())];
        for b in &self.list {
            let at = *places.entry(&b.folder).or_insert(folders.len());
            if at == folders.len() {
                folders.push((&b.folder, Vec::new()));
            }
            folders[at].1.push(b);
        }
        let mut last = "";
        for (folder, b) in folders.iter().flat_map(|(folder, all)| all.iter().map(move |b| (*folder, *b))) {
            if folder != last {
                last = folder;
                html.push_str(&format!("<h2>{}</h2>", escape(folder)));
            }
            let title = if b.title.is_empty() { &b.url } else { &b.title };
            html.push_str(&format!(
                "<p><a href=\"{0}\">{1}</a><br><small>{0} \
                 <a aria-label=\"Edit {1}\" href=\"{FORM}?edit-bookmark={2}\">Edit</a> \
                 <a aria-label=\"Remove {1}\" href=\"{FORM}?remove-bookmark={2}\">Remove</a></small></p>",
                escape(&b.url),
                escape(title),
                encode_query(&b.key())
            ));
        }
        data_url(&html)
    }

    /// The page where the user changes one of them.
    pub fn edit_page(&self, url: &str) -> Option<String> {
        let b = self.get(url)?;
        let field = |label: &str, name: &str, value: &str| {
            format!("<p><label><b>{label}</b><br><input name={name} value=\"{}\" size=48></label></p>", escape(value))
        };
        Some(data_url(&format!(
            "<!doctype html><meta charset=utf-8><title>Edit bookmark</title>{STYLE}<main><h1>Edit bookmark</h1>\
             <form method=get action=\"{FORM}\"><input type=hidden name=change-bookmark value=\"{}\">{}{}{}\
             <p><small>Without a folder it stands in the bookmark bar itself.</small></p><p><button>Save</button></p></form>\
             <p><a href=\"{FORM}?bookmarks=list\">Back to the list</a></p></main>",
            escape(&b.key()),
            field("Name", "title", &b.title),
            field("Address", "url", &b.url),
            field("Folder", "folder", &b.folder),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_can_be_saved_again_without_moving_the_original() {
        let mut all = Bookmarks::default();
        let url = "https://a.test/";
        assert!(all.add(url, "Original", ""));
        assert!(all.add_to_folder(url, "Copy", "Open tabs"));
        assert!(!all.add_to_folder(url, "Same tab", "Open tabs"));
        let mut all = Bookmarks::parse(&all.to_bytes());
        assert_eq!(all.fresh_folder("Open tabs"), "Open tabs 2");
        assert!(all.change("https://a.test/ @Open tabs", url, "Edited", "Work"));
        assert!(all.remove("https://a.test/ @Work"));
        assert_eq!(all.get(url).unwrap().title, "Original");
        assert!(all.contains(url));
    }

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
    fn one_can_be_changed_and_stays_at_its_place() {
        let mut all = Bookmarks::default();
        for (url, folder) in [("https://a.test/", ""), ("https://b.test/", "Work"), ("https://c.test/", "")] {
            assert!(all.add(url, "x", folder));
        }
        let before = all.revision();
        assert!(all.change("https://b.test/", "https://d.test", "New", "Home") && all.revision() > before);
        assert_eq!(all.list[1], Bookmark { url: "https://d.test/".into(), title: "New".into(), folder: "Home".into() });
        assert!(all.contains("https://d.test/") && !all.contains("https://b.test/"));
        for (was, url) in [("https://b.test/", "https://e.test/"), ("https://d.test/", "https://a.test/"), ("https://d.test/", "javascript:1")] {
            assert!(!all.change(was, url, "", ""), "{was} {url}");
        }
        let bytes = all.list.iter().map(|b| b.url.len() + b.title.len() + b.folder.len()).sum::<usize>();
        assert_eq!(all.bytes, bytes);
    }

    #[test]
    fn the_bar_has_pages_and_folders() {
        let mut all = Bookmarks::default();
        for (url, folder) in [("https://a.test/", "Bookmarks bar"), ("https://b.test/", "Bookmarks bar / Work"), ("https://c.test/", ""), ("https://d.test/", "Work"), ("https://e.test/", "Bookmarks barn")] {
            assert!(all.add(url, "", folder));
        }
        let names: Vec<&str> = all.bar().iter().map(|s| match s { Stand::Page(b) => &*b.url, Stand::Folder(f) => f }).collect();
        assert_eq!(names, ["https://a.test/", "Work", "https://c.test/", "Bookmarks barn"]);
        assert_eq!(all.in_folder("Work").map(|b| &*b.url).collect::<Vec<_>>(), ["https://b.test/", "https://d.test/"]);
        // In the list each folder is there once.
        all.add("https://f.test/", "", "Work");
        let page = crate::pages::percent_decode(&all.page(true));
        assert_eq!(page.matches("<h2>Work</h2>").count(), 1);
        assert!(page.contains("Hide the bookmark bar"));
        assert!(all.edit_page("https://a.test/").is_some() && all.edit_page("https://x.test/").is_none());
    }

    #[test]
    fn what_is_in_the_bar_can_be_put_elsewhere() {
        let mut all = Bookmarks::default();
        for (url, folder) in [("https://a.test/", ""), ("https://b.test/", "Work"), ("https://c.test/", ""), ("https://d.test/", "Work"), ("https://e.test/", "Home")] {
            assert!(all.add(url, "", folder));
        }
        let order = |all: &Bookmarks| all.list.iter().map(|b| b.url[8..9].to_owned()).collect::<String>();
        assert!(all.put_before(Spot::Page("https://c.test/"), Some(Spot::Page("https://a.test/"))));
        assert_eq!(order(&all), "cabde");
        assert!(all.put_before(Spot::Folder("Work"), Some(Spot::Page("https://c.test/"))));
        assert_eq!(order(&all), "bdcae");
        assert!(all.put_before(Spot::Page("https://c.test/"), None));
        assert_eq!(order(&all), "bdaec");
        assert!(all.put_before(Spot::Page("https://c.test/"), Some(Spot::Folder("Home"))));
        assert_eq!(order(&all), "bdace");
        let revision = all.revision();
        // Where it is already, itself, and what is not there.
        for (what, next) in [("https://a.test/", "https://c.test/"), ("https://a.test/", "https://a.test/"), ("https://x.test/", "https://a.test/"), ("https://a.test/", "https://b.test/")] {
            assert!(!all.put_before(Spot::Page(what), Some(Spot::Page(next))), "{what} {next}");
        }
        assert_eq!((order(&all).as_str(), all.revision(), all.len()), ("bdace", revision, 5));
    }

    #[test]
    fn a_title_cannot_inject_markup() {
        let mut all = Bookmarks::default();
        all.add("https://a.test/?\"<x>", "<script>x</script>", "<img>");
        let page = crate::pages::percent_decode(&all.page(false));
        assert!(!page.contains("<script>") && !page.contains("<img>") && !page.contains("<x>"));
    }
}
