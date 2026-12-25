//! A film in a window, from a server on this machine.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;

const PAGE: &[u8] = b"<title>waits</title><video id=v src=/red.mp4 muted></video><script>
    v.onended = () => document.title = 'ended ' + v.videoWidth + 'x' + v.videoHeight;
    v.play().catch(e => document.title = e.name)</script>";

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines.next().and_then(Result::ok).unwrap_or_default();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            let (kind, body): (_, &[u8]) = if first.starts_with("GET /red.mp4 ") {
                ("video/mp4", include_bytes!("../../lean_shell/tests/data/red.mp4"))
            } else {
                ("text/html", PAGE)
            };
            let head = format!("HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\nconnection: close");
            let _ = write!(stream, "{head}\r\ncontent-length: {}\r\n\r\n", body.len());
            let _ = stream.write_all(body);
        }
    });
    url
}

#[test]
fn a_muted_film_plays_in_a_window() {
    let url = serve();
    let file = std::env::temp_dir().join(format!("lean_window-media-{}.txt", std::process::id()));
    let script = format!("open {url}\nwait-loaded\nwait 2000\nexpect-title ended 64x32\nquit\n");
    std::fs::write(&file, script).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
        .args(["--offscreen", "--local-only", "--size", "640x480", "--script"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}: {}", out.status, String::from_utf8_lossy(&out.stderr));
    let _ = std::fs::remove_file(&file);
}
