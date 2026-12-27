//! WebGL 1 and 2: the state machine that script talks to, and a translator for its shaders.
//!
//! Shaders come in GLSL ES 1.00 or 3.00, and [`lean_sys::shader`] makes text for Metal of them in
//! which every index is held within its array. [`Context`] keeps the state of one context, checks every
//! call, and draws with `lean_sys::metal`. Only `leanium-gpu` does so, a process of its own, see `lean_gpu`; the browser and
//! pages have the types and no context. Nothing of that is there before [`allow`]. It exists on macOS on Apple silicon; elsewhere
//! [`available`] is false and only the translator is there.
//!
//! Line 0 of every texture and of the drawing buffer is the lowest one, as GL has it.
#![allow(missing_docs)]

mod calls;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod context;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod draw;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod formats;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod frames;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod more;
pub mod names;
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
mod none;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod objects;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod pixels;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_two;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod texts;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod textures;

pub use calls::{Call, Extension, CALLS, EXTENSIONS};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use context::Context;
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
pub use none::Context;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use lean_sys::metal::Shared;
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
pub use none::Shared;
pub use lean_sys::Trouble;

/// Lets this process make contexts, as the user has to want it. Loads nothing.
pub fn allow() {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    lean_sys::metal::allow();
}

/// Whether contexts can be made here: not before [`allow`], and not in processes that are fenced in. Creates and loads nothing.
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
    /// Whether lines and edges are to be smooth.
    pub smooth: bool,
    /// WebGL 2.
    pub is_two: bool,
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
