//! When the requests of a document were made and answered, for
//! `performance.getEntriesByType('resource')` and `'navigation'`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lean_ipc::want::Timed;
use lean_js::{PerformanceRecord, RequestTiming};
use lean_net::{Fetched, NetProtocol, Response};

use super::fetch::Destination;
use super::origin::Origin;
use super::page::PageSecurity;

/// Requests kept until the script engine takes them. Script sees no more
/// either, unless it asks for more room.
const MAX_WAITING: usize = 250;

/// A request that is done.
#[derive(Debug)]
pub(crate) struct Timing {
    url: String,
    initiator: &'static str,
    start: Instant,
    request: Option<Instant>,
    response: Option<Instant>,
    end: Instant,
    status: u16,
    protocol: &'static str,
    /// On the wire, as sent, and decoded.
    sizes: [u64; 3],
    detailed: bool,
}

/// Those of a document.
#[derive(Debug, Default)]
pub(super) struct Timings {
    navigation: Option<Timing>,
    resources: Vec<Timing>,
    /// What was sent for on a guess, until the document asks for it. Script is
    /// not told what the browser has guessed.
    guesses: HashMap<String, Option<Timing>>,
}

impl Timings {
    fn note(&mut self, timing: Timing) {
        if self.resources.len() < MAX_WAITING {
            self.resources.push(timing);
        }
    }
}

/// Whether a response lets the page see more than when it was asked for.
pub(super) fn allows_timing(response: &Response, origin: &Origin, own: &str) -> bool {
    let named = response.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("timing-allow-origin"));
    let mut names = named.flat_map(|(_, v)| v.split(',')).map(str::trim);
    lean_style::Url::parse(&response.final_url).is_ok_and(|u| origin.is_origin_of(&u)) || names.any(|n| n == "*" || n == own)
}

/// The time of the one request that is made with this, for another process.
#[derive(Clone, Debug, Default)]
pub(super) struct Watch(Arc<Mutex<Option<Timing>>>);

/// By their numbers in [`Timed`].
const PROTOCOLS: [NetProtocol; 4] = [NetProtocol::None, NetProtocol::Http1, NetProtocol::Http2, NetProtocol::Http3];

impl Watch {
    fn note(&self, timing: Timing) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(timing);
    }

    /// What the process of the document may know of it.
    pub fn told(&self) -> Option<Timed> {
        let timing = self.0.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        if !timing.detailed {
            return Some(Timed::default());
        }
        let after = |t: Option<Instant>| t.map_or(0, |t| u32::try_from(t.saturating_duration_since(timing.start).as_micros()).unwrap_or(u32::MAX));
        let protocol = PROTOCOLS.iter().position(|p| p.alpn() == timing.protocol).unwrap_or(0) as u8;
        let sent = after(timing.request);
        Some(Timed { sent, answered: after(timing.response).max(sent), protocol, sizes: timing.sizes, detailed: true })
    }
}

fn initiator_of(to: Destination) -> &'static str {
    match to {
        Destination::Script | Destination::Module => "script",
        Destination::Style => "link",
        Destination::Image => "img",
        Destination::Font => "css",
        Destination::Media => "audio",
        Destination::Object => "object",
        Destination::Connect => "fetch",
        Destination::Worker | Destination::AudioWorklet | Destination::WorkerImport => "other",
    }
}

impl Timing {
    fn record(self, now: f64) -> RequestTiming {
        let at = |t: Instant| now - t.elapsed().as_secs_f64() * 1000.0;
        RequestTiming {
            url: self.url,
            initiator: self.initiator.to_owned(),
            start: at(self.start),
            request_start: at(self.request.unwrap_or(self.start)),
            response_start: at(self.response.or(self.request).unwrap_or(self.start)),
            response_end: at(self.end),
            status: self.status,
            protocol: if self.detailed { self.protocol.to_owned() } else { String::new() },
            transfer_size: self.sizes[0],
            encoded_size: self.sizes[1],
            decoded_size: self.sizes[2],
            detailed: self.detailed,
        }
    }
}

impl PageSecurity {
    /// Notes a request that began at `start`, redirects included.
    pub(super) fn note_timing(&self, url: &str, to: Destination, start: Instant, done: &Fetched, detailed: bool) {
        let t = &done.timing;
        let timing = Timing {
            url: url.split('#').next().unwrap_or("").to_owned(),
            initiator: initiator_of(to),
            start,
            request: t.request_start,
            response: t.response_start,
            end: t.end,
            status: done.response.status,
            protocol: done.protocol.alpn(),
            sizes: [t.transfer_size, t.encoded_body_size, t.decoded_body_size],
            detailed,
        };
        match &self.watch {
            Some(watch) => watch.note(timing),
            None => self.note_done(url, timing),
        }
    }

