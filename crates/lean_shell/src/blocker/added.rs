//! What extensions have to do with requests: rules of their own, which refuse as those of the
//! lists do, whether the user has turned the blocker on or not, and a look at what pages ask for.
//!
//! The browser has all of this. In a page process there is neither, so nothing is looked at twice.

use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use lean_net::{LoginFor, Profile};
use lean_style::Url;

use super::{rule, Asked, Blocker, Kind, Table, Tally};

/// Rules that an extension has brought.
#[derive(Clone)]
pub struct Added {
    /// Whose they are.
    pub owner: String,
    /// Later ones have a higher number.
    pub number: u64,
    /// `None` if there are none any more.
    pub table: Option<Arc<Table>>,
    /// The only sites, with all below them, on whose pages they count; `None` for all.
    pub sites: Option<Vec<String>>,
}

/// What has become of a request.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// It is about to be made.
    Begins,
    /// The answer leads to this address, and has this status.
    Leads(String, u16),
    /// There is an answer with this status.
    Ends(u16),
    /// There is none, or the page does not get it.
    Fails,
}

/// A request of a page.
#[derive(Clone, Debug, PartialEq)]
pub struct Sight {
    /// The same for all steps of one.
    pub number: u64,
    /// The number of the page, see [`Tally::set_page`]. Zero if it is not known yet.
    pub page: u64,
    /// The address of the document that makes it; empty for the page itself.
    pub by: String,
    /// Where it goes.
    pub url: String,
    /// What it is for, as rules call it, or `document`.
    pub kind: &'static str,
    /// The method.
    pub method: String,
    /// What has happened.
    pub step: Step,
}

/// Who looks at the requests. It is called by the threads that make them.
pub type Watch = Arc<dyn Fn(Sight) + Send + Sync>;

fn name_of(kind: Kind) -> &'static str {
    match kind {
        Kind::Script => "script",
        Kind::Image => "image",
        Kind::Style => "stylesheet",
        Kind::Font => "font",
        Kind::Media => "media",
        Kind::Object => "object",
        Kind::Xhr => "xmlhttprequest",
        Kind::Socket => "websocket",
        Kind::Ping => "ping",
        Kind::Frame => "subdocument",
    }
}

impl Tally {
    /// The number that the browser knows the page by.
    pub fn set_page(&self, page: u64) {
        self.page.store(page, Ordering::Relaxed);
    }
}

impl Blocker {
    /// Puts the rules of an extension in place of those that it had, if these are not older.
    pub fn set_added(&self, added: Added) {
        let mut all = self.added.lock().unwrap_or_else(PoisonError::into_inner);
        if all.iter().any(|a| a.owner == added.owner && a.number > added.number) {
            return;
        }
        let mut new: Vec<Added> = all.iter().filter(|a| a.owner != added.owner).cloned().collect();
        // One without rules stays, so that older ones that come late do not count.
        new.push(added);
        self.has_added.store(new.iter().any(|a| a.table.is_some()), Ordering::Release);
        *all = Arc::new(new);
    }

    /// Whether a rule of an extension refuses a request, see [`Blocker::refuses`].
    pub(crate) fn refuses_too(&self, page: &Tally, by: &Url, url: &Url, kind: Kind) -> bool {
        if !self.has_added.load(Ordering::Acquire) {
            return false;
        }
        let all = self.added.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let host = page.top.host_str().unwrap_or("");
        let is_there = |sites: &Option<Vec<String>>| sites.as_ref().is_none_or(|all| all.iter().any(|s| host == s || host.strip_suffix(s.as_str()).is_some_and(|h| h.ends_with('.'))));
        all.iter().filter(|a| is_there(&a.sites)).filter_map(|a| a.table.as_ref()).any(|table| {
            table.of_page(page.top.as_str(), host) & rule::DOCUMENT == 0 && super::asked(by, url, kind, |asked: &Asked| table.refuses(asked))
        })
    }

    /// Has somebody look at the requests, or nobody any more.
    pub fn set_watch(&self, watch: Option<Watch>) {
        let mut there = self.watch.lock().unwrap_or_else(PoisonError::into_inner);
        self.is_watched.store(watch.is_some(), Ordering::Release);
        *there = watch;
    }

