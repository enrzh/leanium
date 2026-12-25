//! A program that is started alone has nothing of this one.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;

fn sh(script: &str, variables: &[(&str, &str)]) -> String {
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    let args = [OsStr::new("-c"), OsStr::new(script)];
    let mut p = lean_sys::start_alone(Path::new("/bin/sh"), &args, variables, theirs.as_fd(), None).unwrap();
    drop(theirs);
    let mut said = String::new();
    ours.read_to_string(&mut said).unwrap();
    assert!(p.wait().unwrap().success(), "{said}");
    assert!(p.try_wait().unwrap().is_some());
    // The number may be somebody else's by now.
    p.kill().unwrap();
    said
}

#[test]
fn nothing_else_is_open() {
    // One that would be passed on to any other program.
    let null = File::open("/dev/null").unwrap();
    // SAFETY: a copy that nobody else knows of.
    let open = unsafe { OwnedFd::from_raw_fd(libc::dup(null.as_raw_fd())) };
    let n = open.as_raw_fd();
    let said = sh(&format!("if [ -e /dev/fd/{n} ]; then echo open >&0; else echo closed >&0; fi"), &[]);
    assert_eq!(said, "closed\n");
}

#[test]
fn it_gets_what_it_is_given() {
    // SAFETY: only this test looks at this name.
    unsafe { std::env::set_var("LEANIUM_ALONE", "1") };
    assert_eq!(sh("echo \"$A,$LEANIUM_ALONE,$PWD\" >&0", &[("A", "b c")]), "b c,,/\n");
    assert!(lean_sys::start_alone(Path::new("/does/not/exist"), &[], &[], File::open("/dev/null").unwrap().as_fd(), None).is_err());
}

#[test]
fn it_can_be_ended() {
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    let mut p = lean_sys::start_alone(Path::new("/bin/cat"), &[], &[], theirs.as_fd(), None).unwrap();
    drop(theirs);
    ours.write_all(b"x").unwrap();
    assert!(p.try_wait().unwrap().is_none());
    p.kill().unwrap();
    assert!(!p.wait().unwrap().success());
}
