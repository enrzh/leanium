//! Typing into a page that can be edited, with the page in the process of the window and in one
//! of its own.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;

/// The title is what is in the editor.
const PAGE: &str = "<title>empty</title><body style='margin:0;font:16px/20px sans-serif'>\
    <div id=e contenteditable style='height:200px'><div><br></div></div>\
    <script>e.oninput = () => document.title = e.innerHTML</script>";

#[test]
fn a_mail_is_written_copied_and_taken_back() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: text/html";
            let _ = write!(stream, "{head}\r\ncontent-length: {}\r\n\r\n{PAGE}", PAGE.len());
        }
    });
    // The page begins 74 px below the top of the window.
    let script = format!(
        "open {url}\nwait-loaded\nclick 20 84\ntype Hi\nwait-idle\nexpect-title <div>Hi</div>\n\
         key Enter\ntype you\nwait-idle\nexpect-title <div>Hi</div><div>you</div>\n\
         key cmd+a\nkey cmd+x\nwait-idle\nkey cmd+v\nwait-idle\nexpect-title <div>you</div>\n\
         key cmd+z\nkey cmd+z\nwait-idle\nexpect-title <div>Hi</div><div>you</div>\nquit\n"
    );
    for apart in [false, true] {
        let file = std::env::temp_dir().join(format!("lean_window-editable-{}-{apart}.txt", std::process::id()));
        std::fs::write(&file, &script).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
            .args(["--offscreen", "--local-only", "--size", "640x480"])
            .args(apart.then_some("--page-processes"))
            .arg("--script")
            .arg(&file)
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&file);
        let errors = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !errors.contains("is given up"), "{apart} {:?}: {errors}", out.status);
    }
}
