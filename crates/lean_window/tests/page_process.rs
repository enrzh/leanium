//! A page in a fenced process of its own (`--page-processes`), from a server on
//! this machine. Needs `leanium-page` next to `leanium-window`, as cargo builds
//! them.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;

/// The title says what the first script could do.
const PAGE: &str = "<title>no script</title><body style='margin:0;background:#123456'>\
                    <button style='width:200px;height:100px' onclick='document.title = `clicked`'>fenced</button>\
                    <a href='/next' style='display:block;height:100px'>next</a>\
                    <script>document.title = 'script ran'</script>\
                    <script src='/more.js'></script>";

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines.next().and_then(Result::ok).unwrap_or_default();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            let (kind, body) = if first.contains("/more.js") {
                ("text/javascript", "document.title = 'loaded ' + document.title")
            } else {
                ("text/html", PAGE)
            };
            let head = "HTTP/1.1 200 OK\r\nconnection: close";
            let _ = write!(stream, "{head}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    url
}

#[test]
fn a_page_is_shown_from_its_own_process() {
    let url = serve();
    let file = std::env::temp_dir().join(format!("lean_window-page-{}.txt", std::process::id()));
    let shot = file.with_extension("png");
    // Points are those of the window: the page begins 74 px below its top.
    let script = format!("open {url}\nwait-loaded\nexpect-title loaded script ran\nclick 100 124\nwait-idle\nexpect-title clicked\nclick 100 224\nwait-loaded\nwait-idle\nexpect-url {url}next\nback\nwait-loaded\nscreenshot {}\nquit\n", shot.display());
    std::fs::write(&file, script).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
        .args(["--offscreen", "--page-processes", "--local-only", "--size", "640x480", "--script"])
        .arg(&file)
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{:?}: {errors}", out.status);
    // The process of the page was not given up.
    assert!(!errors.contains("leanium-page:") && !errors.contains("is given up"), "{errors}");
    assert!(std::fs::read(&shot).unwrap().starts_with(b"\x89PNG"));
    let _ = (std::fs::remove_file(&file), std::fs::remove_file(&shot));
}
