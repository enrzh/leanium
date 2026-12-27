//! `leanium-call`: has the network of the video calls of one document behind a fence, for a
//! browser that has started it with a socket as standard input. See `lean_call`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    match lean_call::serve::serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("leanium-call: {why}");
            ExitCode::FAILURE
        }
    }
}
