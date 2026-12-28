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
use lean_shell::session::Key;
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

/// The page of a button opens below it with the size of its contents, has the keyboard, is read
/// out, and goes with Escape and with a click elsewhere. The page beside the tabs stays.
fn pages_in_no_tab(page_processes: bool) {
    let manifest = r#"{ "manifest_version": 3, "name": "Panes", "version": "1.0", "permissions": ["sidePanel"],
        "action": { "default_popup": "pop.html", "default_title": "Open Panes" }, "side_panel": { "default_path": "side.html" } }"#;
    let pop = "<!doctype html><title>pop</title><style>body { margin: 0; width: 300px } input, button { display: block; box-sizing: border-box; height: 60px }</style><input aria-label=Word autofocus><button id=o>Beside</button><script src=pop.js></script>";
    let script = "document.querySelector('input').addEventListener('input', (e) => { document.title = 'has ' + e.target.value; });
        document.querySelector('#o').addEventListener('click', () => chrome.windows.getCurrent().then((w) => chrome.sidePanel.open({ windowId: w.id })));";
    let all = [("manifest.json", manifest), ("pop.html", pop), ("pop.js", script), ("side.html", "<!doctype html><title>side</title><p>beside the page</p>")];
    let (mut t, dir) = bench("panes", page_processes, &all);
    let url = serve();
    t.go("about:settings", "Settings");
    t.press("Choose a folder");
    t.press("Allow, and turn on");
    t.until("that it is on", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_some()));
    t.go(&url, "paper");
    let tabs = t.b.tab_count().0;
    t.press("Open Panes");
    t.until("the popup", |b| b.panes().first().is_some_and(|p| p.1.width == 300.0 && p.1.height == 120.0));
    assert!(t.b.panes()[0].0.ends_with("/pop.html") && t.b.tab_count().0 == tabs);
    t.until("its name", |b| b.reading().is_some_and(|r| r.find("Dialog", "Panes").is_some() && r.find("TextField", "Word").is_some()));
    let field = t.b.reading().and_then(|r| r.find("TextField", "Word")).map(|f| f.0).unwrap();
    t.b.reader_wants(field, Touch::Focus, Instant::now());
    t.until("the keyboard", |b| b.takes_text());
    t.b.key(&Key::Text("a".into()), Default::default(), Instant::now());
    t.until("the letter", |b| b.panes().first().is_some_and(|p| p.2 == "has a"));
    assert!(t.b.key(&Key::Escape, Default::default(), Instant::now()));
    assert!(t.b.panes().is_empty());
    // The last reading can still contain the first popup's button until the next update.
    t.until("the popup to leave the reading", |b| {
        b.reading().is_some_and(|r| {
            r.find("Dialog", "Panes").is_none() && r.find("Button", "Beside").is_none()
        })
    });

    t.press("Open Panes");
    t.press("Beside");
    t.until("the page beside", |b| b.panes().iter().any(|p| p.2 == "side"));
    // A click in the page closes the popup, and the page has less room than before.
    t.b.pointer_moved(20.0, 400.0);
    t.b.pointer_pressed(Default::default(), Instant::now());
    t.b.pointer_released(false, Instant::now());
    assert_eq!(t.b.panes().iter().map(|p| p.2.clone()).collect::<Vec<_>>(), ["side"]);
    assert_eq!(t.b.page_area().w, SIZE.0 as i32 - 360);
    t.press("Close Panes");
    t.until("all the room", |b| b.panes().is_empty() && b.page_area().w == SIZE.0 as i32);
    drop(t);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn extensions_have_pages_in_no_tab() {
    pages_in_no_tab(false);
}

#[test]
fn extensions_have_pages_in_no_tab_in_processes() {
    pages_in_no_tab(true);
}

fn read_a_page(page_processes: bool) {
    let all = [("manifest.json", MANIFEST), ("reader.js", READER), ("back.js", BACK), ("reader.css", "article { color: rgb(1, 2, 3) }")];
    let (mut t, dir) = bench("extensions", page_processes, &all);
    let url = serve();
    let open_paper = |t: &mut Bench| {
        t.go(&url, "paper");
        t.until("paper in the reading", |b| {
            b.reading()
                .is_some_and(|r| r.find("Page", "paper").is_some())
        });
    };

    t.go("about:settings", "Settings");
    t.press("Choose a folder");
    t.until("the question", |b| b.reading().is_some_and(|r| r.find("Button", "Allow, and turn on").is_some()));
    // Not allowed yet.
    open_paper(&mut t);
    assert!(t.b.reading().is_some_and(|r| r.find("Button", "Read").is_none()));

    t.go("about:settings", "Settings");
    t.press("Allow, and turn on");
    t.until("that it is on", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_some()));
    for count in ["4", "8"] {
        open_paper(&mut t);
        t.press("Read");
        let title = format!("read {count} rgb(1, 2, 3)");
        // The reading can lag behind the title. Wait for replaceChildren to remove
        // this button from the reading before looking for it on the next visit.
        t.until(&title, |b| {
            b.title() == title
                && b.reading().is_some_and(|r| {
                    r.find("Page", &title).is_some() && r.find("Button", "Read").is_none()
                })
        });
    }

    t.go("about:settings", "Settings");
    t.press("Remove");
    t.until("that it is gone", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_none()));
    open_paper(&mut t);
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

