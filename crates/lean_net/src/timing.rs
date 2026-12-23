//! When the parts of a request happened, for `PerformanceResourceTiming`.
//!
//! The HTTP/1.1 transports run on the thread of the fetch, under `ureq`, which has no place for
//! such data; they note their times in a thread-local [`Marks`] while a [`Recorder`] is in place.
//! The HTTP/2 and HTTP/3 sides fill in `Marks` themselves and send them along with the head.

use std::cell::RefCell;
use std::time::Instant;

/// Start and end of a phase.
pub type Span = (Instant, Instant);

/// The time line of a fetch ([`Fetched::timing`](crate::Fetched::timing)), in the terms of the
/// Resource Timing standard. Phases that did not happen are `None`: everything after
/// `fetch_start` for a cache hit or a local scheme, `dns`, `connect` and `tls_start` on a reused
/// connection. The later phases are those of the last redirect hop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceTiming {
    /// The fetch began (`startTime`).
    pub start: Instant,
    /// Redirects followed.
    pub redirects: u32,
    /// From the start of the first hop to the end of the last redirect response.
    pub redirect: Option<Span>,
    /// The final hop began, the cache lookup of a fetch without redirects included.
    pub fetch_start: Instant,
    /// Name resolution (almost empty when the DNS cache answered).
    pub dns: Option<Span>,
    /// TCP or QUIC connection set-up, TLS included.
    pub connect: Option<Span>,
    /// TLS handshake began (`secureConnectionStart`; it ends with `connect`).
    pub tls_start: Option<Instant>,
    /// The first byte of the request was about to be sent.
    pub request_start: Option<Instant>,
    /// The request, body included, was handed to the connection.
    pub request_sent: Option<Instant>,
    /// The first byte of the response arrived. On HTTP/2 and HTTP/3: its complete head.
    pub response_start: Option<Instant>,
    /// The body was complete (`responseEnd`).
    pub end: Instant,
    /// The request went over a connection that existed already: one another request had used, or
    /// one opened ahead of time (`preconnect`).
    pub reused: bool,
    /// Bytes on the wire of the final hop, head included; 0 from the cache or a local scheme.
    pub transfer_size: u64,
    /// Body bytes before content decoding. The cache keeps bodies decoded, so for a cached or
    /// revalidated response this is `decoded_body_size`.
    pub encoded_body_size: u64,
    /// Body bytes after content decoding.
    pub decoded_body_size: u64,
}

/// What a transport knows.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Marks {
    pub dns: Option<Span>,
    pub connect: Option<Span>,
    pub tls_start: Option<Instant>,
    pub request_start: Option<Instant>,
    pub request_sent: Option<Instant>,
    pub first_byte: Option<Instant>,
    pub reused: bool,
}

thread_local! {
    static MARKS: RefCell<Option<Marks>> = const { RefCell::new(None) };
}

/// Collects the marks of this thread; the previous collection is back when it is dropped.
pub(crate) struct Recorder(Option<Marks>);

impl Recorder {
    pub(crate) fn start() -> Recorder {
        Recorder(MARKS.with(|m| m.borrow_mut().replace(Marks::default())))
    }

    pub(crate) fn marks(&self) -> Marks {
        MARKS.with(|m| m.borrow().unwrap_or_default())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let prev = self.0.take();
        MARKS.with(|m| *m.borrow_mut() = prev);
    }
}

/// Notes something about the request this thread works for, if anybody collects.
pub(crate) fn note(f: impl FnOnce(&mut Marks)) {
    MARKS.with(|m| {
        if let Some(m) = m.borrow_mut().as_mut() {
            f(m);
        }
    });
}

/// Builds the time line hop by hop.
pub(crate) struct Timer {
    start: Instant,
    redirects: u32,
    redirect_end: Option<Instant>,
    fetch_start: Instant,
    marks: Option<Marks>,
}

impl Timer {
    pub(crate) fn new() -> Timer {
        let now = Instant::now();
        Timer { start: now, redirects: 0, redirect_end: None, fetch_start: now, marks: None }
    }

    pub(crate) fn redirected(&mut self) {
        let now = Instant::now();
        self.redirects += 1;
        self.redirect_end = Some(now);
        self.fetch_start = now;
    }

    pub(crate) fn hop(&mut self, m: Marks) {
        self.marks = Some(m);
    }

    /// `sizes`: transferred, encoded body, decoded body.
    pub(crate) fn finish(&self, sizes: (u64, u64, u64)) -> ResourceTiming {
        let m = self.marks.unwrap_or_default();
        // A connection that was being opened when the request came began before it.
        let from = |t: Instant| t.max(self.fetch_start);
        let span = |s: Option<Span>| s.filter(|s| s.1 > self.fetch_start).map(|s| (from(s.0), s.1));
        ResourceTiming {
            start: self.start,
            redirects: self.redirects,
            redirect: self.redirect_end.map(|e| (self.start, e)),
            fetch_start: self.fetch_start,
            dns: span(m.dns),
            connect: span(m.connect),
            tls_start: span(m.connect).and(m.tls_start).map(from),
            request_start: m.request_start,
            request_sent: m.request_sent,
            response_start: m.first_byte,
            end: Instant::now(),
            reused: m.reused,
            transfer_size: sizes.0,
            encoded_body_size: sizes.1,
            decoded_body_size: sizes.2,
        }
    }
}
