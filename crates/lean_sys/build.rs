//! Compile the window's AuthenticationServices delegate against the local SDK.
use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/passkey.m");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        _ => panic!("unsupported macOS architecture"),
    };
    let obj = out.join("passkey.o");
    assert!(Command::new("clang")
        .args([
            "-arch",
            arch,
            "-mmacosx-version-min=11.0",
            "-fobjc-arc",
            "-c",
            "src/passkey.m",
            "-o"
        ])
        .arg(&obj)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("ar")
        .arg("rcs")
        .arg(out.join("libpasskey.a"))
        .arg(obj)
        .status()
        .unwrap()
        .success());
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=passkey");
    println!("cargo:rustc-link-lib=framework=AuthenticationServices");
    println!("cargo:rustc-link-lib=framework=Security");
    // `@available` calls a helper of clang's own runtime. rustc links without the default
    // libraries, so nobody else brings it.
    let runtime = Command::new("clang").arg("-print-runtime-dir").output().unwrap();
    assert!(runtime.status.success());
    println!("cargo:rustc-link-search=native={}", String::from_utf8(runtime.stdout).unwrap().trim());
    println!("cargo:rustc-link-lib=clang_rt.osx");
}
