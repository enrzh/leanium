//! What a page may know about its loading: entries for `PerformanceObserver`
//! that come from the host.

use lean_dom::NodeId;

use crate::bindings::wrap;
use crate::event_loop;
use crate::ffi;
use crate::strings::js_str;

/// Something for `performance.getEntries` and `PerformanceObserver`. Times are
/// those of [`JsRuntime::now`](crate::JsRuntime::now), in milliseconds.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum PerformanceRecord {
    /// The request for the document. Report it before scripts run: its start
    /// becomes the time origin of the page, unless it is later than the
    /// runtime's. The runtime adds the times of events.
    Navigation(RequestTiming),
    /// A request for something else that is done.
    Resource(RequestTiming),
    /// The first frame that shows anything, and the first with content: text,
    /// a picture or a canvas.
    Paint {
        /// Whether it is the one with content.
        contentful: bool,
        /// When it was shown.
        at: f64,
    },
    /// The largest text or picture that was seen so far, until the user does
    /// something.
    LargestContentfulPaint {
        /// When it was shown.
        at: f64,
        /// Its element.
        node: NodeId,
        /// Its visible area in px².
        size: f64,
        /// The URL of a picture, else empty.
        url: String,
    },
}

/// The times of a request, see [`PerformanceRecord`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RequestTiming {
    /// The URL that was asked for.
    pub url: String,
    /// What asked for it: `script`, `link`, `img`, `css`, `fetch`,
    /// `xmlhttprequest` and so on. Not used for a navigation.
    pub initiator: String,
    /// When it began.
    pub start: f64,
    /// When the request was sent.
    pub request_start: f64,
    /// When the first byte came.
    pub response_start: f64,
    /// When the last byte came, or it failed.
    pub response_end: f64,
    /// The status, or 0.
    pub status: u16,
    /// ALPN name of the protocol, such as `h2`; empty if unknown.
    pub protocol: String,
    /// Bytes on the wire; 0 if it came from the cache.
    pub transfer_size: u64,
    /// Bytes of the body as sent.
    pub encoded_size: u64,
    /// Bytes of the body.
    pub decoded_size: u64,
    /// Whether script may see more than start and end: the resource is from
    /// the page's origin or has a fitting `Timing-Allow-Origin`.
    pub detailed: bool,
}

fn hook(scope: &v8::Isolate) -> Option<v8::Global<v8::Function>> {
    ffi::shared(scope).state.borrow().hooks.timing.clone()
}

/// Notes that an event of the document has begun or is over.
pub(crate) fn mark(scope: &mut v8::PinScope, name: &str) {
    if let Some(hook) = hook(scope) {
        v8::scope!(let scope, scope);
        let args = [js_str(scope, name).into()];
        event_loop::call(scope, &hook, &args);
    }
}

/// Hands an entry to the prelude: kind, element, texts and numbers.
pub(crate) fn record(scope: &mut v8::PinScope, record: PerformanceRecord) {
    let shared = ffi::shared(scope);
    let Some(hook) = hook(scope) else { return };
    let origin = &shared.time_origin;
    let (kind, node, texts, numbers) = match record {
        PerformanceRecord::Navigation(r) => {
            if r.start.is_finite() && r.start < origin.get() {
                origin.set(r.start);
            }
            ("navigation", None, texts(&r), numbers(&r, origin.get()))
        }
        PerformanceRecord::Resource(r) => ("resource", None, texts(&r), numbers(&r, origin.get())),
        PerformanceRecord::Paint { contentful, at } => {
            let name = if contentful {
                "first-contentful-paint"
            } else {
                "first-paint"
            };
            let times = vec![at - origin.get()];
            (
                "paint",
                None,
                [name.to_owned(), String::new(), String::new()],
                times,
            )
        }
        PerformanceRecord::LargestContentfulPaint {
            at,
            node,
            size,
            url,
        } => (
            "largest-contentful-paint",
            Some(node),
            [url, String::new(), String::new()],
            vec![at - origin.get(), size],
        ),
    };
    v8::scope!(let scope, scope);
    let node: v8::Local<v8::Value> = node
        .and_then(|node| wrap(scope, &mut shared.state.borrow_mut(), node))
        .map_or_else(|| v8::null(scope).into(), Into::into);
    let mut args: Vec<v8::Local<v8::Value>> = vec![js_str(scope, kind).into(), node];
    args.extend(
        texts
            .iter()
            .map(|t| -> v8::Local<v8::Value> { js_str(scope, t).into() }),
    );
    args.extend(numbers.iter().map(|&n| -> v8::Local<v8::Value> {
        v8::Number::new(scope, if n.is_finite() { n } else { 0.0 }).into()
    }));
    event_loop::call(scope, &hook, &args);
}

fn texts(r: &RequestTiming) -> [String; 3] {
    let protocol = if r.detailed {
        r.protocol.clone()
    } else {
        String::new()
    };
    [r.url.clone(), r.initiator.clone(), protocol]
}

/// The times first; what is hidden is 0.
fn numbers(r: &RequestTiming, origin: f64) -> Vec<f64> {
    let hidden = |v: f64| if r.detailed { v } else { 0.0 };
    vec![
        r.start - origin,
        r.response_end - origin,
        hidden(r.request_start - origin),
        hidden(r.response_start - origin),
        hidden(r.status.into()),
        hidden(r.transfer_size as f64),
        hidden(r.encoded_size as f64),
        hidden(r.decoded_size as f64),
    ]
}
