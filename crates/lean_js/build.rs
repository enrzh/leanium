//! Fingerprints the sources that shape a startup snapshot, so that a snapshot
//! made from other sources is recognised as stale and not used.

use std::fs;
use std::path::Path;

fn main() {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut files = Vec::new();
    collect(Path::new("src"), &mut files);
    files.sort();
    for path in files {
        println!("cargo:rerun-if-changed={}", path.display());
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        // The snapshots themselves are not part of what they are made from.
        if name.ends_with(".bin") {
            continue;
        }
        let bytes = fs::read(&path).unwrap_or_default();
        for b in name.bytes().chain(bytes) {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    for b in bootstrap().bytes() {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=LEAN_JS_SOURCE_HASH={hash:016x}");
}

/// Makes a part of the prelude of the files in `bootstrap.list`, and a list of
/// their names. Returns what the snapshot depends on.
fn bootstrap() -> String {
    let list_path = "bootstrap.list";
    println!("cargo:rerun-if-changed={list_path}");
    let list = fs::read_to_string(list_path).expect(list_path);
    let mut script = String::from("\n  const bootstraps = {\n    __proto__: null,\n");
    let mut names = Vec::new();
    let mut calls = Vec::new();
    for line in list.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split_whitespace();
        let path = Path::new(words.next().unwrap_or_default());
        println!("cargo:rerun-if-changed={}", path.display());
        let source = fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("{list_path}: {}: {e}", path.display()));
        // The prelude is a string of one byte per character.
        assert!(source.is_ascii(), "{}: not all is ASCII", path.display());
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let source = source.trim_end().trim_end_matches(';');
        let args: Vec<&str> = words.collect();
        // V8 compiles a function in parentheses with the code around it, as it
        // expects a call. One without arguments may never be called.
        let start = source.lines().take_while(|line| line.trim_start().starts_with("//")).map(|line| line.len() + 1).sum();
        let (comment, function) = source.split_at(start);
        let inner = function.strip_prefix("(function").and_then(|rest| rest.strip_suffix(')'));
        match inner {
            Some(inner) if args.is_empty() => script += &format!("    {name:?}:\n{comment}function{inner}\n    ,\n"),
            _ => script += &format!("    {name:?}:\n{source}\n    ,\n"),
        }
        if !args.is_empty() {
            calls.push((name.clone(), args.join(" ")));
        }
        names.push(name);
    }
    script += "  };\n";
    let out = std::env::var("OUT_DIR").unwrap();
    fs::write(Path::new(&out).join("bootstrap.js"), &script).unwrap();
    let lists = format!("(&{names:?}, &{calls:?})");
    fs::write(Path::new(&out).join("bootstrap.rs"), &lists).unwrap();
    script + &lists
}

fn collect(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else if matches!(path.extension().and_then(|e| e.to_str()), Some("rs" | "js" | "html")) {
            out.push(path);
        }
    }
}
