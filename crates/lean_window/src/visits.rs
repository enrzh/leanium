//! The pages that the user has been to: one line for each address, with its title, when it
//! was shown last and how often. The address bar finds them again, and `about:history` lists
//! them. Kept in the profile, if that keeps anything.

use lean_net::Profile;
use lean_style::Url;

use crate::bookmarks::{line, rank};
use crate::pages::{data_url, escape, STYLE};

const HEAD: &str = "leanium-visits 1";
const FILE: &str = "visits";
/// Addresses that are kept. The one that was not shown for the longest time goes first.
const MOST: usize = 5000;
/// Longer addresses are left out: nobody types them, and a page can make any number.
const MAX_URL: usize = 2048;
/// Bytes of the file: more than there ever are.
const MAX_FILE: usize = MOST * (MAX_URL + 900) + 64;
/// Lines of the page.
const LISTED: usize = 1000;

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;

#[derive(Clone, Debug, PartialEq)]
struct Visit {
    url: String,
    title: String,
    /// In seconds since 1970.
    last: u64,
    count: u32,
}

/// Something that matches what was typed.
#[derive(Debug, PartialEq)]
pub(crate) struct Match {
    /// The best is 0.
    pub rank: u8,
    /// More is better, among those of the same rank.
    pub weight: u32,
    pub url: String,
    pub title: String,
}

/// Those shown last are at the end.
#[derive(Default)]
pub(crate) struct Visits {
    list: Vec<Visit>,
}

/// The address as it is kept: one of the web, without a name and password in it.
fn address(url: &str) -> Option<String> {
    if url.len() > MAX_URL {
        return None;
    }
    let mut url = Url::parse(url).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?;
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    Some(String::from(url)).filter(|u| u.len() <= MAX_URL)
}

/// The origin of an address of the list, with its host and port.
fn origin(url: &str) -> Option<(&str, &str)> {
    let from = url.find("://")? + 3;
    let rest = url.get(from..)?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    Some((url.get(..from + end)?, rest.get(..end)?))
}

impl Visits {
    pub fn load(profile: &Profile) -> Visits {
        profile.read_own(FILE, MAX_FILE).map(|b| Visits::parse(&b)).unwrap_or_default()
    }

    /// False if nothing is kept beyond this window.
    pub fn keep(&self, profile: &Profile) -> bool {
        profile.write_own(FILE, &self.to_bytes()).is_ok()
    }

