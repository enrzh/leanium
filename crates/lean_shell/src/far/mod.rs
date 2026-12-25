//! In the process of a page: what the browser does for it. That process has no
//! network, may start no other one and reaches no device, see
//! `lean_sys::confine_page`. The engine asks here; where the page is in the
//! process of the browser there is no [`line`], and everything is done on the
//! spot.
//!
//! Documents and their files are asked for elsewhere, in `security::fetch`.

pub(crate) mod socket;

use std::sync::OnceLock;

use lean_ipc::still::{Down, Up};

/// The connection to the browser.
pub(crate) struct Line(Box<dyn Fn(u64, Up) -> bool + Send + Sync>);

static LINE: OnceLock<Line> = OnceLock::new();

impl Line {
    /// Sends, and waits for room. `false` if the browser is gone.
    pub fn send(&self, about: u64, message: Up) -> bool {
        (self.0)(about, message)
    }
}

/// For a process that shows a page for the browser: how to reach that. `send`
/// waits for room, and returns whether the message is on its way.
pub fn connect(send: impl Fn(u64, Up) -> bool + Send + Sync + 'static) {
    // One process has one browser.
    let _ = LINE.set(Line(Box::new(send)));
}

/// The connection to the browser, if this is the process of a page.
pub(crate) fn line() -> Option<&'static Line> {
    LINE.get()
}

/// Takes what the browser says, if it is for what is asked for here; else it is
/// returned. Never waits, so that the thread which reads can call it.
pub fn hear(about: u64, message: Down) -> Option<Down> {
    match message {
        Down::Socket(news) => socket::hear(about, news),
        other => return Some(other),
    }
    None
}
