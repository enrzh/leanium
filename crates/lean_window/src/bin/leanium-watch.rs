//! `leanium-watch`: keeps the list of tabs of a window and starts it again after
//! a crash. The window starts it; it is of no use by hand. See `recover.rs`.
#![forbid(unsafe_code)]

// As a part of this program and not of the library, so that nothing of the
// browser is linked: it is there all the time and has to be tiny.
#[allow(dead_code)]
#[path = "../recover.rs"]
mod recover;

fn main() -> std::process::ExitCode {
    match recover::watch(std::env::args_os().skip(1)) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leanium-watch: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
