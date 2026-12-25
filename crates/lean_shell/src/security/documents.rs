//! The documents that the browser has given to one page process: that of the
//! tab, and those of the frames in it. All of them are of one site.
//!
//! **A document of another site never gets into the process.** The browser
//! fetches it as any other, sees where the redirects have led, and hands it
//! over only if that is the site of the page. Such a frame has to live in a
//! process of its own, which does not exist yet; until then it stays empty.
//!
//! The page process names documents by numbers. That only chooses among those
//! it has anyway: each process has a list of its own. What a document sets with
//! `<meta>` is added to its record ([`Documents::restrict`]); requests, sockets and
//! links that have begun keep the record as it was.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lean_ipc::frame_want::{Framed, Shown, FIRST, UNKNOWN};
use lean_ipc::still::MAX_DOCUMENT;
use lean_ipc::want::{Got, Meta, Want, MAX_HEAD, MAX_HEADER, MAX_HEADERS};
use lean_net::CancelHandle;
use lean_style::Url;

use super::frame::Embedding;
use super::judge::Judge;
use super::navigate::{Confinement, Initiator};
use super::origin::Origin;
use super::page::PageSecurity;
use crate::session::{Arrived, FormBody, Navigation, Reply, SessionOptions};

/// Documents that are kept. The page does not say which of them are gone, so
/// the oldest go, but for that of the tab.
const KEPT: usize = 512;

/// What the browser knows of the documents of one page process.
pub struct Documents {
    /// Where the page is from.
    home: Origin,
    all: Mutex<All>,
    /// It was said that a frame stays empty.
    said: AtomicBool,
}

struct All {
    /// That of the tab.
    first: Arc<Judge>,
    /// Those of frames, and the last number that was given to one.
    framed: BTreeMap<u32, Arc<Judge>>,
    last: u32,
}

impl Documents {
    /// Of a process that shows this document in a tab.
    pub fn new(first: Judge) -> Documents {
        // By the address: a sandbox takes the origin away, not the site.
        let home = Origin::of(first.security.url());
        let all = All { first: Arc::new(first), framed: BTreeMap::new(), last: FIRST };
        Documents { home, all: Mutex::new(all), said: AtomicBool::new(false) }
    }

    fn lock(&self) -> MutexGuard<'_, All> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The document of the tab.
    pub fn first(&self) -> Arc<Judge> {
        self.lock().first.clone()
    }

    /// The one with a number, unless it is long gone.
    pub fn get(&self, number: u32) -> Option<Arc<Judge>> {
        if number == FIRST {
            return Some(self.first());
        }
        self.lock().framed.get(&number).cloned()
    }

    /// Holds against a document what it has set itself, for what it asks for from
    /// now on. This only ever forbids more. One that is gone asks for nothing.
    pub fn restrict(&self, number: u32, meta: &Meta) {
        let all = &mut *self.lock();
        let judge = if number == FIRST { Some(&mut all.first) } else { all.framed.get_mut(&number) };
        if let Some(judge) = judge {
            Arc::make_mut(judge).restrict(meta);
        }
    }

    /// `None` if the numbers are used up.
    fn add(&self, judge: Judge) -> Option<u32> {
        let mut all = self.lock();
        let number = all.last.checked_add(1).filter(|n| *n != UNKNOWN)?;
        all.last = number;
        all.framed.insert(number, Arc::new(judge));
        if all.framed.len() > KEPT {
            all.framed.pop_first();
        }
        Some(number)
    }

    /// Who leads somewhere. An unknown document is a stranger: it has no address
    /// that anybody hears of, and gets the cookies of a stranger.
    fn initiator(&self, number: u32, form: bool) -> Option<Initiator> {
        if number == UNKNOWN {
            let (nowhere, first) = (Url::parse("data:,").ok()?, self.first());
            let again = Initiator::again(nowhere, first.security.space());
            return Some(Initiator { sandbox: first.security.tab().clone(), may_save: false, ..again });
        }
        let by = self.get(number)?;
        Some(if form { by.security.as_form_initiator() } else { by.security.as_initiator() })
    }

    /// Where a document of the page wants the tab, or a new one, to go. `None` for
    /// an address that a page does not lead to.
    pub fn navigation(&self, by: u32, url: &str, post: Option<(String, Vec<u8>)>, form: bool, new_tab: bool) -> Option<Navigation> {
        let to = Url::parse(url).ok()?;
        if !matches!(to.scheme(), "http" | "https") && to.as_str() != "about:blank" {
            return None;
        }
        // Nothing but a form has a body.
        let mut initiator = self.initiator(by, form || post.is_some())?;
        if new_tab {
            // The sandbox of a document goes along into tabs that it opens. That
            // of an unknown one is not known.
            initiator.sandbox = self.get(by)?.security.sandbox_of_popups();
        }
        let post = match post {
            Some((kind, bytes)) => Some(form_body(kind, bytes)?),
            None => None,
        };
        Some(Navigation { url: to.into(), post, initiator: Some(initiator), ..Navigation::default() })
    }

