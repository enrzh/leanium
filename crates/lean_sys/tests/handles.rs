//! Descriptors through a socket.

use std::fs::File;
use std::io::{pipe, ErrorKind, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;

use lean_sys::{receive_with_handles, send_with_handles, MAX_HANDLES};

fn null() -> OwnedFd {
    File::open("/dev/null").unwrap().into()
}

#[test]
fn a_pipe_arrives_and_works() {
    let (a, b) = UnixStream::pair().unwrap();
    let (mut read, write) = pipe().unwrap();
    assert_eq!(send_with_handles(a.as_fd(), b"one", &[write.into()]).unwrap(), 3);
    let (mut bytes, mut handles) = ([0; 16], Vec::new());
    assert_eq!(receive_with_handles(b.as_fd(), &mut bytes, &mut handles).unwrap(), 3);
    assert_eq!((&bytes[..3], handles.len()), (&b"one"[..], 1));
    // Our end was dropped, so this is the only one left.
    let mut write = File::from(handles.remove(0));
    write.write_all(b"through").unwrap();
    drop(write);
    let mut text = String::new();
    read.read_to_string(&mut text).unwrap();
    assert_eq!(text, "through");
}

#[test]
fn bytes_alone_and_the_end() {
    let (a, b) = UnixStream::pair().unwrap();
    send_with_handles(a.as_fd(), b"x", &[]).unwrap();
    drop(a);
    let (mut bytes, mut handles) = ([0; 16], Vec::new());
    assert_eq!(receive_with_handles(b.as_fd(), &mut bytes, &mut handles).unwrap(), 1);
    assert_eq!(receive_with_handles(b.as_fd(), &mut bytes, &mut handles).unwrap(), 0);
    assert!(handles.is_empty());
}

#[test]
fn too_many_or_without_a_byte_are_refused() {
    let (a, _b) = UnixStream::pair().unwrap();
    let many: Vec<OwnedFd> = (0..=MAX_HANDLES).map(|_| null()).collect();
    let error = send_with_handles(a.as_fd(), b"x", &many).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert_eq!(send_with_handles(a.as_fd(), b"", &many[..1]).unwrap_err().kind(), ErrorKind::InvalidInput);
    send_with_handles(a.as_fd(), b"x", &many[..MAX_HANDLES]).unwrap();
}

#[test]
fn a_closed_end_is_an_error_and_no_signal() {
    let (a, b) = UnixStream::pair().unwrap();
    drop(b);
    assert!(send_with_handles(a.as_fd(), b"x", &[]).is_err());
}
