//! `leanium-decode`: runs one decoder of the system behind a fence, for a
//! browser that has started it with a socket as standard input. See
//! `lean_decode`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    match lean_decode::serve::serve(std::env::args().nth(1).as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("leanium-decode: {why}");
            ExitCode::FAILURE
        }
    }
}
