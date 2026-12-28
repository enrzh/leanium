//! WebGL in a process of its own.
//!
//! `leanium-gpu` is the only program that uses the graphics processor for pages: it translates and checks their shaders,
//! keeps the state of their contexts (`lean_paint::webgl`) and draws. It is fenced in, see `lean_sys::confine_gpu`. The browser
//! starts one for all pages with the first context, and ends it some seconds after the last; before that WebGL costs nothing.
//!
//! - [`Context`] is what a page has of it. Calls that return nothing are collected and sent many at a time.
//! - A page in a process of its own has no way to `leanium-gpu`. Its contexts talk to the browser ([`far`]), which passes
//!   that on ([`relay`]).
//! - All that goes to `leanium-gpu` passes one gate in the browser (`own`), which believes nobody: it knows by its own record which objects
//!   a context has, how much data comes, and how much waits.
//! - What comes back is not believed either (`office`): it has to be the answer to the oldest question of a context, of the right type and size.
//!   Anything else ends the process. So does silence: work of [`SILENCE`] without a sign of life, or [`LONGEST`] in all.
//!   Then all contexts are lost, and nothing else. If only one site can have been the cause, it gets no more contexts until the
//!   browser ends; nobody does after [`MOST_DEATHS`] of these within ten minutes.
//!
//! Pictures come back in memory that both processes see (`lean_sys::Sheet`). The graphics processor writes there, and who shows the picture
//! copies it into the canvas, once.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod context;
pub mod far;
mod office;
mod own;
mod record;
pub mod relay;
pub mod serve;
#[cfg(test)]
mod tests;

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lean_ipc::gl::Order;
use lean_ipc::{Message, Port, SendError};

pub use context::{Context, Frame};
pub use lean_ipc::gl::Look;
pub use office::{LONGEST, MOST_DEATHS, SILENCE};

/// Contexts of one page.
pub const MOST: usize = 8;

const INVALID_VALUE: u32 = 0x501;
const INVALID_OPERATION: u32 = 0x502;
const OUT_OF_MEMORY: u32 = 0x505;
const CONTEXT_LOST: u32 = 0x9242;

static ALLOWED: AtomicBool = AtomicBool::new(false);

/// Whether this build has a WebGL backend. Opening the device is left to the helper.
pub const SUPPORTED: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));

/// Lets pages of this process request contexts. Starts nothing.
pub fn allow() {
    ALLOWED.store(true, Ordering::Relaxed);
}

/// Whether pages can have contexts: not before [`allow`], and only on macOS on Apple silicon.
pub fn available() -> bool {
    SUPPORTED && ALLOWED.load(Ordering::Relaxed)
}

/// The number of the process that draws, if there is one now.
pub fn process() -> Option<u32> {
    office::Office::get().process()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What an order counts while it is under way.
fn cost(order: &Order) -> usize {
    order.size() + 1024
}

/// Sends in the slow lane, and waits for room. False once the connection is over.
fn push<M: Message>(port: &Port, about: u64, message: &M, file: Option<&OwnedFd>) -> bool {
    loop {
        let Ok(files) = file.map(OwnedFd::try_clone).transpose() else { return false };
        match port.send_with(about, message, files.into_iter().collect()) {
            Ok(()) => return true,
            // Who does not read is ended elsewhere.
            Err(SendError::Full) => {
                port.flush(Duration::from_secs(1));
            }
            Err(_) => return false,
        }
    }
}
