//! What `<link rel=preload>` and `modulepreload` have sent for, until the real request comes.
//!
//! A preload goes through [`super::fetch`] like any request of its kind, so nothing is decided
//! here about what the page may load. Only what the page gets of an answer twice is: the real
//! request takes it once, if it is for the same URL and kind, with the same mode and
//! credentials, and if the policies would not have asked for more:
//!
//! * no policy was added since;
//! * the preload was allowed without a nonce and `integrity`, or with those of the real request.
//!
//! `referrerpolicy` is not compared, as in the standard: the key of a preload is its URL,
//! destination, mode and credentials (HTML, "create a preload key"). The page has asked for
//! both requests itself, so the server hears nothing that the page did not let it hear.
//!
//! So where a redirect has led is allowed for the real request, too. Its own URL, the type
//! and `integrity` of what has come are looked at again for it.
//!
//! In a page process this is there and not in the browser, which has judged the answer by
//! what it knows before it came, and need not know what a preload is.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_js::{FetchCache, FetchOptions, FetchRedirect};
use lean_net::CancelHandle;
use lean_style::Url;

use super::csp::Policy;
use super::fetch::{Credentials, Destination, Failure, RequestMode, SubresourceRequest, SubresourceResponse};
use super::origin::Origin;
use super::page::PageSecurity;

/// Most answers of a document that are kept, and most bytes of them.
const MAX_KEPT: usize = 64;
const MAX_BYTES: usize = 32 << 20;
/// Most requests that are known at once. Further ones are sent, but nobody gets their answers.
const MAX_KNOWN: usize = 1024;
/// An answer that nobody has asked for by then goes with the next look.
const MAX_AGE: Duration = Duration::from_secs(300);
/// A real request waits no longer for one that is under way: it may never end.
const PATIENCE: Duration = Duration::from_secs(10);
/// How often one that waits looks whether it is cancelled.
const LOOK: Duration = Duration::from_millis(50);

/// The preloads of a document. They go with it.
#[derive(Default)]
pub(super) struct Preloads {
    known: Mutex<Known>,
    changed: Condvar,
}

impl std::fmt::Debug for Preloads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Preloads")
    }
}

#[derive(Default)]
struct Known {
    all: Vec<Entry>,
    last: u64,
}

struct Entry {
    number: u64,
    /// Links that wait for the end.
    users: usize,
    url: Url,
    destination: Destination,
    detail: Option<&'static str>,
    mode: RequestMode,
    credentials: Credentials,
    accept: Option<String>,
    nonce: String,
    integrity: Vec<String>,
    origin: Origin,
    /// Those that the request was judged by.
    policies: Vec<Policy>,
    /// No real request has come yet.
    open: bool,
    /// One waits for the answer.
    wanted: bool,
    state: State,
    since: Instant,
}

enum State {
    /// Not sent yet.
    Queued,
    Flying,
    /// A real request came first and is sent in its place.
    Lent,
    Here(Box<SubresourceResponse>),
    /// The status of the answer, `None` if there was none.
    Over(Option<u16>),
}

/// What there is for a real request.
pub(super) enum Claim {
    None,
    /// The preload waits for this request. Tell it with [`Preloads::give_back`] what came of it.
    Lent(u64),
    Here(Box<SubresourceResponse>),
}

/// Scripts and modules are the same for the policies; what is stricter for modules is their
/// type, which is looked at again.
fn kind_of(destination: Destination) -> Destination {
    if destination == Destination::Module { Destination::Script } else { destination }
}

impl Entry {
    fn is_for(&self, page: &PageSecurity, request: &SubresourceRequest) -> bool {
        self.open
            && self.url == request.url
            && kind_of(self.destination) == kind_of(request.destination)
            && self.detail == request.detail
            && self.mode == request.mode
            && self.credentials == request.credentials
            && self.accept.as_deref().is_some_and(|value| request.effective_accept() == Some(value))
            && self.origin == *page.origin()
            && page.adds_nothing_to(&self.policies)
    }

    /// Gives away the answer, if it is here.
    fn take(&mut self) -> Option<Box<SubresourceResponse>> {
        let State::Here(answer) = &self.state else { return None };
        let status = answer.status();
        match std::mem::replace(&mut self.state, State::Over(Some(status))) {
            State::Here(answer) => Some(answer),
            _ => None,
        }
    }
}

impl Known {
    fn entry(&mut self, number: u64) -> Option<&mut Entry> {
        self.all.iter_mut().find(|e| e.number == number)
    }

