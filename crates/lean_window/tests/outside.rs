//! Links for other programs, with stand-ins for these: with the page in the process of the
//! window and in one of its own, and with a frame of another site in it.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;

/// The page begins 74 px below the top of the window; each link has 40 px.
const PAGE: &str = "<title>page</title><style>body { margin: 0 } a { display: block; height: 40px; width: 200px }</style>\
    <a href='mailto:a@b.test?subject=x'>mail</a><a href='file:///etc/hosts'>file</a><a id=t href='#'>script</a>\
    <iframe src='FRAME' style='border:0;display:block;height:80px;width:200px'></iframe>\
    <script>t.onclick = (e) => { e.preventDefault(); location.href = 'tel:123'; };\
    if (location.hash === '#early') location.href = 'mailto:early@b.test';</script>";

const FRAME: &str = "<body style='margin:0'><a href='sms:1' style='display:block;height:40px'>inner</a>\
    <script>document.links[0].click()</script>";

#[test]
fn the_user_is_asked_before_another_program_opens() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines.next().and_then(Result::ok).unwrap_or_default();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            let body = if first.contains("/frame") { FRAME.to_owned() } else { PAGE.replace("FRAME", &format!("http://localhost:{port}/frame")) };
            let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: text/html";
            let _ = write!(stream, "{head}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    let at = format!("http://127.0.0.1:{port}");
    let script = format!(
        "open {at}/#early\nwait-loaded\nwait-idle\nexpect-no-question\n\
         click 20 90\nexpect-question {at} wants to open the program for mailto\nwait 700\nclick-question Allow\nwait-idle\nexpect-no-question\n\
         click 20 130\nwait-idle\nexpect-no-question\n\
         click 20 210\nexpect-question http://localhost:{port} wants to open the program for sms\nwait 700\nclick-question Allow\nwait-idle\n\
         click 20 170\nexpect-question wants to open the program for tel\nwait 700\nclick-question Block\nwait-idle\n\
         click 20 90\nwait-idle\nexpect-no-question\nexpect-title page\nquit\n"
    );
    for apart in [false, true] {
        let dir = std::env::temp_dir().join(format!("lean_window-outside-{}-{apart}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("script");
        std::fs::write(&file, &script).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
            .args(["--offscreen", "--local-only", "--stand-ins", "--size", "900x480", "--profile"])
            .arg(dir.join("profile"))
            .args(apart.then_some("--page-processes"))
            .arg("--script")
            .arg(&file)
            .output()
            .unwrap();
        let errors = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !errors.contains("is given up"), "{apart} {:?}: {errors}", out.status);
        let opened: Vec<_> = errors.lines().filter_map(|l| l.split_once("opened outside: ")).map(|l| l.1).collect();
        assert_eq!(opened, ["mailto:a@b.test?subject=x", "sms:1"], "{apart}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