    /// Fetches what the page process wants, and returns what it may have.
    pub fn fetch(&self, mut want: Want) -> Result<(Got, Vec<u8>), String> {
        let judge = self.get(want.document).ok_or("a request of a document that is gone")?;
        match want.frame.take() {
            Some(frame) => self.frame(&judge, want, frame),
            None => judge.fetch(want),
        }
    }

    /// Whether a document from there may be in the process.
    fn is_home(&self, url: &Url) -> bool {
        self.home.same_site(&Origin::of(url))
    }

    /// What the page hears of a frame of another site. It is said here once, as a
    /// page can have any number of them.
    fn stays_empty(&self) -> String {
        if !self.said.swap(true, Ordering::Relaxed) {
            eprintln!("leanium: note: a frame of another site in {} stays empty: it needs a process of its own", self.first().url());
        }
        "a frame of another site needs a process of its own, which there is not yet".into()
    }

    /// The document of a frame in the one of `judge`.
    fn frame(&self, judge: &Judge, want: Want, frame: Framed) -> Result<(Got, Vec<u8>), String> {
        let url = Url::parse(&want.url).map_err(|e| e.to_string())?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("the URL is not allowed".into());
        }
        let at_home = self.is_home(&url);
        // The page hears of refusals in its own process, not here.
        let embedding = Embedding::new(&judge.security.silent(), None).within(&Confinement::from_words(&frame.sandbox));
        let post = if want.method == "POST" {
            let kind = want.headers.into_iter().find(|(name, _)| name.eq_ignore_ascii_case("content-type"));
            let kind = kind.map(|(_, kind)| kind).unwrap_or_default();
            Some(form_body(kind, want.body).ok_or("no form sends that")?)
        } else {
            None
        };
        let initiator = self.initiator(frame.led_by, frame.form || post.is_some()).ok_or("led by a document that is gone")?;
        let to = Navigation { url: url.into(), post, initiator: Some(initiator), ..Navigation::default() };
        let options = SessionOptions::default();
        let reply = Arrived::fetch_for(&judge.client, &to, options, Some(&embedding), CancelHandle::new());
        let arrived = match reply {
            Ok(Reply::Page(arrived)) if self.is_home(arrived.security().url()) => *arrived,
            // What came of it is not for the page to know: whether the user is
            // signed in there, for instance.
            Ok(Reply::Page(_)) => return Err(self.stays_empty()),
            _ if !at_home => return Err(self.stays_empty()),
            Ok(Reply::Nothing) => return Ok((Got { status: 204, ..Got::default() }, Vec::new())),
            // Dropped, which ends the request.
            Ok(Reply::File(_)) => return Err("what is no page is not shown or saved in a frame of a page process yet".into()),
            Err(why) => return Err(why.to_string()),
        };
        let own = arrived.judge();
        let (whole, referrer) = arrived.into_framed(MAX_DOCUMENT)?;
        // One that is left out would not hold.
        let all: usize = whole.headers.iter().map(|(name, value)| name.len() + value.len() + 8).sum();
        let long = whole.headers.iter().any(|(name, value)| name.len().max(value.len()) > MAX_HEADER);
        if long || all > MAX_HEAD || whole.headers.len() > MAX_HEADERS {
            return Err("the policy of the document is too long".into());
        }
        let length = u32::try_from(whole.bytes.len()).map_err(|e| e.to_string())?;
        let document = self.add(own).ok_or("too many documents")?;
        let shown = Some(Shown { document, kind: whole.kind, referrer });
        let got = Got { status: 200, headers: whole.headers, final_url: whole.url, charset: whole.charset, length, shown, ..Got::default() };
        Ok((got, whole.bytes))
    }
}

/// What a form sends. `None` for a type that no form has: another site would
/// get, with cookies, what it is otherwise asked about before.
fn form_body(kind: String, bytes: Vec<u8>) -> Option<FormBody> {
    let bare = kind.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let known = matches!(bare.as_str(), "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain");
    (known && kind.bytes().all(|b| (0x20..0x7f).contains(&b))).then(|| FormBody { kind, bytes, files: Vec::new() })
}