    fn tidy(&mut self) {
        self.all.retain(|e| match e.state {
            State::Queued | State::Flying | State::Lent => true,
            State::Here(_) => e.since.elapsed() < MAX_AGE,
            State::Over(_) => e.users > 0,
        });
    }

    /// The bytes and the number of the answers that are kept.
    fn kept(&self) -> (usize, usize) {
        let sizes = self.all.iter().filter_map(|e| match &e.state {
            State::Here(answer) => Some(answer.body_len()),
            _ => None,
        });
        sizes.fold((0, 0), |(bytes, count), size| (bytes.saturating_add(size), count + 1))
    }
}

impl Preloads {
    fn lock(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'g>(&self, known: MutexGuard<'g, Known>, most: Duration) -> MutexGuard<'g, Known> {
        self.changed.wait_timeout(known, most).unwrap_or_else(PoisonError::into_inner).0
    }

    /// A preload is about to be sent. Returns its number, which is that of another one if that
    /// asks for the same.
    fn enter(&self, page: &PageSecurity, request: &SubresourceRequest) -> u64 {
        let known = &mut *self.lock();
        known.tidy();
        let same = |e: &&mut Entry| e.is_for(page, request) && e.destination == request.destination && e.nonce == request.nonce && e.integrity == request.integrity;
        if let Some(entry) = known.all.iter_mut().find(same) {
            entry.users += 1;
            return entry.number;
        }
        // Nobody has this number.
        if known.all.len() >= MAX_KNOWN {
            return 0;
        }
        known.last += 1;
        known.all.push(Entry {
            number: known.last,
            users: 1,
            url: request.url.clone(),
            destination: request.destination,
            detail: request.detail,
            mode: request.mode,
            credentials: request.credentials,
            accept: request.effective_accept().map(str::to_owned),
            nonce: request.nonce.clone(),
            integrity: request.integrity.clone(),
            origin: page.origin().clone(),
            policies: page.policies().to_vec(),
            open: true,
            wanted: false,
            state: State::Queued,
            since: Instant::now(),
        });
        known.last
    }

    /// Makes the request of a preload with `send`, unless that is done elsewhere, and waits
    /// for the end. The answer is kept here; who has the link only hears its status.
    pub(super) fn fill(
        &self,
        number: u64,
        request: &SubresourceRequest,
        deadline: Instant,
        send: impl FnOnce() -> Result<SubresourceResponse, Failure>,
    ) -> Result<SubresourceResponse, Failure> {
        let hollow = |status| Ok(SubresourceResponse::hollow(status));
        let mut known = self.lock();
        let over = loop {
            let Some(entry) = known.entry(number) else { break None };
            match &entry.state {
                State::Queued => {
                    entry.state = State::Flying;
                    // What it is judged by, which script may have added to.
                    entry.nonce.clone_from(&request.nonce);
                    entry.integrity.clone_from(&request.integrity);
                    break None;
                }
                State::Here(answer) => break Some(Some(answer.status())),
                State::Over(status) => break Some(*status),
                State::Flying | State::Lent => {}
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Some(None);
            }
            known = self.wait(known, left);
        };
        if let Some(status) = over {
            if let Some(entry) = known.entry(number) {
                entry.users = entry.users.saturating_sub(1);
            }
            known.tidy();
            return status.map_or_else(|| Err(Failure::Network("the preload has failed".into())), hollow);
        }
        drop(known);

        let result = send();
        let mut known = self.lock();
        let (bytes, count) = known.kept();
        let ended = match result {
            Ok(answer) => {
                let status = answer.status();
                if let Some(entry) = known.entry(number) {
                    let room = count < MAX_KEPT && bytes.saturating_add(answer.body_len()) <= MAX_BYTES;
                    let keep = entry.wanted || entry.open && room;
                    entry.open &= keep;
                    entry.state = if keep { State::Here(Box::new(answer)) } else { State::Over(Some(status)) };
                }
                hollow(status)
            }
            Err(why) => {
                if let Some(entry) = known.entry(number) {
                    (entry.open, entry.state) = (false, State::Over(None));
                }
                Err(why)
            }
        };
        if let Some(entry) = known.entry(number) {
            entry.users = entry.users.saturating_sub(1);
            entry.since = Instant::now();
        }
        // An answer that is waited for is not touched by this.
        known.tidy();
        drop(known);
        self.changed.notify_all();
        ended
    }

    /// Looks whether there is an answer for a real request, or one under way. Waits for that.
    pub(super) fn claim(
        &self,
        page: &PageSecurity,
        request: &SubresourceRequest,
        options: &FetchOptions,
        deadline: Instant,
        cancel: Option<&CancelHandle>,
    ) -> Claim {
        let plain = request.method == "GET"
            && request.body.is_empty()
            && request.headers.iter().all(|(name, _)| name.eq_ignore_ascii_case("accept"))
            && matches!(options.cache, FetchCache::Default | FetchCache::ForceCache)
            && options.redirect == FetchRedirect::Follow;
        // Workers have rules of their own.
        if !plain || page.silent {
            return Claim::None;
        }
        let mut known = self.lock();
        known.tidy();
        let fits = |e: &&mut Entry| {
            e.is_for(page, request)
                && (e.nonce.is_empty() || e.nonce == request.nonce)
                && (e.integrity.is_empty() || e.integrity == request.integrity)
                // Its link must not hear of an error that only this request has.
                && (!matches!(e.state, State::Queued) || e.nonce == request.nonce && e.integrity == request.integrity && e.destination == request.destination)
        };
        let Some(entry) = known.all.iter_mut().find(fits) else { return Claim::None };
        entry.open = false;
        let number = entry.number;
        if matches!(entry.state, State::Queued) {
            entry.state = State::Lent;
            return Claim::Lent(number);
        }
        entry.wanted = true;
        let end = deadline.min(Instant::now() + PATIENCE);
        loop {
            let Some(entry) = known.entry(number) else { return Claim::None };
            if let Some(answer) = entry.take() {
                known.tidy();
                return Claim::Here(answer);
            }
            let left = end.saturating_duration_since(Instant::now());
            let gone = left.is_zero() || cancel.is_some_and(CancelHandle::is_cancelled);
            if gone || !matches!(entry.state, State::Flying) {
                entry.wanted = false;
                return Claim::None;
            }
            known = self.wait(known, left.min(LOOK));
        }
    }

    /// The request that was made in place of the preload has ended, with this status or none.
    /// If it was cancelled, that says nothing: the preload is sent then.
    pub(super) fn give_back(&self, number: u64, status: Option<u16>, cancelled: bool) {
        if let Some(entry) = self.lock().entry(number) {
            entry.state = if cancelled && status.is_none() { State::Queued } else { State::Over(status) };
        }
        self.changed.notify_all();
    }

    fn clear(&self) {
        self.lock().all.retain(|e| !matches!(e.state, State::Here(_)) || e.wanted);
    }
}