    /// The same document, for one request whose time is for its own process.
    pub(super) fn watched(mut self) -> (PageSecurity, Watch) {
        let watch = Watch::default();
        self.watch = Some(watch.clone());
        (self, watch)
    }

    /// In a page process: notes a request that the browser has made, all of which is here now.
    /// `head` is when its head was here, if that came before.
    pub(super) fn note_far_timing(&self, url: &str, to: Destination, start: Instant, timed: Option<Timed>, head: Option<Instant>, (response, redirected, size): (&Response, bool, usize)) {
        let end = Instant::now();
        // Without word from the browser it goes by the response.
        let timed = timed.unwrap_or_else(|| {
            let detailed = !redirected && allows_timing(response, self.origin(), &self.origin().to_string());
            Timed { sizes: if detailed { [size as u64; 3] } else { [0; 3] }, detailed, ..Timed::default() }
        });
        // Nothing is later than the end.
        let after = |micros: u32| start.checked_add(Duration::from_micros(micros.into())).map_or(end, |t| t.min(end));
        let protocol = PROTOCOLS.get(usize::from(timed.protocol)).copied().unwrap_or(NetProtocol::None);
        let timing = Timing {
            url: url.split('#').next().unwrap_or("").to_owned(),
            initiator: initiator_of(to),
            start,
            request: Some(after(timed.sent)),
            response: Some(head.unwrap_or_else(|| after(timed.answered))),
            end,
            status: response.status,
            protocol: protocol.alpn(),
            sizes: timed.sizes,
            detailed: timed.detailed,
        };
        self.note_done(url, timing);
    }

    fn note_done(&self, url: &str, timing: Timing) {
        let all = &mut *self.timings();
        match all.guesses.get_mut(url) {
            Some(guess) => *guess = Some(timing),
            None => all.note(timing),
        }
    }

    /// The document has not asked for what is at `url`, which is sent for now.
    pub(crate) fn guess(&self, url: &str) {
        let all = &mut *self.timings();
        if all.guesses.len() < MAX_WAITING {
            all.guesses.insert(url.to_owned(), None);
        }
    }

    /// The document asks for it now. `used` is whether it gets the answer to
    /// the request that was a guess.
    pub(crate) fn guessed(&self, url: &str, used: bool) {
        let all = &mut *self.timings();
        if let Some(timing) = all.guesses.remove(url).flatten().filter(|_| used) {
            all.note(timing);
        }
    }

    /// The status that the document came with.
    pub(super) fn status(&self) -> u16 {
        self.timings().navigation.as_ref().map_or(200, |n| n.status)
    }

    /// How long ago the request for the document was made, in milliseconds.
    pub(crate) fn waited(&self) -> u32 {
        self.timings().navigation.as_ref().map_or(0, |n| u32::try_from(n.end.saturating_duration_since(n.start).as_millis()).unwrap_or(u32::MAX))
    }

    /// Notes the request for the document itself, whose head has just arrived.
    pub(crate) fn note_navigation(&self, start: Instant, status: u16) {
        let now = Instant::now();
        let navigation = Timing {
            url: self.url.to_string(),
            initiator: "navigation",
            start,
            request: Some(start),
            response: Some(now),
            end: now,
            status,
            protocol: "",
            sizes: [0; 3],
            detailed: true,
        };
        self.timings().navigation = Some(navigation);
    }

    /// Whether there is something for [`take_timings`](Self::take_timings).
    pub(crate) fn has_timings(&self) -> bool {
        let all = self.timings();
        all.navigation.is_some() || !all.resources.is_empty()
    }

    /// Takes what was noted since the last time. `now` is the time of the page.
    pub(crate) fn take_timings(&self, now: f64) -> Vec<PerformanceRecord> {
        let (navigation, resources) = {
            let all = &mut *self.timings();
            (all.navigation.take(), std::mem::take(&mut all.resources))
        };
        let navigation = navigation.map(|t| PerformanceRecord::Navigation(t.record(now)));
        navigation.into_iter().chain(resources.into_iter().map(|t| PerformanceRecord::Resource(t.record(now)))).collect()
    }
}
