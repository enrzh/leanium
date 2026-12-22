//! What the runtime needs from its embedder.

use std::sync::OnceLock;
use std::time::Instant;

use lean_dom::{Document, NodeId};

use crate::error::JsError;

/// Severity of a console message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    /// `console.debug`
    Debug,
    /// `console.log`
    Log,
    /// `console.info`
    Info,
    /// `console.warn`
    Warn,
    /// `console.error`
    Error,
}

/// A request made with `fetch()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchRequest {
    /// Identifies the request in [`JsRuntime::complete_fetch`](crate::JsRuntime::complete_fetch).
    pub id: u32,
    /// The absolute URL.
    pub url: String,
    /// The method, uppercase.
    pub method: String,
    /// Request headers in order.
    pub headers: Vec<(String, String)>,
    /// The body, if there is one.
    pub body: Option<String>,
}

/// The answer to a [`FetchRequest`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FetchResponse {
    /// HTTP status code.
    pub status: u16,
    /// The final URL.
    pub url: String,
    /// Response headers in order.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

/// The document as a host sees it when script asks about style or layout.
pub struct DomView<'a> {
    /// The document.
    pub document: &'a Document,
    /// Grows with every change script makes. Answers computed for a version
    /// stay valid until it changes.
    pub version: u64,
}

/// Services the embedder provides to scripts.
///
/// Methods are called while the runtime is on the stack; they must return
/// quickly and cannot call back into it.
pub trait JsHost {
    /// Starts a request. Return `Ok(())` and later call
    /// [`JsRuntime::complete_fetch`](crate::JsRuntime::complete_fetch), or
    /// return an error to reject the promise. The default refuses everything.
    fn fetch(&mut self, request: FetchRequest) -> Result<(), String> {
        let _ = request;
        Err("networking is not available in this embedder".to_owned())
    }

    /// Receives `console` output.
    fn log(&mut self, level: LogLevel, message: &str);

    /// Receives exceptions nobody caught in timers, listeners and promises.
    /// The default logs them.
    fn uncaught(&mut self, error: &JsError) {
        self.log(LogLevel::Error, &error.to_string());
    }

    /// The border box of an element in viewport coordinates, as `[x, y, width,
    /// height]` in CSS px. The host may compute styles and layout now (the
    /// view has all it needs) or return `None`, which script sees as an empty
    /// box. The default knows no layout.
    fn layout_rect(&mut self, view: &DomView, node: NodeId) -> Option<[f64; 4]> {
        let _ = (view, node);
        None
    }

    /// The value of a CSS property for `getComputedStyle`. `None` reads as
    /// the empty string.
    fn computed_style(&mut self, view: &DomView, node: NodeId, property: &str) -> Option<String> {
        let _ = (view, node, property);
        None
    }

    /// Whether a media query list matches, for `matchMedia`.
    fn match_media(&mut self, query: &str) -> bool {
        let _ = query;
        false
    }

    /// The natural size of the picture of an `<img>`, once loaded.
    fn image_size(&mut self, node: NodeId) -> Option<(u32, u32)> {
        let _ = node;
        None
    }

    /// Milliseconds on a monotonic clock. Timers and `performance.now()` use
    /// it, so a test can supply virtual time.
    fn now(&mut self) -> f64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1e3
    }
}

/// A host that prints console output to standard error.
#[derive(Clone, Copy, Debug, Default)]
pub struct ConsoleHost;

impl JsHost for ConsoleHost {
    fn log(&mut self, level: LogLevel, message: &str) {
        eprintln!("[{level:?}] {message}");
    }
}
