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
    assert!(middle[..3].iter().all(|&v| v > 200), "{middle:?}");

    b.pointer_moved(300.0, 300.0);
    b.secondary(true, Mods::default(), Instant::now());
    b.secondary(false, Mods::default(), Instant::now());
    until(&mut b, "the print options", &mut |b| b.menu().is_some());
    assert!(b.choose_menu("Enable print backgrounds", Instant::now()));
    b.key_up(&key, mods);
    b.key(&key, mods, Instant::now());
    let mut again = None;
    until(&mut b, "print with backgrounds", &mut |b| {
        again = b.take_print();
        again.is_some()
    });
    let picture = again.unwrap().sheets.draw(0, (59, 84)).unwrap();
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

/// A printer keeps nothing: what was filled in is lost with the page until it is saved.
#[test]
fn a_form_that_was_only_printed_is_not_saved() {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>",
        "<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Annots [4 0 R] >>",
        "<< /Subtype /Widget /T (one) /FT /Tx /Rect [20 20 280 190] >>",
    ];
    let (mut form, mut places) = ("%PDF-1.4\n".to_owned(), String::new());
    for (i, object) in objects.iter().enumerate() {
        places += &format!("{:010} 00000 n \n", form.len());
        form += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let at = form.len();
    form += &format!("xref\n0 5\n0000000000 65535 f \n{places}trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{at}\n%%EOF\n");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let mut head = [0; 4096];
            let n = s.read(&mut head).unwrap_or(0);
            let (kind, body) = match head[..n].starts_with(b"GET /form.pdf") {
                true => ("application/pdf", form.as_str()),
                false => ("text/html", "<title>other</title>"),
            };
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    for page_processes in [false, true] {
        let dir = std::env::temp_dir().join(format!("lean_window-print-form-{page_processes}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, wake) = channel();
        let page_program = page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into());
        let options = Options { prints: true, downloads: Some(dir.clone()), page_processes, page_program, ..Options::default() };
        let mut b = Browser::new(options, (600, 500), 1.0, Arc::new(move || {
            let _ = tx.send(());
        }));
        let mut pixels = vec![0; 600 * 500];
        let mut until = |b: &mut Browser, what: &str, done: &mut dyn FnMut(&mut Browser) -> bool| {
            let start = Instant::now();
            while !done(b) {
                assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?} {:?}", b.title(), b.dialog());
                let _ = wake.recv_timeout(Duration::from_millis(5));
                b.update(Instant::now());
                if b.needs_frame() {
                    b.draw(&mut pixels, Instant::now());
                }
            }
        };
        b.navigate(&format!("{url}form.pdf"), Instant::now());
        b.update(Instant::now());
        until(&mut b, "the form", &mut |b| b.complete() && b.settled() && b.url().ends_with("form.pdf"));
        b.pointer_moved(300.0, 300.0);
        b.pointer_pressed(Mods::default(), Instant::now());
        b.pointer_released(false, Instant::now());
        let press = |b: &mut Browser, name: &str| {
            let (key, mods) = parse_key(name).unwrap();
            b.key(&key, mods, Instant::now());
            b.key_up(&key, mods);
        };
        press(&mut b, "a");
        until(&mut b, "the letter", &mut |b| b.settled());
        press(&mut b, "cmd+p");
        until(&mut b, "something to print", &mut |b| b.take_print().is_some());
        b.navigate(&url, Instant::now());
        until(&mut b, "the question", &mut |b| b.dialog().is_some());
        assert!(b.answer_dialog(false, false));
        until(&mut b, "the form again", &mut |b| b.dialog().is_none() && b.settled());
        assert!(b.url().ends_with("form.pdf"));

        // A file is another matter. Below the page, as a field has another menu.
        b.pointer_moved(3.0, 490.0);
        b.secondary(true, Mods::default(), Instant::now());
        b.secondary(false, Mods::default(), Instant::now());
        until(&mut b, "the menu", &mut |b| b.menu().is_some());
        assert!(b.choose_menu("Save as PDF", Instant::now()));
        until(&mut b, "the file", &mut |b| b.downloads().rows().iter().any(|r| r.state == "Saved"));
        assert!(String::from_utf8_lossy(&std::fs::read(dir.join("form-filled.pdf")).unwrap()).contains("<FEFF0061>"));
        b.navigate(&url, Instant::now());
        until(&mut b, "the other page", &mut |b| {
            assert!(b.dialog().is_none());
            b.title() == "other"
        });
        std::fs::remove_dir_all(dir).unwrap();
    }
}
