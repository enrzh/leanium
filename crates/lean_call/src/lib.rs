//! `lean_call`: the network of `RTCPeerConnection`.
//!
//! Whoever a page names may send bytes to it, and those are read by large parsers: STUN, DTLS,
//! SRTP, RTP, SCTP and session descriptions. So all of that is in `leanium-call`, a process with a
//! fence (`lean_sys::confine_call`): it can speak UDP, and has no file, no cookie, no other
//! program and no TCP. The protocols are those of `str0m`; ours are the sockets, STUN and TURN
//! towards servers ([`turn`]), and what a session description looks like to script ([`sdp`]).
//!
//! - [`client`]: the end of the browser. [`client::Calls`] is what a document has: one process for
//!   all its connections, started with the first and gone with the last. If it dies, those
//!   connections have failed, and nothing else.
//! - [`words`]: what is said. Each word is read and checked where it arrives, whether it comes from
//!   script, from the process of a page, or from the process here.
//! - [`names`]: names of hosts, which the fenced process cannot look up, and the made-up ones
//!   (`….local`) that stand for addresses of this machine: script never sees those before the user has
//!   allowed the page a camera or a microphone.
//!
//! What a page can do with it: have packets sent by UDP to addresses allowed by the document policy. Before
//! the other end has agreed (STUN with the password of the session), these are only requests of
//! STUN, whose pace `str0m` limits.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
mod inbox;
pub mod names;
mod peer;
pub mod sdp;
pub mod serve;
pub mod streams;
pub mod turn;
pub mod words;
