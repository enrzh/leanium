//! In the process of a page: what the browser does for it. That process has no
//! network, may start no other one and reaches no device, see
//! `lean_sys::confine_page`. The engine asks here; where the page is in the
//! process of the browser there is no [`line`], and everything is done on the
//! spot.
//!
//! For the browser there is what answers: [`Decoders`], [`Speakers`], [`Painters`] for WebGL and, for cookies,
//! storage and databases, [`Keeper`], for channels [`Caster`], and for service workers
//! [`Attendant`]; [`Studios`] have its cameras, microphones and calls; its sockets are in the window. A [`Share`] says how much a page may have of something.
//!
//! Documents and their files are asked for elsewhere, in `security::fetch`.

mod attendant;
mod caster;
pub(crate) mod casts;
pub(crate) mod databases;
pub(crate) mod guests;
pub(crate) mod keep;
mod keeper;
pub(crate) mod notes;
mod share;
pub(crate) mod socket;
pub(crate) mod speaker;
mod speakers;
pub(crate) mod studio;
mod studios;

use std::sync::{Arc, OnceLock};

use lean_ipc::act::Act;
use lean_ipc::still::{Down, Up};

pub use lean_decode::relay::Decoders;
pub use lean_gpu::far::hear as hear_webgl;
pub use lean_gpu::relay::Relay as Painters;
pub use attendant::Attendant;
pub use caster::Caster;
pub use keeper::Keeper;
pub use share::{Share, Taken};
pub use speakers::{Heard, Speakers, MAX_SPEAKERS};
pub use studio::hear as hear_studio;
pub use studios::Studios;
pub use crate::frames::host::{far_pages, FarNews, FarPage, FarPicture};

use crate::session::Command;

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
    let send = Arc::new(send);
    let same = send.clone();
    // One process has one browser.
    let _ = LINE.set(Line(Box::new(move |about, message| send(about, message))));
    let gl = same.clone();
    lean_decode::far::connect(move |about, message| same(about, message));
    lean_gpu::far::connect(move |about, order| gl(about, Up::Gl(order)));
    // Whether the page is heard is for the browser to say.
    crate::use_sound();
}

/// How input is written for the browser, of which the engine knows nothing. For
/// what the page is told that is for a frame of another process.
pub fn write_acts(write: fn(&Command) -> Option<Act>) {
    crate::frames::write_acts(write);
}

/// Reuse the numbered reply channel while the script waits for the browser.
pub(crate) fn window_request(request: lean_ipc::favor::Contact) -> Option<String> {
    let line = line()?;
    let message = Up::Favor(lean_ipc::favor::Favor::Contact(request));
    String::from_utf8(keep::ask(|number| line.send(number, message))?).ok()
}

/// The connection to the browser, if this is the process of a page.
pub(crate) fn line() -> Option<&'static Line> {
    LINE.get()
}

/// The browser is gone. Script that waits for something it keeps goes on without.
pub fn close() {
    keep::close();
    lean_gpu::far::close();
    crate::frames::drop_homes();
}

/// Takes what the browser says, if it is for what is asked for here; else it is
/// returned. Never waits, so that the thread which reads can call it.
pub fn hear(about: u64, message: Down) -> Option<Down> {
    match lean_decode::far::hear(about, message)? {
        Down::Socket(news) => socket::hear(about, news),
        Down::Speaker(news) => speaker::hear(about, news),
        Down::Kept(kept) => keep::hear(about, kept),
        Down::Note(note) => keep::note(about, note),
        Down::Cast(heard) => casts::hear(about, heard),
        Down::Serve(piece) => guests::hear(about, piece),
        Down::Gl(news) => lean_gpu::far::hear(about, news, None),
        // Of a frame that another process shows. In that one, it is for the caller.
        Down::Far(word) => {
            let number = u32::try_from(about).ok();
            return match number {
                Some(number) => crate::frames::hear(number, word).map(Down::Far),
                None => Some(Down::Far(word)),
            };
        }
        other => return Some(other),
    }
    None
}