impl PageSecurity {
    /// In a page process: the number by which the browser knows the document.
    pub(crate) fn numbered(mut self, number: u32) -> PageSecurity {
        self.document = Some(number);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn documents(page: &str, headers: &[(&str, &str)]) -> Documents {
        let headers: Vec<_> = headers.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        let client = Arc::new(lean_net::Client::new(lean_net::ClientConfig::default()));
        Documents::new(Judge { security: PageSecurity::new(&Url::parse(page).unwrap(), &headers, None), client })
    }

    fn frame(url: &str) -> Want {
        Want { url: url.into(), frame: Some(Framed::default()), ..Want::default() }
    }

    #[test]
    fn the_browser_asks_the_policies_that_it_knows() {
        let all = documents("https://a.test/", &[("content-security-policy", "frame-src 'none'")]);
        // Refused before anything is sent.
        assert!(all.fetch(frame("https://a.test/in")).is_err_and(|why| why.contains("ecurity policy")));
        let all = documents("https://a.test/", &[]);
        // Refused as well, but the page does not hear why.
        assert!(all.fetch(frame("http://a.test/in")).is_err_and(|why| why.contains("another site")));
        assert!(all.fetch(frame("file:///etc/hosts")).is_err());
        assert!(all.fetch(Want { document: 3, ..frame("https://a.test/in") }).is_err_and(|why| why.contains("gone")));
    }

    #[test]
    fn who_leads_is_known_by_number() {
        let all = documents("https://a.test/", &[("content-security-policy", "sandbox allow-popups allow-same-origin")]);
        let first = all.navigation(FIRST, "https://b.test/", None, false, false).unwrap().initiator.unwrap();
        assert_eq!(first.url.as_str(), "https://a.test/");
        // Its sandbox goes along into a new tab.
        let popup = all.navigation(FIRST, "https://b.test/", None, false, true).unwrap().initiator.unwrap();
        assert!(popup.sandbox.sandboxes("allow-scripts"));
        let stranger = all.navigation(UNKNOWN, "https://b.test/", None, false, false).unwrap().initiator.unwrap();
        assert!(stranger.origin.is_opaque() && stranger.url.as_str() == "data:,");
        assert!(all.navigation(UNKNOWN, "https://b.test/", None, false, true).is_none());
        assert!(all.navigation(7, "https://b.test/", None, false, false).is_none());
    }

    #[test]
    fn only_what_forms_send_is_sent() {
        for good in ["application/x-www-form-urlencoded", "multipart/form-data; boundary=x", "text/plain"] {
            assert!(form_body(good.into(), Vec::new()).is_some(), "{good}");
        }
        for bad in ["", "application/json", "text/plain\r\nCookie: a", "text/plain, application/json"] {
            assert!(form_body(bad.into(), Vec::new()).is_none(), "{bad:?}");
        }
        let all = documents("https://a.test/", &[]);
        let post = Some(("application/json".to_owned(), Vec::new()));
        assert!(all.navigation(FIRST, "https://b.test/", post, true, false).is_none());
    }

    #[test]
    fn what_a_document_sets_holds_for_that_one() {
        let all = documents("https://a.test/", &[]);
        let headers = [("content-security-policy".to_owned(), "sandbox allow-scripts allow-same-origin".to_owned())];
        let security = PageSecurity::new(&Url::parse("https://a.test/in").unwrap(), &headers, None);
        let framed = all.add(Judge { security, client: all.first().client.clone() }).unwrap();
        let socket = |by: &Judge| by.socket("wss://b.test/", Vec::new(), Arc::default(), Arc::new(|| ())).err();
        let before = all.get(framed).unwrap();
        all.restrict(framed, &Meta::Policy("connect-src 'none'; frame-src 'none'".into()));
        // For its sockets and its frames, but not for those of the page around it.
        assert!(socket(&all.get(framed).unwrap()).is_some_and(|why| why.contains("ecurity policy")));
        assert!(all.fetch(Want { document: framed, ..frame("https://a.test/deep") }).is_err_and(|why| why.contains("ecurity policy")));
        assert!(all.first().security.policies().is_empty());
        // What has begun goes on by what it has begun with.
        assert_eq!(before.security.policies().len(), 1);
        // One that nobody has a record of changes nothing.
        all.restrict(framed + 1, &Meta::Policy("connect-src 'none'".into()));
        assert!(all.first().security.policies().is_empty() && all.get(framed + 1).is_none());
        // Dialogs and files go by the sandbox of the document that wants them.
        let framed = all.get(framed).unwrap();
        assert!(!framed.may_ask() && !framed.may_save() && framed.download("https://a.test/x", String::new()).is_none());
        assert!(all.first().may_ask() && all.first().download("https://a.test/x", String::new()).is_some());
    }

    #[test]
    fn the_oldest_documents_go() {
        let all = documents("https://a.test/", &[]);
        let judge = || Judge { security: all.first().security.clone(), client: all.first().client.clone() };
        for _ in 0..KEPT + 2 {
            assert!(all.add(judge()).is_some());
        }
        assert!(all.get(FIRST).is_some() && all.get(1).is_none() && all.get(2).is_none() && all.get(3).is_some());
    }
}
