//! Extensions: what they are ([`manifest`], [`installed`]), and what they do ([`host`]).
//!
//! What a page has of them is in `world.js` of `lean_shell`, and what the windows do for them in
//! `browser/extend.rs`. Without one that is on, nothing of this runs.

pub mod commands;
pub mod host;
pub mod installed;
pub mod json;
pub mod manifest;
pub mod market;
pub mod pattern;
pub mod rules;
pub(crate) mod store;
