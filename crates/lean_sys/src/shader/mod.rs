//! The translator for the shaders of WebGL: GLSL ES 1.00 or 3.00 comes in ([`translate`]), two shaders are put
//! together ([`link`]), and what leaves is text for Metal.
//!
//! It is here and not in `lean_paint`, as `metal` relies on it: nothing but the text itself keeps a program within
//! its arrays. A [`Linked`] can only be made here, so what holds one can be compiled without `unsafe`.
#![allow(missing_docs)]

mod blocks;
mod builtins;
mod builtins3;
mod glsl;
mod lex;
mod link;
mod prelude;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) mod tests_300;

pub use blocks::{block_slot, Member};
pub use glsl::{translate, Base, Form, Port, Reads, Sampler, Shader, Stage, Type, Uniform, LIMITS};
pub use link::{filler, link, Active, Capture, Group, Input, Linked, Wanted, CAPTURES, CAPTURE_SLOTS};
