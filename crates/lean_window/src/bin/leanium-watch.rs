//! `leanium-watch`: keeps the list of tabs of a window and starts it again after
//! a crash. The window starts it; it is of no use by hand. See `recover.rs`.
//!
//! In a browser that can update itself it also watches the first run of a new version, and starts
//! the window again for one: see `lean_update::swap`.
#![forbid(unsafe_code)]

// As a part of this program and not of the library, so that nothing of the
// browser is linked: it is there all the time and has to be tiny.
#[allow(dead_code)]
#[path = "../recover.rs"]
mod recover;

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let update = args.split_first().filter(|_| lean_update::Source::built_in().is_some()).and_then(|(what, rest)| {
        lean_sys::close_inherited();
        lean_update::swap::help(what, rest.iter().cloned())
    });
    match update.unwrap_or_else(|| recover::watch(args.into_iter())) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leanium-watch: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
