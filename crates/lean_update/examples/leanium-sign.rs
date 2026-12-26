//! Makes the key for the list of versions, and signs the list with it. `tools/make-update` calls it.
//!
//! ```text
//! leanium-sign --new-key FILE    makes a key, and prints its public half
//! leanium-sign --public FILE     prints the public half of a key
//! leanium-sign FILE              signs the list on standard input, and prints it
//! ```
//!
//! The key itself is written to that file only, which nobody else can read, and never printed.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

use lean_update::list::{digits, List, MAX_LIST};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};

fn read(path: &str) -> Result<Ed25519KeyPair, String> {
    let file = File::open(path).map_err(|e| format!("cannot open the key: {e}"))?;
    let about = file.metadata().map_err(|e| e.to_string())?;
    if !about.is_file() || about.mode() & 0o077 != 0 {
        return Err("others can read the key: chmod 600 it".into());
    }
    let mut bytes = Vec::new();
    file.take(4096).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let key = Ed25519KeyPair::from_pkcs8(&bytes).map_err(|_| "this file is no key".to_owned());
    bytes.fill(0);
    std::hint::black_box(&bytes);
    key
}

fn new_key(path: &str) -> Result<Ed25519KeyPair, String> {
    let bytes = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "no random numbers")?;
    // Never over one that is there.
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).map_err(|e| format!("cannot write the key: {e}"))?;
    file.write_all(bytes.as_ref()).and_then(|()| file.sync_all()).map_err(|e| e.to_string())?;
    read(path)
}

fn sign(path: &str) -> Result<Vec<u8>, String> {
    let key = read(path)?;
    let mut text = Vec::new();
    std::io::stdin().take(MAX_LIST as u64 + 1).read_to_end(&mut text).map_err(|e| e.to_string())?;
    let signature = digits(key.sign(&text).as_ref());
    let list = [&text[..], format!("sign {signature}\n").as_bytes()].concat();
    // As the browser reads it.
    let public = key.public_key().as_ref().try_into().map_err(|_| "this is another kind of key")?;
    List::read(&list, &public).map_err(|e| e.to_string())?;
    Ok(list)
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let public = |key: Ed25519KeyPair| format!("{}\n", digits(key.public_key().as_ref())).into_bytes();
    let done = match args[..] {
        ["--new-key", path] => new_key(path).map(public),
        ["--public", path] => read(path).map(public),
        [path] if !path.starts_with('-') => sign(path),
        _ => Err("usage: leanium-sign [--new-key | --public] FILE".into()),
    };
    match done.and_then(|out| std::io::stdout().write_all(&out).map_err(|e| e.to_string())) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leanium-sign: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
