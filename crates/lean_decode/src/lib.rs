//! `lean_decode`: AVIF pictures, sound (files, and packets of AAC, Opus and
//! Vorbis), films in H.264, VP9 and AV1, and the pages of PDF files, decoded by the
//! system, but not in this process. VP8, which the system does not know, is decoded
//! there by [`vp8`].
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
//!   goes on in a new one; that of a PDF file ([`papers::Paper`]) likewise. That of a picture takes the next one of the same site on
//!   a page of the same site, or ends after a while.
//! - A page has a share of the processes, with all its frames, and some are kept
//!   for pages that have few (`seats`). A film, a sound or a picture that finds none
//!   waits a few seconds for one of the page to end, and then it fails.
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
//! asks the browser ([`far`]), which has the decoders for it ([`relay`]) and
//! gives them seats of the same count, for the page with its frames. The page
//! process keeps what is idle as described above; the browser ends it sooner if
//! another page needs the seat, and the page then starts a new one.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod aac;
pub mod audio;
mod client;
pub mod far;
pub mod papers;
mod ogg_flac;
mod picture;
pub mod relay;
mod seats;
pub mod serve;
pub mod video;
mod vp8;

pub use client::{end_idle, Denied};
pub use picture::decode_avif;
pub use seats::memory;