impl PageSecurity {
    /// Makes a request that of a `<link rel=preload>` or `modulepreload`. To be called when it
    /// is sent: a real request that is faster takes its place.
    pub(crate) fn note_preload(&self, request: &mut SubresourceRequest) {
        if request.destination == Destination::Module {
            // The nonce and integrity that script has named for it.
            self.complete_request(request);
        }
        request.preload = Some(self.preloads().enter(self, request));
    }

    /// Nobody will ask for what is kept.
    pub(crate) fn drop_preloads(&self) {
        self.preloads().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::origin::ReferrerPolicy;

    const LONG: Duration = Duration::from_secs(5);

    fn page(csp: &str) -> PageSecurity {
        let headers = [("content-security-policy".to_owned(), csp.to_owned())];
        PageSecurity::new(&Url::parse("https://a.test/").unwrap(), &headers, None)
    }

    fn request(kind: Destination) -> SubresourceRequest {
        SubresourceRequest::new(Url::parse("https://a.test/x").unwrap(), kind)
    }

    /// Has a preload arrive.
    fn preload(page: &PageSecurity, mut request: SubresourceRequest) {
        page.note_preload(&mut request);
        let done = page.preloads().fill(request.preload.unwrap(), &request, Instant::now() + LONG, || Ok(SubresourceResponse::hollow(200)));
        assert!(done.is_ok());
    }

    fn claim(page: &PageSecurity, request: &SubresourceRequest) -> &'static str {
        match page.preloads().claim(page, request, &FetchOptions::default(), Instant::now() + LONG, None) {
            Claim::None => "none",
            Claim::Lent(_) => "lent",
            Claim::Here(_) => "here",
        }
    }

