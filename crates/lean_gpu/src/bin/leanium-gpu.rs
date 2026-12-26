//! `leanium-gpu`: draws for WebGL behind a fence, for a browser that has started it with a socket as standard input. See
//! `lean_gpu`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    match lean_gpu::serve::serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("leanium-gpu: {why}");
            ExitCode::FAILURE
        }
    }
}
