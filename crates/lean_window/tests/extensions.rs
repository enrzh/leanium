//! An extension from a folder in the window, with one process and with processes for pages: it is added in
//! the settings, does nothing until it is allowed, and then its script changes the page, speaks to
//! its background and keeps a number there.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_ipc::access::Touch;
use lean_net::{Profile, ProfileOptions};
use lean_window::{Browser, FolderChooser, Options};

const SIZE: (u32, u32) = (900, 600);
const PAGE: &str = "<!doctype html><title>paper</title><nav>all the rest</nav><article><h1>Head</h1><p>four words of text</p></article><script>window.chrome = null</script>";
const MANIFEST: &str = r#"{ "manifest_version": 3, "name": "Small Reader", "version": "1.0", "permissions": ["storage"],
    "background": { "service_worker": "back.js" },
    "content_scripts": [{ "matches": ["http://127.0.0.1/*"], "js": ["reader.js"], "css": ["reader.css"] }] }"#;
const READER: &str = "const b = document.createElement('button'); b.textContent = 'Read'; document.body.append(b);
    b.addEventListener('click', async () => {
        const article = document.querySelector('article');
        const { count } = await chrome.runtime.sendMessage({ words: article.textContent.split(' ').length });
        document.body.replaceChildren(article); document.title = 'read ' + count + ' ' + getComputedStyle(article).color; });";
const BACK: &str = "chrome.runtime.onMessage.addListener((m, sender, answer) => {
    chrome.storage.local.get('count').then(async ({ count = 0 }) => { await chrome.storage.local.set({ count: count + m.words }); answer({ count: count + m.words }); });
    return true; });";

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.read(&mut [0u8; 8192]);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{PAGE}", PAGE.len());
        }
    });
    at
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
}

impl Bench {
    fn until(&mut self, what: &str, done: impl Fn(&Browser) -> bool) {
        let start = Instant::now();
        while !done(&self.b) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}", self.b.title());
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.b.update(Instant::now());
            if self.b.needs_frame() {
                self.b.draw(&mut self.pixels, Instant::now());
            }
        }
    }

    fn press(&mut self, button: &str) {
        let id = |b: &Browser| b.reading().and_then(|r| r.find("Button", button)).map(|(id, _)| id);
        self.until(button, |b| id(b).is_some());
        let id = id(&self.b).unwrap();
        assert!(self.b.reader_wants(id, Touch::Press, Instant::now()));
    }

    fn go(&mut self, url: &str, title: &str) {
        self.b.navigate(url, Instant::now());
        self.until(title, |b| b.title() == title && b.complete() && !b.loading());
    }
}

fn files(dir: &Path, all: &[(&str, &str)]) -> PathBuf {
    let folder = dir.join("reader");
    std::fs::create_dir_all(&folder).unwrap();
    for (name, text) in all {
        std::fs::write(folder.join(name), text).unwrap();
    }
    folder
}

/// A window with a profile of its own, for an extension with these files.
fn bench(name: &str, page_processes: bool, all: &[(&str, &str)]) -> (Bench, PathBuf) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{page_processes}-{}", std::process::id()));
    let folder = files(&dir, all);
    let profile = Profile::open_with(&dir.join("profile"), ProfileOptions::default()).unwrap();
    let (tx, wake) = channel();
    let waker = Arc::new(move || {
        let _ = tx.send(());
    });
    let options = Options {
        system_pressure: false,
        profile: Some(profile),
        folders: Some(FolderChooser(Arc::new(move |_| Some(folder.clone())))),
        page_processes,
        page_processes_given: true,
        page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()),
        ..Options::default()
    };
    let mut t = Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake };
    t.b.read_aloud(true);
    (t, dir)
}

/// The extension puts a page of its own into the page of the site, which speaks to the background,
/// and that to the page around it. A file that it does not lend is not shown.
fn a_bar_in_a_page(page_processes: bool) {
    let manifest = r#"{ "manifest_version": 3, "name": "Bar", "version": "1.0", "permissions": ["tabs"], "background": { "service_worker": "back.js" },
        "content_scripts": [{ "matches": ["http://127.0.0.1/*"], "js": ["bar.js"] }],
        "web_accessible_resources": [{ "resources": ["bar.html"], "matches": ["<all_urls>"] }] }"#;
    let script = "const seen = []; chrome.runtime.onMessage.addListener((m) => { seen.push(m); document.title = seen.join(); });
        for (const name of ['kept.html', 'bar.html']) { const f = document.createElement('iframe'); f.src = chrome.runtime.getURL(name); document.body.append(f); }";
    let back = "chrome.runtime.onMessage.addListener((m, sender) => { chrome.tabs.sendMessage(sender.tab.id, m + ' ' + (sender.frameId > 0), { frameId: 0 }); });";
    let all = [("manifest.json", manifest), ("bar.js", script), ("back.js", back), ("bar.html", "<script src=in.js></script>"), ("kept.html", "<script src=in.js></script>"),
        ("in.js", "chrome.runtime.sendMessage(location.pathname);")];
    let (mut t, dir) = bench("bar", page_processes, &all);
    let url = serve();
    t.go("about:settings", "Settings");
    t.press("Choose a folder");
    t.press("Allow, and turn on");
    t.until("that it is on", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_some()));
    t.b.navigate(&url, Instant::now());
    t.until("the bar", |b| b.title().contains("bar.html"));
    assert_eq!(t.b.title(), "/bar.html true");
    drop(t);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_extension_shows_its_page_in_another() {
    a_bar_in_a_page(false);
}

#[test]
fn an_extension_shows_its_page_in_another_in_processes() {
    a_bar_in_a_page(true);
}

fn read_a_page(page_processes: bool) {
    let all = [("manifest.json", MANIFEST), ("reader.js", READER), ("back.js", BACK), ("reader.css", "article { color: rgb(1, 2, 3) }")];
    let (mut t, dir) = bench("extensions", page_processes, &all);
    let url = serve();

    t.go("about:settings", "Settings");
    t.press("Choose a folder");
    t.until("the question", |b| b.reading().is_some_and(|r| r.find("Button", "Allow, and turn on").is_some()));
    // Not allowed yet.
    t.go(&url, "paper");
    assert!(t.b.reading().is_some_and(|r| r.find("Button", "Read").is_none()));

    t.go("about:settings", "Settings");
    t.press("Allow, and turn on");
    t.until("that it is on", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_some()));
    for count in ["4", "8"] {
        t.go(&url, "paper");
        t.press("Read");
        t.until(count, |b| b.title() == format!("read {count} rgb(1, 2, 3)"));
    }

    t.go("about:settings", "Settings");
    t.press("Remove");
    t.until("that it is gone", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_none()));
    t.go(&url, "paper");
    assert!(t.b.reading().is_some_and(|r| r.find("Button", "Read").is_none()));
    drop(t);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_extension_reads_a_page() {
    read_a_page(false);
}

#[test]
fn an_extension_reads_a_page_in_a_process() {
    read_a_page(true);
}
