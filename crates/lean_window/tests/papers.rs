//! PDF files in tabs, with and without page processes. Every test has a folder of
//! its own. Needs `leanium-decode` next to `leanium-window`: `cargo build -p
//! lean_decode` first.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_window::input::{Key, Mods};
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 500);

const FONT: &str = "/Resources << /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>";

/// A file with a page of 300 x 200 points for each of these drawings.
fn pdf(pages: &[&str], trailer: &str) -> Vec<u8> {
    let kids: String = (0..pages.len()).map(|i| format!("{} 0 R ", 3 + 2 * i)).collect();
    let mut objects = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_owned(), format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len())];
    for (i, drawing) in pages.iter().enumerate() {
        // A comment at the start of a drawing has more entries for its page.
        let more = drawing.strip_prefix('%').and_then(|d| d.lines().next()).unwrap_or("");
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents {} 0 R {FONT} {more} >>", 4 + 2 * i));
        objects.push(format!("<< /Length {} >>\nstream\n{drawing}\nendstream", drawing.len()));
    }
    let (mut out, mut places) = ("%PDF-1.4\n".to_owned(), String::new());
    for (i, object) in objects.iter().enumerate() {
        places += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let (at, count) = (out.len(), objects.len() + 1);
    out += &format!("xref\n0 {count}\n0000000000 65535 f \n{places}trailer\n<< /Size {count} /Root 1 0 R {trailer}>>\nstartxref\n{at}\n%%EOF\n");
    out.into_bytes()
}

const RED: &str = "1 0 0 rg 0 0 300 200 re f";
const BLUE: &str = "0 0 1 rg 0 0 300 200 re f";
/// Text on red, and a link at the left edge of the middle that leads to the bill.
const TEXT: &str = "%/Annots [<< /Type /Annot /Subtype /Link /Rect [0 80 40 120] /A << /S /URI /URI (BASE/bill.pdf) >> >>]
1 0 0 rg 0 0 300 200 re f 0 g BT /F 24 Tf 20 150 Td (Hello wide world) Tj ET";
const MORE: &str = "BT /F 24 Tf 20 150 Td (A World of text) Tj ET";

/// The files, by path, with a header.
fn file(path: &str) -> (&'static str, Vec<u8>) {
    match path {
        "/bill.pdf" => ("x-a: b", pdf(&[RED, BLUE], "")),
        // No policy of its own keeps the pages away.
        "/strict.pdf" => ("content-security-policy: default-src 'none'; style-src 'none'", pdf(&[RED, BLUE], "")),
        "/down.pdf" => ("content-disposition: attachment", pdf(&[RED], "")),
        "/locked.pdf" => {
            let bytes = |c: &str| format!("<{}>", c.repeat(32));
            let locked = format!("/Encrypt << /Filter /Standard /V 1 /R 2 /P -4 /O {} /U {} >> /ID [<01> <01>] ", bytes("41"), bytes("42"));
            ("x-a: b", pdf(&[RED], &locked))
        }
        _ => ("x-a: b", b"%PDF-1.4 bill".to_vec()),
    }
}

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let here = base.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut got, mut chunk) = (Vec::new(), [0u8; 2048]);
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let head = String::from_utf8_lossy(&got).into_owned();
            let (header, body) = match head.split(' ').nth(1).unwrap_or("") {
                "/text.pdf" => ("x-a: b", pdf(&[&TEXT.replace("BASE", &here), BLUE, MORE], "")),
                path => file(path),
            };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/pdf\r\n{header}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(&body);
        }
    });
    base
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
    dir: PathBuf,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Bench {
    fn new(name: &str, page_processes: bool) -> Bench {
        let dir = std::env::temp_dir().join(format!("lean_window-papers-{name}-{page_processes}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let page_program = page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into());
        let options = Options { page_processes, page_program, downloads: Some(dir.clone()), ..Options::default() };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake, dir }
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Bench) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?} at {:?}", self.b.title(), self.b.address());
            self.step();
        }
    }

    fn open(&mut self, url: &str, title: &str) {
        self.b.navigate(url, Instant::now());
        self.until(title, |t| t.b.title() == title && t.b.complete() && !t.b.loading());
    }

    fn count(&self, color: u32) -> usize {
        self.pixels.iter().filter(|p| **p & 0x00ff_ffff == color).count()
    }

    /// Clicks on the link and looks at the file.
    fn saves(&mut self, bytes: &[u8]) {
        self.b.pointer_moved(565.0, HEIGHT + 20.0);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
        self.until("the file", |t| t.b.downloads().rows().iter().any(|r| r.state == "Saved"));
        let files: Vec<PathBuf> = std::fs::read_dir(&self.dir).unwrap().map(|f| f.unwrap().path()).collect();
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(std::fs::read(&files[0]).unwrap(), bytes);
    }
}

