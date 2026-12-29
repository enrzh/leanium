//! `lean_ipc`: how the browser talks to the processes that work for it.
//!
//! Such a helper runs a page, decodes media, or draws with the graphics processor. It works on what comes
//! from the network, so it may be taken over, and then it sends whatever it
//! likes. Everything here treats the other end that way: nothing it sends makes
//! this one panic, wait without end, or take more memory than was agreed on.
//! What is wrong gives a [`Fault`], and the connection is over.
//!
//! - [`wire`]: numbers, texts and lists as bytes, with limits.
//! - [`frame`]: messages one after the other, and which kinds may come at all.
//! - `link` (Unix): the connection, a socket without a name, with a thread that
//!   writes. Sending never waits.
//! - [`control`]: what all helpers say, and how they begin.
//! - [`table`]: questions, streams and documents by numbers that are given once,
//!   and how much a stream may send.
//! - [`scene`]: what a page looks like, and its tiles.
//! - [`still`]: the first messages of a page process.
//! - [`access`]: what a page is to who does not see it, and words to be checked.
//! - [`act`]: input on its way to a page, and what the page wants.
//! - [`secret`]: passwords, which are wiped after use.
//! - [`favor`]: what a page asks of the user, and the files it gets.
//! - [`icon`]: the picture for its tab.
//! - [`want`]: what a page without a network asks the browser for.
//! - [`socket`]: its WebSockets.
//! - [`frame_want`]: the documents of its frames.
//! - [`rest`]: a page that nobody looks at stops, and what is kept of it.
//! - [`store`]: cookies, storage and databases of its documents.
//! - [`cast`]: their `BroadcastChannel`s.
//! - [`devices`]: its decoders and loudspeakers.
//! - [`media`]: files and pictures for the decoders of the system.
//! - [`studio`]: its cameras, microphones and video calls.
//! - [`call`]: video calls, for the process that has their network.
//! - [`gl`]: WebGL, for the process that has the graphics processor.
//! - `helper` (Unix): starts and ends the process.
//!
//! What this cannot do: whether a message is *allowed* depends on what the
//! browser knows. A page may send a proper message with the address of another
//! site in it. Numbers of documents only say which one of its own a helper
//! means; the browser looks up in its own table what that one may do.
//!
//! Memory is shared only for pictures of WebGL, `lean_sys::Sheet`: one end writes, the others have files that can only read, and look at a copy.
//! No object of the system keeps a name.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod access;
pub mod act;
pub mod address;
pub mod call;
pub mod cast;
pub mod control;
pub mod devices;
pub mod drag;
pub mod far_frame;
pub mod favor;
pub mod frame;
pub mod fresh;
pub mod frame_want;
pub mod gl;
#[cfg(unix)]
pub mod helper;
pub mod icon;
#[cfg(unix)]
pub mod link;
pub mod media;
pub mod pad;
pub mod paper;
pub mod rest;
pub mod scene;
pub mod secret;
pub mod serve;
pub mod socket;
pub mod stage;
pub mod still;
pub mod studio;
pub mod turn;
pub mod store;
pub mod table;
pub mod want;
pub mod wire;

pub use control::{Answer, Control, FromBrowser, FromHelper, Role, Welcome, FIRST_OWN, PROTOCOL};
pub use frame::{Envelope, Frames, Lane, Message, Rule};
#[cfg(unix)]
pub use link::{connect, LinkError, Port, Receiver, SendError};
pub use table::{Credit, Incoming, Numbers, Table};
pub use wire::{Fault, Reader, Wire, Writer};
