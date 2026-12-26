//! Dragging in the window, with the page in the process of the window and in one of its own,
//! and with a frame of another site in it.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;

/// Something to drag, a field, a place that takes what it can get, one frame, and one with a
/// frame of a third site in its upper half. The page
/// begins 74 px below the top of the window.
const PAGE: &str = "<title>none</title><style>body { margin: 0; font: 16px/20px sans-serif } * { box-sizing: border-box }</style>\
    <div id=a draggable=true style='height:40px;width:200px'>drag me</div>\
    <input id=i style='display:block;height:40px;width:200px'>\
    <div id=b style='height:60px;width:200px'>here</div>\
    <iframe src='FRAME' style='border:0;display:block;height:100px;width:200px'></iframe>\
    <iframe src='OUTER' style='border:0;display:block;height:100px;width:200px'></iframe>\
    <script>const heard = [], say = (x) => { heard.push(x); document.title = heard.join(' '); };\
    a.ondragstart = (e) => { e.dataTransfer.setData('text/plain', 'secret'); };\
    a.ondragend = (e) => say('end=' + e.dataTransfer.dropEffect);\
    i.oninput = (e) => say(e.inputType + '=' + i.value);\
    let early = '';\
    b.ondragover = (e) => { early += e.dataTransfer.getData('text/plain') + e.dataTransfer.files.length; e.preventDefault(); };\
    b.ondrop = (e) => { e.preventDefault(); const f = e.dataTransfer.files[0];\
        if (f) f.text().then((t) => say('file=' + f.name + '=' + t));\
        else say('drop=' + e.dataTransfer.getData('text/plain') + '=' + /[^0]/.test(early)); };\
    addEventListener('drop', () => say('top'), true);\
    onmessage = (e) => say(e.data);</script>";

const FRAME: &str = "<body style='margin:0;height:100px'><script>let early = '';\
    addEventListener('dragover', (e) => { early += e.dataTransfer.getData('text/plain'); e.preventDefault(); });\
    addEventListener('drop', (e) => { e.preventDefault(); const f = e.dataTransfer.files[0];\
        if (f) f.text().then((t) => top.postMessage('NAME=' + f.name + '=' + t, '*'));\
        else top.postMessage('NAME=' + e.dataTransfer.getData('text/plain') + '=' + early, '*'); });</script>";

#[test]
fn things_are_dragged_and_dropped() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines.next().and_then(Result::ok).unwrap_or_default();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            let body = if first.contains("/frame") {
                FRAME.replace("NAME", "inner")
            } else if first.contains("/outer") {
                let deep = format!("<iframe src='http://third.localhost:{port}/frame' style='border:0;display:block;height:50px;width:200px'></iframe>");
                FRAME.replace("<script>", &format!("{deep}<script>")).replace("NAME", "outer")
            } else {
                PAGE.replace("FRAME", &format!("http://localhost:{port}/frame")).replace("OUTER", &format!("http://localhost:{port}/outer"))
            };
            let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: text/html";
            let _ = write!(stream, "{head}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    let dir = std::env::temp_dir().join(format!("lean_window-dragging-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a b.txt");
    std::fs::write(&file, "words").unwrap();
    let file = file.display();
    let open = format!("open http://127.0.0.1:{port}/\nwait-loaded\nwait-idle\n");
    let alone = "eval document.title = /top|outer/.test(document.title) ? 'leaked' : 'fine'\nwait-idle\nexpect-title fine\n";
    let script = [
        // Into the place, into the field, and where nobody takes it.
        format!("{open}drag 20 90 20 170\nwait-idle\nexpect-title top drop=secret=false end=copy\n"),
        format!("{open}drag 20 90 100 134\nwait-idle\nexpect-title top insertFromDrop=secret end=copy\n"),
        format!("{open}drag 20 90 400 90\nwait-idle\nexpect-title end=none\n"),
        // The page around a frame does not get what is dropped there.
        format!("{open}drag 20 90 20 260\nwait-idle\nexpect-title inner=secret=\nexpect-title end=copy\neval document.title.includes('top') && (document.title = 'told')\nwait-idle\nexpect-title inner\n"),
        // Files.
        format!("{open}drop-file 20 170 {file}\nwait-idle\nexpect-title file=a b.txt=words\n"),
        format!("{open}drop-file 20 260 {file}\nwait-idle\nexpect-title inner=a b.txt=words\n"),
        // In a frame in a frame only that gets it, and beside it only the one around it.
        format!("{open}drop-file 20 340 {file}\nwait-idle\nexpect-title inner=a b.txt=words\n{alone}"),
        format!("{open}drag 20 90 20 340\nwait-idle\nexpect-title inner=secret=\n{alone}"),
        format!("{open}drop-file 20 390 {file}\nwait-idle\nexpect-title outer=a b.txt=words\neval document.title = /top|inner/.test(document.title) ? 'leaked' : 'fine'\nwait-idle\nexpect-title fine\n"),
        "quit\n".to_owned(),
    ]
    .concat();
    let path = dir.join("script");
    std::fs::write(&path, &script).unwrap();
    for apart in [false, true] {
        let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
            .args(["--offscreen", "--local-only", "--size", "640x480"])
            .args(apart.then_some("--page-processes"))
            .arg("--script")
            .arg(&path)
            .output()
            .unwrap();
        let errors = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !errors.contains("is given up"), "{apart} {:?}: {errors}", out.status);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
