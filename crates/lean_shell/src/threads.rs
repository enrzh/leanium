//! Threads whose number a page has a say in. The system may have none left, and
//! `std::thread::spawn` panics then, which ends the browser with all its tabs.

use std::io;
use std::thread::{Builder, JoinHandle};

/// Starts a thread for the job of this one. If there is none to be had, `work` is dropped.
pub(crate) fn start(name: &str, work: impl FnOnce() + Send + 'static) -> io::Result<JoinHandle<()>> {
    #[cfg(test)]
    if NONE_LEFT.with(std::cell::Cell::get) {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    Builder::new().name(name.to_owned()).spawn(lean_sys::same_job(work))
}

#[cfg(test)]
thread_local! {
    static NONE_LEFT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Does something while this thread gets no others from [`start`].
#[cfg(test)]
pub(crate) fn without<R>(f: impl FnOnce() -> R) -> R {
    NONE_LEFT.with(|n| n.set(true));
    let result = f();
    NONE_LEFT.with(|n| n.set(false));
    result
}
