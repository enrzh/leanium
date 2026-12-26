//! What goes to the print dialog. No dialog is ever shown here. Needs `leanium-decode` next to
//! `leanium-window`: `cargo build -p lean_decode` first.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_window::input::{parse_key, Mods};
use lean_window::{Browser, Options};

#[test]
fn a_page_goes_to_the_printer_or_to_a_file() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let _ = s.read(&mut [0; 4096]);
            let body = "<!doctype html><title>red</title><style>body{margin:0}@media print{div{height:3000px;background:#f00}}</style><div></div>";
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    let dir = std::env::temp_dir().join(format!("lean_window-print-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (tx, wake) = channel();
    let options = Options { prints: true, downloads: Some(dir.clone()), ..Options::default() };
    let mut b = Browser::new(options, (600, 400), 1.0, Arc::new(move || drop(tx.send(()))));
    let pixels = std::cell::RefCell::new(vec![0; 600 * 400]);
    let until = |b: &mut Browser, what: &str, done: &mut dyn FnMut(&mut Browser) -> bool| {
        let start = Instant::now();
        while !done(b) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}");
            let _ = wake.recv_timeout(Duration::from_millis(5));
            b.update(Instant::now());
            if b.needs_frame() {
                b.draw(&mut pixels.borrow_mut(), Instant::now());
            }
        }
    };
    b.navigate(&url, Instant::now());
    b.update(Instant::now());
    until(&mut b, "the page", &mut |b| b.settled() && b.title() == "red");

    let (key, mods) = parse_key("cmd+p").unwrap();
    b.key(&key, mods, Instant::now());
    let mut print = None;
    until(&mut b, "something to print", &mut |b| {
        print = b.take_print();
        print.is_some()
    });
    let print = print.unwrap();
    assert_eq!((print.title.as_str(), b.downloads().is_empty()), ("red", true));
    assert!(print.sheets.sizes().len() > 1, "{:?}", print.sheets.sizes());
    let picture = print.sheets.draw(0, (59, 84)).expect("a sheet");
    assert_eq!(picture.len(), 59 * 84 * 4);
    let middle = &picture[(42 * 59 + 29) * 4..][..4];
    assert!(middle[0] > 200 && middle[1] < 60 && middle[2] < 60, "{middle:?}");

    // The other way there is still a file.
    b.pointer_moved(300.0, 300.0);
    b.secondary(true, Mods::default(), Instant::now());
    b.secondary(false, Mods::default(), Instant::now());
    until(&mut b, "the menu", &mut |b| b.menu().is_some());
    assert!(b.menu().unwrap().iter().any(|e| e.0.starts_with("Print")));
    assert!(b.choose_menu("Save as PDF", Instant::now()));
    until(&mut b, "the file", &mut |b| b.downloads().rows().iter().any(|r| r.state == "Saved"));
    assert!(std::fs::read(dir.join("red.pdf")).unwrap().starts_with(b"%PDF-"));
    assert!(b.take_print().is_none());
    std::fs::remove_dir_all(dir).unwrap();
}
