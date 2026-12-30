//! Pages that script has made (`blob:`) in tabs, with and without page processes. Every
//! test has a folder of its own.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_window::input::Mods;
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 400);

/// Shows a link and boxes to click, 40 px each.
const SHOP: &str = "<!doctype html><title>shop</title><style>*{margin:0}a,div{display:block;height:40px}</style>
<a id=here>here</a><a id=tab target=_blank>tab</a><div id=win>window</div><div id=zip>zip</div>
<script>
const make = (text, type) => URL.createObjectURL(new Blob([text], { type }));
const bill = '<title>bill</title><p id=p>1 EUR</p><scr' + 'ipt>document.title += \" \" + origin</scr' + 'ipt>';
here.href = tab.href = make(bill, 'text/html');
win.onclick = () => { const u = make(bill, 'text/html'); window.open(u); URL.revokeObjectURL(u) };
zip.onclick = () => window.open(make('PK bill', 'application/zip'));
</script>";

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut got, mut chunk) = (Vec::new(), [0u8; 2048]);
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{SHOP}", SHOP.len());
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
        let dir = std::env::temp_dir().join(format!("lean_window-blob-pages-{name}-{page_processes}-{}", std::process::id()));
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

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Browser) -> bool) {
        let start = Instant::now();
        while !done(&mut self.b) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?} at {:?}", self.b.title(), self.b.address());
            self.step();
        }
    }

    fn titled(&mut self, title: &str) {
        self.until(title, |b| b.title() == title && b.complete() && !b.loading());
    }

    fn shop(&mut self, base: &str) {
        self.b.navigate(base, Instant::now());
        self.titled("shop");
        self.until("settled", |b| b.settled());
    }

    /// Clicks on the line with this number.
    fn click(&mut self, line: f32) {
        self.b.pointer_moved(20.0, HEIGHT + 20.0 + 40.0 * line);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }
}

/// Runs it both ways.
fn both(name: &str, f: impl Fn(&mut Bench, &str)) {
    for page_processes in [false, true] {
        f(&mut Bench::new(name, page_processes), &serve());
    }
}

#[test]
fn a_link_shows_it_and_the_history_keeps_it() {
    both("link", |t, base| {
        t.shop(base);
        t.click(0.0);
        let bill = format!("bill {base}");
        t.titled(&bill);
        let at = t.b.url().to_owned();
        assert!(at.starts_with(&format!("blob:{base}/")) && t.b.address() == at, "{at}");
        t.b.reload(false, Instant::now());
        t.step();
        t.titled(&bill);
        assert!(!t.b.failed());
        t.b.traverse(-1, Instant::now());
        t.titled("shop");
        t.b.traverse(1, Instant::now());
        t.titled(&bill);
        assert_eq!(t.b.url(), at);
        // Nothing of it is written down.
        let saved = t.b.saved();
        assert!(saved.tabs.iter().all(|s| !s.url.contains("blob:") && !s.title.contains("bill")), "{saved:?}");
        // An address alone leads nowhere.
        t.b.navigate(&at, Instant::now());
        t.step();
        t.until("an error", |b| b.failed() && !b.loading());
    });
}

#[test]
fn new_tabs_show_it() {
    both("tabs", |t, base| {
        t.shop(base);
        for (line, count) in [(1.0, 2), (2.0, 3)] {
            // One tab for each press.
            std::thread::sleep(Duration::from_millis(80));
            t.click(line);
            t.until("a tab", |b| b.tab_count().0 == count);
            t.b.select_tab(count - 1, Instant::now());
            t.titled(&format!("bill {base}"));
            assert!(t.b.url().starts_with(&format!("blob:{base}/")));
            t.b.select_tab(0, Instant::now());
            t.titled("shop");
        }
    });
}

#[test]
fn what_cannot_be_shown_is_saved() {
    both("zip", |t, base| {
        t.shop(base);
        t.click(3.0);
        t.until("the file", |b| b.downloads().rows().iter().any(|r| r.state == "Saved"));
        let files: Vec<PathBuf> = std::fs::read_dir(&t.dir).unwrap().map(|f| f.unwrap().path()).collect();
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(std::fs::read(&files[0]).unwrap(), b"PK bill");
    });
}

/// Check the actual request headers on both sides of the page-process boundary.
#[test]
fn popup_referrer_across_redirects() {
    for processes in [false, true] {
        for (features, hidden) in [("noreferrer", true), ("noopener", false), ("noreferrer=0", false)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let shop = format!(r#"<!doctype html><title>shop</title><style>*{{margin:0}}</style>
                <div style="height:80px" onclick="window.open('/go','_blank','{features}')">open</div>"#);
            let server = std::thread::spawn(move || {
                let mut seen = Vec::new();
                for mut stream in listener.incoming().flatten() {
                    let (mut head, mut chunk) = (Vec::new(), [0; 2048]);
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut chunk) {
                            Ok(n) if n > 0 => head.extend_from_slice(&chunk[..n]),
                            _ => break,
                        }
                    }
                    let head = String::from_utf8_lossy(&head);
                    let path = head.split_whitespace().nth(1).unwrap_or("");
                    let (status, body) = match path {
                        "/shop" => ("200 OK", shop.as_str()),
                        "/go" => ("302 Found\r\nLocation: /end\r\nReferrer-Policy: unsafe-url", ""),
                        "/end" => ("200 OK", "<title>done</title>"),
                        _ => ("404 Not Found", ""),
                    };
                    if matches!(path, "/go" | "/end") {
                        let value = head.lines().filter_map(|line| line.split_once(':'))
                            .find(|(name, _)| name.eq_ignore_ascii_case("referer")).map(|(_, v)| v.trim().to_owned());
                        seen.push((path.to_owned(), value));
                    }
                    let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    if path == "/end" {
                        break;
                    }
                }
                seen
            });
            let mut t = Bench::new("popup-referrer", processes);
            let url = format!("{base}/shop");
            t.shop(&url);
            t.click(0.0);
            t.until("tab", |b| b.tab_count().0 == 2);
            t.b.select_tab(1, Instant::now());
            t.titled("done");
            t.b.close();
            let expected = (!hidden).then_some(url);
            assert_eq!(server.join().unwrap(), [("/go".into(), expected.clone()), ("/end".into(), expected)], "{processes} {features}");
        }
    }
}