    #[test]
    fn an_answer_is_used_once_by_the_same_request() {
        use Destination::*;
        let p = page("img-src *");
        preload(&p, request(Script));
        assert_eq!((claim(&p, &request(Script)), claim(&p, &request(Script))), ("here", "none"));
        // Everything that makes another request of it.
        type Change = fn(&mut SubresourceRequest);
        let changes: [Change; 7] = [
            |r| r.destination = Style,
            |r| r.mode = RequestMode::Cors,
            |r| r.credentials = Credentials::Omit,
            |r| r.method = "HEAD".into(),
            |r| r.headers.push(("Range".into(), "bytes=0-1".into())),
            |r| r.url.set_query(Some("1")),
            |r| r.body.push(1),
        ];
        preload(&p, request(Script));
        for change in changes {
            let mut other = request(Script);
            change(&mut other);
            assert_eq!(claim(&p, &other), "none", "{other:?}");
        }
        // But not this, by the standard.
        let mut stricter = request(Script);
        stricter.referrer_policy = ReferrerPolicy::parse("no-referrer");
        assert!(stricter.referrer_policy.is_some());
        assert_eq!(claim(&p, &stricter), "here");
        preload(&p, request(Script));
        // A policy that has come since, a worker, and another origin.
        let mut stricter = p.clone();
        stricter.add_policy("script-src 'self'");
        assert_eq!((claim(&stricter, &request(Script)), claim(&p.silent(), &request(Script))), ("none", "none"));
        assert_eq!(claim(&p.of_opaque_worker(), &request(Script)), "none");
        assert_eq!(claim(&p, &request(Script)), "here");
    }

    #[test]
    fn nonces_and_integrity_have_to_fit() {
        let p = page("img-src *");
        let with = |nonce: &str, integrity: &str| {
            let mut r = request(Destination::Script);
            r.nonce = nonce.to_owned();
            r.integrity.extend((!integrity.is_empty()).then(|| integrity.to_owned()));
            r
        };
        // Of the preload, and of the real request.
        for (before, now, want) in [
            (("", ""), ("n", "sha256-x"), "here"),
            (("n", "sha256-x"), ("n", "sha256-x"), "here"),
            (("n", ""), ("", ""), "none"),
            (("", "sha256-x"), ("", ""), "none"),
        ] {
            preload(&p, with(before.0, before.1));
            assert_eq!(claim(&p, &with(now.0, now.1)), want, "{before:?} {now:?}");
            p.drop_preloads();
        }
    }

    #[test]
    fn who_comes_first_sends() {
        let p = page("img-src *");
        let mut link = request(Destination::Script);
        p.note_preload(&mut link);
        let number = link.preload.unwrap();
        // Two links with the same are one.
        p.note_preload(&mut link);
        assert_eq!(link.preload, Some(number));
        let real = request(Destination::Script);
        assert_eq!((claim(&p, &real), claim(&p, &real)), ("lent", "none"));
        std::thread::scope(|s| {
            let fill = || p.preloads().fill(number, &real, Instant::now() + LONG, || panic!("it is not sent again")).ok().map(|r| r.status());
            let waits = [s.spawn(fill), s.spawn(fill)];
            p.preloads().give_back(number, Some(404), false);
            assert_eq!(waits.map(|w| w.join().unwrap()), [Some(404), Some(404)]);
        });
        assert!(p.preloads().lock().all.is_empty());

        // One that is under way is waited for.
        let mut link = request(Destination::Script);
        p.note_preload(&mut link);
        let (sent, begun) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                let send = || {
                    sent.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(50));
                    Ok(SubresourceResponse::hollow(200))
                };
                assert!(p.preloads().fill(link.preload.unwrap(), &link, Instant::now() + LONG, send).is_ok());
            });
            begun.recv().unwrap();
            assert_eq!(claim(&p, &real), "here");
        });
    }

    #[test]
    fn there_are_limits() {
        let p = page("img-src *");
        let nth = |i: usize| {
            let mut r = request(Destination::Image);
            r.url.set_query(Some(&i.to_string()));
            r
        };
        (0..MAX_KEPT + 5).for_each(|i| preload(&p, nth(i)));
        assert_eq!(p.preloads().lock().all.len(), MAX_KEPT);
        p.drop_preloads();
        assert!(p.preloads().lock().all.is_empty());
        for i in 0..MAX_KNOWN + 5 {
            p.note_preload(&mut nth(i));
        }
        assert_eq!(p.preloads().lock().all.len(), MAX_KNOWN);
        // It is sent nevertheless.
        preload(&p, nth(MAX_KNOWN + 9));
    }
}
