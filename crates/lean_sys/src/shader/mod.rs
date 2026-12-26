//! The translator for the shaders of WebGL: GLSL ES 1.00 comes in ([`translate`]), two shaders are put
//! together ([`link`]), and what leaves is text for Metal.
//!
//! It is here and not in `lean_paint`, as `metal` relies on it: nothing but the text itself keeps a program within
//! its arrays. A [`Linked`] can only be made here, so what holds one can be compiled without `unsafe`.
#![allow(missing_docs)]

mod builtins;
mod glsl;
mod lex;
mod link;
#[cfg(test)]
mod tests;

pub use glsl::{translate, Base, Port, Shader, Stage, Type, Uniform, LIMITS};
pub use link::{filler, link, Active, Input, Linked};
