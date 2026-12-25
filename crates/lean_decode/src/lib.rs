//! `lean_decode`: AVIF pictures, sound (files and AAC in packets) and H.264
//! films, decoded by the
//! system, but not in this process.
//!
//! The decoders of the system are large, not written in Rust, and get bytes that
//! a page has chosen. So they run in `leanium-decode`, a process that is fenced
//! in (`lean_sys::confine_decoder`): it has no file, no network and no cookies,
//! only a socket to this one. What comes back are pixels and samples, whose
//! number this side has asked for (`lean_ipc::media`).
//!
//! - [`audio::Decoder`], [`aac::Decoder`], [`video::Decoder`] and [`decode_avif`] are used like
//!   those of `lean_sys`.
//! - Each film and each sound has a process of its own, and so has each picture
//!   while it is decoded. If one crashes, takes too long or says something wrong,
//!   it is killed, and only that medium is lost (`is_lost`).
//! - A process starts when it is needed. That of a film ends with the film. That
//!   of a sound ends when nobody has read from it for a while, and the sound
//!   goes on in a new one. That of a picture takes the next one of the same site on
//!   a page of the same site, or ends after a while.
//! - **If there is no process, or no fence, there is no medium.** Nothing here
//!   ever decodes in the process that calls it.
//!
//! The program must lie next to the one that runs. In tests it is that of the
//! same build: `cargo build -p lean_decode` first.
//!
//! What this does not do: a process that was taken over by one picture may see
//! the next few of the same site (16 at most).
//!
//! A page in a process of its own (`leanium-page`) cannot start another one. It
//! asks the browser ([`far`]), which has the decoders for it ([`relay`]).
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod aac;
pub mod audio;
mod client;
pub mod far;
mod picture;
pub mod relay;
pub mod serve;
pub mod video;

pub use client::{end_idle, memory};
pub use picture::decode_avif;
