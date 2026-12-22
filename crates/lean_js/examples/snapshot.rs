//! Makes the startup snapshots that `lean_js` embeds.
//!
//!     cargo run --release -p lean_js --example snapshot
//!
//! Run it again after any change in `crates/lean_js/src`; the test
//! `snapshot_is_current` says when that is needed. Each mode is made in a
//! process of its own, as V8's flags are process-wide. With `jit <path>` or
//! `jitless <path>` one snapshot goes to `path`.

use std::process::Command;

use lean_js::{build_snapshot, JsMode};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [mode, path] = &args[..] {
        let mode = if mode == "jitless" {
            JsMode::Jitless
        } else {
            JsMode::Jit
        };
        let file = build_snapshot(mode).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(path, &file).expect("write snapshot");
        println!("{path}: {} KB", file.len() >> 10);
        return;
    }
    let exe = std::env::current_exe().expect("own path");
    let src = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
    for mode in ["jit", "jitless"] {
        let path = format!("{src}/snapshot_{mode}.bin");
        let status = Command::new(&exe).args([mode, &path]).status();
        assert!(status.is_ok_and(|s| s.success()), "{mode} failed");
    }
    println!("rebuild lean_js, then run its tests");
}