    /// Forgets all, also in the profile.
    pub fn clear(&mut self, profile: &Profile) {
        self.list.clear();
        let _ = profile.remove_own(FILE);
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn contains(&self, url: &str) -> bool {
        address(url).is_some_and(|u| self.list.iter().any(|v| v.url == u))
    }

    /// A page was shown at `now`. False if it is none that is kept.
    pub fn add(&mut self, url: &str, title: &str, now: u64) -> bool {
        let Some(url) = address(url) else { return false };
        let old = self.list.iter().rposition(|v| v.url == url).map(|at| self.list.remove(at));
        if self.list.len() >= MOST {
            self.list.remove(0);
        }
        let mut title = line(title);
        let mut count = 1;
        if let Some(old) = old {
            count = old.count.saturating_add(1);
            if title.is_empty() {
                title = old.title;
            }
        }
        self.list.push(Visit { url, title, last: now, count });
        true
    }

    /// The page at this address has another title now. False if nothing has changed.
    pub fn rename(&mut self, url: &str, title: &str) -> bool {
        let title = line(title);
        if title.is_empty() {
            return false;
        }
        let Some(url) = address(url) else { return false };
        let Some(v) = self.list.iter_mut().rev().find(|v| v.url == url && v.title != title) else { return false };
        v.title = title;
        true
    }

    /// Up to `most` pages that have every word of `typed` in their address or title.
    pub fn matching(&self, typed: &str, most: usize) -> Vec<Match> {
        let typed = typed.trim().to_lowercase();
        let words: Vec<&str> = typed.split_whitespace().collect();
        let mut found: Vec<(u8, u32, &Visit)> = Vec::new();
        for v in self.list.iter().rev() {
            if let Some(rank) = rank(&v.url, &v.title, &typed, &words) {
                found.push((rank, v.count, v));
            }
        }
        // Those shown last come first among the same.
        found.sort_by_key(|f| (f.0, std::cmp::Reverse(f.1)));
        let whole = |(rank, weight, v): (u8, u32, &Visit)| Match { rank, weight, url: v.url.clone(), title: v.title.clone() };
        found.into_iter().take(most).map(whole).collect()
    }

    /// The host that begins with what was typed and that the user goes to most, as it is to be
    /// written behind that, and the address of its first page.
    pub fn site(&self, typed: &str) -> Option<(String, String)> {
        let typed = typed.to_ascii_lowercase();
        if typed.is_empty() || !typed.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':')) {
            return None;
        }
        // By origin, so that nobody is led from `https` to `http`.
        let mut sites: std::collections::HashMap<&str, (&str, u32)> = std::collections::HashMap::new();
        for v in &self.list {
            let Some((origin, host)) = origin(&v.url) else { continue };
            let bare = host.strip_prefix("www.").unwrap_or(host);
            let Some(shown) = [bare, host].into_iter().find(|h| h.starts_with(&typed)) else { continue };
            let count = &mut sites.entry(origin).or_insert((shown, 0)).1;
            *count = count.saturating_add(v.count);
        }
        let best = sites.into_iter().max_by(|(a, x), (b, y)| x.1.cmp(&y.1).then_with(|| b.len().cmp(&a.len())).then_with(|| b.cmp(a)))?;
        let (origin, (shown, _)) = best;
        Some((shown.to_owned(), format!("{origin}/")))
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = format!("{HEAD}\n");
        for v in &self.list {
            out.push_str(&format!("{}\t{}\t{}\t{}\n", v.last, v.count, v.url, v.title));
        }
        out.into_bytes()
    }

    fn parse(bytes: &[u8]) -> Visits {
        let text = String::from_utf8_lossy(bytes);
        let mut lines = text.lines();
        let mut all = Visits::default();
        if lines.next() != Some(HEAD) {
            return all;
        }
        for l in lines.take(MOST) {
            let mut fields = l.splitn(4, '\t');
            let last = fields.next().and_then(|f| f.parse().ok());
            let count = fields.next().and_then(|f| f.parse().ok());
            let url = fields.next().and_then(address);
            if let (Some(last), Some(count), Some(url)) = (last, count, url) {
                all.list.push(Visit { url, title: line(fields.next().unwrap_or("")), last, count });
            }
        }
        all
    }

    /// The contents of `about:history` at `now`.
    pub fn page(&self, now: u64) -> String {
        let mut html = format!("<!doctype html><meta charset=utf-8><title>History</title>{STYLE}<main><h1>History</h1>");
        if self.list.is_empty() {
            html.push_str("<p>Nothing yet.</p>");
        }
        let mut last = "";
        for v in self.list.iter().rev().take(LISTED) {
            let when = match now.saturating_sub(v.last) {
                0..HOUR => "Last hour",
                HOUR..DAY => "Last 24 hours",
                age if age < 7 * DAY => "Last 7 days",
                age if age < 30 * DAY => "Last 30 days",
                _ => "Older",
            };
            if when != last {
                last = when;
                html.push_str(&format!("<h2>{when}</h2>"));
            }
            let title = if v.title.is_empty() { &v.url } else { &v.title };
            let url = escape(&v.url);
            html.push_str(&format!("<p><a href=\"{url}\">{}</a><br><small>{url}</small></p>", escape(title)));
        }
        if self.list.len() > LISTED {
            html.push_str(&format!("<p>The address bar finds {} older ones.</p>", self.list.len() - LISTED));
        }
        data_url(&html)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_for_each_address() {
        let mut all = Visits::default();
        for bad in ["about:newtab", "data:text/html,x", "file:///x", "blob:https://a.test/1", &format!("https://a.test/{}", "x".repeat(MAX_URL))] {
            assert!(!all.add(bad, "x", 1), "{bad}");
        }
        assert!(all.add("https://me:secret@a.test/", "A\tb", 1));
        assert!(all.add("https://b.test/", "B", 2) && all.add("https://a.test/", "", 3));
        assert_eq!(all.len(), 2);
        assert_eq!(all.list[1], Visit { url: "https://a.test/".into(), title: "A b".into(), last: 3, count: 2 });
        assert!(all.rename("https://b.test/", "New") && !all.rename("https://b.test/", "New") && !all.rename("https://c.test/", "C"));
        assert_eq!(Visits::parse(&all.to_bytes()).list, all.list);
        for i in 0..MOST {
            all.add(&format!("https://c.test/{i}"), "", 4);
        }
        assert!(all.len() == MOST && !all.contains("https://a.test/") && all.contains("https://c.test/0"));
        assert!(all.to_bytes().len() < MAX_FILE);
    }

    #[test]
    fn damage_is_left_out() {
        assert_eq!(Visits::parse(b"something else\n1\t1\thttps://a.test/\tA").len(), 0);
        let text = format!("{HEAD}\n1\t1\tjavascript:x\tA\nx\t1\thttps://a.test/\tA\n1\n\n5\t2\thttps://b.test/\n");
        let all = Visits::parse(text.as_bytes());
        assert_eq!(all.list, [Visit { url: "https://b.test/".into(), title: String::new(), last: 5, count: 2 }]);
    }

    #[test]
    fn what_is_used_most_comes_first() {
        let mut all = Visits::default();
        for (url, times) in [("https://www.git.test/a", 1), ("https://gitlab.test/", 3), ("http://git.test/", 1), ("https://x.test/git", 9)] {
            for _ in 0..times {
                all.add(url, "", 1);
            }
        }
        let urls: Vec<String> = all.matching("git", 3).into_iter().map(|m| m.url).collect();
        assert_eq!(urls, ["https://gitlab.test/", "http://git.test/", "https://www.git.test/a"]);
        assert_eq!(all.matching("x git", 9).len(), 1);
        assert!(all.matching("  ", 9).is_empty());
        assert_eq!(all.site("GIT"), Some(("gitlab.test".into(), "https://gitlab.test/".into())));
        assert_eq!(all.site("www.g"), Some(("www.git.test".into(), "https://www.git.test/".into())));
        assert!(all.site("").is_none() && all.site("git lab").is_none() && all.site("https://git").is_none() && all.site("lab").is_none());
    }

    #[test]
    fn a_title_cannot_inject_markup() {
        let mut all = Visits::default();
        all.add("https://a.test/?\"<x>", "<script>x</script>", 10);
        let page = crate::pages::percent_decode(&all.page(20));
        assert!(page.contains("Last hour") && !page.contains("<script>") && !page.contains("<x>"));
        assert!(crate::pages::percent_decode(&all.page(10 + 40 * DAY)).contains("Older"));
    }
}
