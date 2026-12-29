//! How the programs are linked on macOS.
//!
//! `-fixup_chains`: V8 and Rust have 1.4 MB of tables of addresses, which are only right once it
//! is known where the program lies. In the old format, the default for macOS 11, each process
//! writes all of them at its start, and has pages of its own from then on. In this one the
//! system does it for a page when that is first read (from macOS 13 on), and can drop it again.
//!
//! `-dead_strip_dylibs`: crates for windows ask for AppKit. The process of a page has nothing
//! of that, but would load it, with 130 more libraries that all have something to write.

fn main() {
    // Only the isolated manifest defines this feature.
    println!("cargo:rustc-check-cfg=cfg(feature, values(\"rune-ui\"))");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg-bins=-Wl,-fixup_chains");
        println!("cargo:rustc-link-arg-bin=leanium-page=-Wl,-dead_strip_dylibs");
    }
}