/// Answers at /done, and elsewhere only one who says that he is u with the password p.
fn serve_to_u() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut asked = [0u8; 8192];
            let n = stream.read(&mut asked).unwrap_or(0);
            let asked = String::from_utf8_lossy(&asked[..n]).to_ascii_lowercase();
            let (status, title) = if asked.starts_with("get /done") { ("201 X", "done") } else if asked.contains("authorization: basic dtpw") { ("200 OK", "in") } else { ("401 X", "out") };
            let page = format!("<!doctype html><title>{title}</title><p>{title}</p>");
            let _ = write!(stream, "HTTP/1.1 {status}\r\nwww-authenticate: Basic realm=\"r\"\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{page}", page.len());
        }
    });
    at
}

/// The extension knows the password of a server, sees what came of the request, says so in a
/// notification, and is told which button of that was clicked.
fn signs_in(page_processes: bool) {
    let manifest = r#"{ "manifest_version": 3, "name": "Keeper", "version": "1.0", "permissions": ["tabs", "webRequest", "webRequestAuthProvider", "notifications"],
        "host_permissions": ["http://127.0.0.1/*"], "background": { "service_worker": "back.js" } }"#;
    let back = "let from; const all = { urls: ['<all_urls>'] };
        chrome.webRequest.onAuthRequired.addListener((d, done) => { setTimeout(() => done(d.realm === 'r' && !d.isProxy ? { authCredentials: { username: 'u', password: 'p' } } : {}), 20); }, all, ['asyncBlocking']);
        chrome.webRequest.onCompleted.addListener((d) => {
            if (d.type !== 'main_frame' || d.url.endsWith('/done')) return;
            from = d.url;
            chrome.notifications.create('n', { type: 'basic', iconUrl: 'i.png', title: 'Came ' + d.statusCode, message: 'in tab ' + (d.tabId > 0), buttons: [{ title: 'Go on' }], requireInteraction: true });
        }, all);
        chrome.notifications.onButtonClicked.addListener((id, i) => { if (id === 'n' && i === 0) chrome.tabs.create({ url: from + 'done' }); });";
    let (mut t, dir) = bench("signs", page_processes, &[("manifest.json", manifest), ("back.js", back)]);
    let url = serve_to_u();
    t.go("about:settings", "Settings");
    t.press("Choose a folder");
    t.press("Allow, and turn on");
    t.until("that it is on", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_some()));
    // Its background has to listen first.
    let start = Instant::now();
    t.until("a while", |_| start.elapsed() > Duration::from_secs(1));
    t.go(&url, "in");
    t.until("the notification", |b| b.notices() == ["Keeper: Came 200: in tab true"]);
    t.until("its button", |b| b.reading().is_some_and(|r| r.find("Alert", "Came 200").is_some() && r.find("Button", "Go on").is_some()));
    // One that has just come up does not take a click, and the page does not get it.
    let start = Instant::now();
    t.until("a moment", |_| start.elapsed() > Duration::from_millis(600));
    let (x, y) = t.b.notice_place("Go on").unwrap();
    t.b.pointer_moved(x, y);
    t.b.pointer_pressed(Default::default(), Instant::now());
    t.b.pointer_released(false, Instant::now());
    assert!(t.b.notices().is_empty());
    t.until("the tab", |b| b.title() == "done");
    drop(t);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_extension_signs_in_and_hears_of_its_notification() {
    signs_in(false);
}

#[test]
fn an_extension_signs_in_and_hears_of_its_notification_in_processes() {
    signs_in(true);
}

#[test]
fn clicking_allow_keeps_the_requesting_popup_alive_for_its_reply() {
    let manifest = r#"{"manifest_version":3,"name":"Rights","version":"1","optional_permissions":["tabs"],
        "action":{"default_popup":"pop.html","default_title":"Open Rights"}}"#;
    let pop = "<!doctype html><title>ask</title><style>body{margin:0}button{width:200px;height:80px}</style><button>Ask</button><script src=pop.js></script>";
    let script = "document.querySelector('button').onclick = async () => { document.title = String(await chrome.permissions.request({permissions:['tabs']})); };";
    let (mut t, dir) = bench("popup-rights", false, &[("manifest.json", manifest), ("pop.html", pop), ("pop.js", script)]);
    t.go("about:settings", "Settings");
    t.press("Choose a folder");
    t.press("Allow, and turn on");
    t.until("extension enabled", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_some()));
    t.go(&serve(), "paper");
    t.press("Open Rights");
    t.until("popup", |b| b.panes().first().is_some_and(|p| p.2 == "ask" && p.1.height >= 80.0));
    let rect = t.b.panes()[0].1;
    t.b.pointer_moved(rect.x + 40.0, rect.y + 40.0);
    t.b.pointer_pressed(Default::default(), Instant::now());
    t.b.pointer_released(false, Instant::now());
    t.until("permission question", |b| b.permission_question().is_some());
    let (x, y) = t.b.question_place("Allow").unwrap();
    let now = Instant::now();
    t.b.update(now);
    let settled = now + Duration::from_secs(1);
    t.b.pointer_moved(x, y);
    t.b.pointer_pressed(Default::default(), settled);
    t.b.pointer_released(false, settled);
    t.until("popup received the grant", |b| b.panes().first().is_some_and(|p| p.2 == "true"));
    drop(t);
    let _ = std::fs::remove_dir_all(dir);
}
