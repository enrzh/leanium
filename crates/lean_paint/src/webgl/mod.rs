//! WebGL 1: the state machine that script talks to, and a translator for its shaders.
//!
//! Shaders come in GLSL ES 1.00 ([`translate`]), are put together ([`link`]) and leave as Metal text in
//! which every index is held within its array. [`Context`] keeps the state of one context, checks every
//! call, and draws with [`lean_sys::metal`]. It exists on macOS on Apple silicon; elsewhere
//! [`available`] is false and only the translator is there.
//!
//! Line 0 of every texture and of the drawing buffer is the lowest one, as GL has it.
#![allow(missing_docs)]

mod builtins;
mod calls;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod context;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod draw;
mod glsl;
mod lex;
mod link;
pub mod names;
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
mod none;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod objects;
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
mod pixels;
#[cfg(test)]
mod tests;

pub use calls::{Call, CALLS};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use context::Context;
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
pub use none::Context;
pub use glsl::{translate, Shader, Stage};
pub use link::{link, Linked};

/// Whether contexts can be made here. Creates and loads nothing.
pub fn available() -> bool {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return lean_sys::metal::available();
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    return false;
}

/// `WebGLContextAttributes`, as far as they matter here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attributes {
    pub alpha: bool,
    pub depth: bool,
    pub stencil: bool,
    pub premultiplied: bool,
    pub preserve: bool,
}

/// What a call brings besides numbers.
#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    None,
    Bytes(Vec<u8>),
    Text(String),
}

/// What a call returns.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    /// Nothing, or `null`.
    None,
    Bool(bool),
    Number(f64),
    Numbers(Vec<f64>),
    Text(String),
    Bytes(Vec<u8>),
    /// `WebGLActiveInfo`: name, size, type.
    Info(String, u32, u32),
}

/// The drawing buffer as a canvas shows it: the highest line first.
pub struct Shown {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    /// Whether the colors are multiplied by alpha already.
    pub premultiplied: bool,
}