    fn watch(&self) -> Option<Watch> {
        if !self.is_watched.load(Ordering::Acquire) {
            return None;
        }
        self.watch.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

fn next() -> u64 {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    LAST.fetch_add(1, Ordering::Relaxed)
}

/// Tells the one who looks of the steps of a request. If it is dropped before the end, the request
/// has failed.
pub(crate) struct Seen(Option<(Watch, Sight)>);

impl Seen {
    /// The document of the page with this number is asked for. Without one nobody is told.
    pub(crate) fn begin_page(profile: &Profile, page: u64, url: &Url, method: &str) -> Seen {
        let sight = |url: &Url| Sight { number: next(), page, by: String::new(), url: url.to_string(), kind: "document", method: method.to_owned(), step: Step::Begins };
        if page == 0 { Seen(None) } else { Seen::tell(profile, url, sight) }
    }

    pub(crate) fn begin(profile: &Profile, page: &Tally, by: &Url, url: &Url, kind: Kind, method: &str) -> Seen {
        Seen::tell(profile, url, |url| Sight {
            number: next(),
            page: page.page.load(Ordering::Relaxed),
            by: by.to_string(),
            url: url.to_string(),
            kind: name_of(kind),
            method: method.to_ascii_uppercase(),
            step: Step::Begins,
        })
    }

    fn tell(profile: &Profile, url: &Url, sight: impl FnOnce(&Url) -> Sight) -> Seen {
        let watch = profile.known_companion::<Blocker>().and_then(|b| b.watch());
        let Some(watch) = watch.filter(|_| matches!(url.scheme(), "http" | "https")) else { return Seen(None) };
        let sight = sight(url);
        watch(sight.clone());
        Seen(Some((watch, sight)))
    }

    /// For a server that wants a name and a password: only who looks at the request may know them.
    pub(crate) fn login(&self) -> Option<LoginFor> {
        self.0.as_ref().map(|(_, s)| LoginFor { number: s.number, page: s.page, by: s.by.clone(), kind: s.kind })
    }

    pub(crate) fn leads(&mut self, to: &Url, status: u16) {
        if let Some((watch, sight)) = &mut self.0 {
            watch(Sight { step: Step::Leads(to.to_string(), status), ..sight.clone() });
            sight.url = to.to_string();
        }
    }

    pub(crate) fn ends(&mut self, status: u16) {
        if let Some((watch, sight)) = self.0.take() {
            watch(Sight { step: Step::Ends(status), ..sight });
        }
    }
}

impl Drop for Seen {
    fn drop(&mut self) {
        if let Some((watch, sight)) = self.0.take() {
            watch(Sight { step: Step::Fails, ..sight });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::blocker::Builder;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn rules_of_an_extension_count_on_their_sites_only() {
        let profile = Profile::ephemeral();
        let blocker = Blocker::of(&profile);
        let page = |top: &str| Tally::of(&url(top));
        let refuses = |top: &str, to: &str| blocker.refuses_too(&page(top), &url(top), &url(to), Kind::Script);
        let table = |text: &str| {
            let mut b = Builder::default();
            b.add(text);
            b.build().map(Arc::new)
        };
        let added = |number, table, sites| Added { owner: "a".into(), number, table, sites };
        assert!(!refuses("https://a.test/", "https://ads.test/x.js"));
        blocker.set_added(added(2, table("||ads.test^\n@@||free.test^$document"), Some(vec!["a.test".into(), "free.test".into()])));
        assert!(refuses("https://a.test/", "https://ads.test/x.js") && refuses("https://b.a.test/", "https://ads.test/x.js") && !blocker.is_on());
        assert!(!refuses("https://ba.test/", "https://ads.test/x.js") && !refuses("https://free.test/", "https://ads.test/x.js"));
        // What comes late does not count.
        blocker.set_added(added(1, None, None));
        assert!(refuses("https://a.test/", "https://ads.test/x.js"));
        blocker.set_added(added(3, None, None));
        assert!(!refuses("https://a.test/", "https://ads.test/x.js"));
    }

    #[test]
    fn a_request_is_seen_to_its_end() {
        let profile = Profile::ephemeral();
        let page = Tally::of(&url("https://a.test/"));
        page.set_page(7);
        let begin = || Seen::begin(&profile, &page, &page.top, &url("https://b.test/x"), Kind::Xhr, "post");
        assert!(begin().0.is_none());
        let all = Arc::new(Mutex::new(Vec::new()));
        let own = all.clone();
        Blocker::of(&profile).set_watch(Some(Arc::new(move |s: Sight| own.lock().unwrap().push(s))));
        let mut seen = begin();
        seen.leads(&url("https://b.test/y"), 302);
        seen.ends(200);
        drop(seen);
        drop(begin());
        let all = std::mem::take(&mut *all.lock().unwrap());
        let steps: Vec<_> = all.iter().map(|s| s.step.clone()).collect();
        assert_eq!(steps, [Step::Begins, Step::Leads("https://b.test/y".into(), 302), Step::Ends(200), Step::Begins, Step::Fails]);
        assert!(all.iter().all(|s| s.page == 7 && s.method == "POST" && s.kind == "xmlhttprequest") && all[2].url.ends_with("/y") && all[0].number == all[2].number);
    }

    #[test]
    fn the_document_of_a_tab_is_seen_with_its_page() {
        let profile = Profile::ephemeral();
        let all = Arc::new(Mutex::new(Vec::new()));
        let own = all.clone();
        Blocker::of(&profile).set_watch(Some(Arc::new(move |s: Sight| own.lock().unwrap().push(s))));
        // It is of no tab, or not from the web.
        assert!(Seen::begin_page(&profile, 0, &url("https://a.test/"), "GET").0.is_none());
        assert!(Seen::begin_page(&profile, 7, &url("about:blank"), "GET").0.is_none());
        let mut seen = Seen::begin_page(&profile, 7, &url("https://a.test/"), "GET");
        let login = seen.login().unwrap();
        seen.ends(404);
        assert!(seen.login().is_none());
        let all = std::mem::take(&mut *all.lock().unwrap());
        assert!(all.len() == 2 && all[1].step == Step::Ends(404) && all.iter().all(|s| s.page == 7 && s.kind == "document" && s.by.is_empty()));
        assert_eq!((login.number, login.page, login.kind), (all[0].number, 7, "document"));
    }
}