/// Runs it both ways.
fn both(name: &str, f: impl Fn(&mut Bench, &str)) {
    for page_processes in [false, true] {
        f(&mut Bench::new(name, page_processes), &serve());
    }
}

#[test]
fn pages_are_shown_as_one_scrolls() {
    both("scroll", |t, base| {
        t.open(&format!("{base}/bill.pdf"), "bill.pdf");
        t.until("the first page", |t| t.count(0x00ff_0000) > 100_000);
        t.b.scroll_to(1000.0, Instant::now());
        t.until("the second page", |t| t.count(0x0000_00ff) > 80_000);
        t.b.scroll_to(0.0, Instant::now());
        t.until("the top", |t| t.count(0x00ff_0000) > 100_000);
        t.saves(&pdf(&[RED, BLUE], ""));
    });
}

#[test]
fn pages_follow_the_size_that_the_user_wants() {
    both("zoom", |t, base| {
        t.open(&format!("{base}/bill.pdf"), "bill.pdf");
        t.until("a page of 400 x 267", |t| t.count(0x00ff_0000) > 100_000);
        for _ in 0..5 {
            t.b.key(&Key::Text("-".into()), Mods { meta: true, ..Mods::default() }, Instant::now());
        }
        assert_eq!(t.b.zoom(), 50);
        // Half as wide and high, and so the second one is seen, too.
        t.until("smaller pages", |t| [0x00ff_0000, 0x0000_00ff].iter().all(|c| (24_000..28_000).contains(&t.count(*c))));
    });
}

#[test]
fn a_file_with_a_password_can_be_saved() {
    both("locked", |t, base| {
        t.open(&format!("{base}/locked.pdf"), "locked.pdf");
        t.until("settled", |t| t.b.settled());
        t.saves(&file("/locked.pdf").1);
    });
}

#[test]
fn an_attachment_is_saved_at_once() {
    both("attachment", |t, base| {
        t.b.navigate(&format!("{base}/down.pdf"), Instant::now());
        t.until("the file", |t| t.b.downloads().rows().iter().any(|r| r.state == "Saved"));
    });
}

#[test]
fn text_is_found_and_selected_and_links_are_followed() {
    both("text", |t, base| {
        t.open(&format!("{base}/text.pdf"), "text.pdf");
        t.until("the first page", |t| t.count(0x00ff_0000) > 90_000);
        let plain = t.count(0x00ff_0000);
        let first = t.pixels.iter().position(|p| *p & 0x00ff_ffff == 0x00ff_0000).unwrap();
        let (left, top) = ((first % SIZE.0 as usize) as f32, (first / SIZE.0 as usize) as f32);
        let place = |x: f32, y: f32| (left + x * 96.0 / 72.0, top + (200.0 - y) * 96.0 / 72.0);

        t.b.key(&Key::Text("f".into()), Mods { meta: true, ..Mods::default() }, Instant::now());
        for c in "world".chars() {
            t.b.key(&Key::Text(c.to_string()), Mods::default(), Instant::now());
        }
        t.until("both matches", |t| t.b.found().is_some_and(|f| f.count == 2 && !f.more));
        t.until("a mark", |t| t.count(0x00ff_0000) + 500 < plain);
        // The second one is two pages further down.
        for _ in 0..2 {
            t.b.key(&Key::Enter, Mods::default(), Instant::now());
        }
        t.until("the second match", |t| t.b.found().is_some_and(|f| f.at == Some(1)) && t.count(0x00ff_0000) < plain / 2);
        t.b.key(&Key::Escape, Mods::default(), Instant::now());
        t.b.scroll_to(0.0, Instant::now());
        t.until("the top without marks", |t| t.count(0x00ff_0000) == plain);

        let ((x, y), (end, _)) = (place(21.0, 156.0), place(120.0, 156.0));
        t.b.pointer_moved(x, y);
        t.b.pointer_pressed(Mods::default(), Instant::now());
        t.b.pointer_moved(end, y);
        t.b.pointer_released(false, Instant::now());
        t.until("the selection", |t| t.count(0x00ff_0000) + 1000 < plain);

        let (x, y) = place(20.0, 100.0);
        // The page is only read once the pointer is there.
        t.b.pointer_moved(x, y);
        t.until("the link", |t| {
            t.b.pointer_moved(x + 1.0, y);
            t.b.pointer_moved(x, y);
            t.b.over_link()
        });
        t.b.pointer_pressed(Mods::default(), Instant::now());
        t.b.pointer_released(false, Instant::now());
        t.until("the bill", |t| t.b.title() == "bill.pdf" && t.b.address().ends_with("/bill.pdf"));
    });
}
