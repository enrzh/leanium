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
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?} {:?}", self.b.title(), self.b.window_title());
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

// ----- an extension as a whole -----

/// What a small extension of today has: a script in pages, a worker, a popup, storage and messages.
const WHOLE: [(&str, &str); 5] = [
    ("manifest.json", r#"{ "manifest_version": 3, "name": "Visits", "version": "1.0.1", "description": "Counts visits", "permissions": ["storage"],
        "icons": { "48": "icon.svg" }, "background": { "service_worker": "worker.js" },
        "action": { "default_popup": "popup.html", "default_title": "Show visits" },
        "content_scripts": [{ "matches": ["http://127.0.0.1/*"], "js": ["content.js"] }] }"#),
    ("icon.svg", "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 8 8'><path d='M0 0h8v8H0z'/></svg>"),
    ("content.js", "chrome.runtime.sendMessage({ ask: 'visit' }).then(({ visits, from }) => { document.title = `visit ${visits} ${from === location.href}`; });"),
    ("worker.js", "chrome.runtime.onInstalled.addListener(async ({ reason }) => {
            const { installed = [] } = await chrome.storage.local.get('installed');
            await chrome.storage.local.set({ installed: [...installed, reason] });
        });
        chrome.runtime.onMessage.addListener((m, sender, answer) => {
            (async () => {
                if (m.ask === 'state') return answer(await chrome.storage.local.get(null));
                const { visits = 0 } = await chrome.storage.local.get('visits');
                await chrome.storage.local.set({ visits: visits + 1 });
                answer({ visits: visits + 1, from: sender.url });
            })();
            return true;
        });"),
    ("popup.html", "<!doctype html><title>popup</title><style>body { margin: 0; width: 200px; height: 80px }</style><p>Visits</p><script src=popup.js></script>"),
];
/// It asks the storage itself, and the worker.
const POPUP: (&str, &str) = ("popup.js", "(async () => {
        const { visits } = await chrome.storage.local.get('visits');
        const state = await chrome.runtime.sendMessage({ ask: 'state' });
        document.title = ['popup', visits, state.visits, state.installed].join(' ');
    })();");

fn whole() -> Vec<(&'static str, &'static str)> {
    WHOLE.into_iter().chain([POPUP]).collect()
}

/// A window with the profile in `dir`, which was there before or not.
fn window_in(dir: &Path, page_processes: bool, change: impl FnOnce(&mut Options)) -> Bench {
    let profile = Profile::open_with(&dir.join("profile"), ProfileOptions::default()).unwrap();
    // Otherwise nothing would be kept, and nothing shown by what comes back.
    assert_eq!(profile.mode(), lean_net::ProfileMode::ReadWrite);
    let (tx, wake) = channel();
    let waker = Arc::new(move || {
        let _ = tx.send(());
    });
    let mut options = Options {
        system_pressure: false,
        profile: Some(profile),
        page_processes,
        page_processes_given: true,
        page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()),
        ..Options::default()
    };
    change(&mut options);
    let mut t = Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake };
    t.b.read_aloud(true);
    t
}

fn own_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

impl Bench {
    fn has_button(&self, name: &str) -> bool {
        self.b.reading().is_some_and(|r| r.find("Button", name).is_some())
    }

    /// Opens the page of the button, waits for what it says, and closes it.
    fn popup_says(&mut self, title: &str) {
        self.press("Show visits");
        self.until(title, |b| b.panes().first().is_some_and(|p| p.2 == title));
        assert!(self.b.key(&Key::Escape, Default::default(), Instant::now()));
    }
}

/// Loads it, allows it, uses each part, and does so again after the browser was closed.
fn works_as_a_whole(page_processes: bool) {
    let dir = own_dir(&format!("whole-{page_processes}"));
    let folder = files(&dir, &whole());
    let url = serve();
    {
        let mut t = window_in(&dir, page_processes, |o| o.folders = Some(FolderChooser(Arc::new(move |_| Some(folder.clone())))));
        t.go("about:settings", "Settings");
        t.press("Choose a folder");
        t.press("Allow, and turn on");
        t.until("that it is on", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_some()));
        for visit in 1..=2 {
            t.b.navigate(&url, Instant::now());
            t.until("the visit", |b| b.title() == format!("visit {visit} true"));
        }
        t.popup_says("popup 2 2 install");
    }
    let mut t = window_in(&dir, page_processes, |_| {});
    t.go("about:settings", "Settings");
    t.until("that it is still on", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_some()));
    assert!(!t.has_button("Allow, and turn on"));
    t.b.navigate(&url, Instant::now());
    t.until("the next visit", |b| b.title() == "visit 3 true");
    // It was installed once only.
    t.popup_says("popup 3 3 install");
    drop(t);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_extension_works_as_a_whole_and_after_a_restart() {
    works_as_a_whole(false);
}

#[test]
fn an_extension_works_as_a_whole_and_after_a_restart_in_processes() {
    works_as_a_whole(true);
}

fn crc(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |c, b| (0..8).fold(c ^ u32::from(*b), |c, _| c >> 1 ^ (0xedb8_8320 & (c & 1).wrapping_neg())))
}

/// A `zip` of these files, as they are.
fn zip(files: &[(&str, &str)]) -> Vec<u8> {
    let (mut out, mut list) = (Vec::new(), Vec::new());
    for (name, text) in files {
        let size = (text.len() as u32).to_le_bytes();
        let common = [&[0u8; 8][..], &crc(text.as_bytes()).to_le_bytes(), &size, &size, &(name.len() as u16).to_le_bytes(), &[0, 0]].concat();
        list.extend([&b"PK\x01\x02\x14\x03\x14\0"[..], &common, &[0; 6], &(0o100_644u32 << 16).to_le_bytes(), &(out.len() as u32).to_le_bytes(), name.as_bytes()].concat());
        out.extend([&b"PK\x03\x04\x14\0"[..], &common, name.as_bytes(), text.as_bytes()].concat());
    }
    let (start, count) = (out.len() as u32, (files.len() as u16).to_le_bytes());
    let size = (list.len() as u32).to_le_bytes();
    out.extend(list);
    out.extend([&b"PK\x05\x06\0\0\0\0"[..], &count, &count, &size, &start.to_le_bytes(), &[0, 0]].concat());
    out
}

/// The same signed by somebody as a `crx`, and the name that this gives the extension.
fn crx(zip: &[u8]) -> (Vec<u8>, String) {
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING as KIND};
    let field = |number: u64, inside: &[u8]| {
        let mut out = Vec::new();
        for mut n in [number << 3 | 2, inside.len() as u64] {
            while n >= 0x80 {
                out.push(n as u8 | 0x80);
                n >>= 7;
            }
            out.push(n as u8);
        }
        out.extend(inside);
        out
    };
    let random = ring::rand::SystemRandom::new();
    let key = EcdsaKeyPair::generate_pkcs8(&KIND, &random).unwrap();
    let pair = EcdsaKeyPair::from_pkcs8(&KIND, key.as_ref(), &random).unwrap();
    let mut info = vec![0x30, 0x59, 0x30, 0x13, 6, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1, 6, 8, 0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7, 3, 0x42, 0];
    info.extend(pair.public_key().as_ref());
    let hash = ring::digest::digest(&ring::digest::SHA256, &info);
    let id = hash.as_ref()[..16].iter().flat_map(|b| [b >> 4, b & 15]).map(|n| char::from(b'a' + n)).collect();
    let signed = field(1, &hash.as_ref()[..16]);
    let message = [b"CRX3 SignedData\0", &(signed.len() as u32).to_le_bytes()[..], &signed, zip].concat();
    let mark = pair.sign(&random, &message).unwrap();
    let head = [field(3, &[field(1, &info), field(2, mark.as_ref())].concat()), field(10000, &signed)].concat();
    ([b"Cr24\x03\0\0\0", &(head.len() as u32).to_le_bytes()[..], &head, zip].concat(), id)
}

/// A store that has one package, whatever is asked for. It leads to another address first.
fn store(package: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}/get?%v&x=%s", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut asked = [0u8; 8192];
            let n = stream.read(&mut asked).unwrap_or(0);
            let asked = String::from_utf8_lossy(&asked[..n]).to_ascii_lowercase();
            assert!(!asked.contains("cookie:"));
            let (status, body) = if asked.starts_with("get /get?") { ("302 X\r\nlocation: /package", &[][..]) } else { ("200 OK\r\ncontent-type: application/x-chrome-extension", &package[..]) };
            let _ = write!(stream, "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(body);
        }
    });
    at
}

/// The user copies an address out of the store into the settings, reads what the extension may
/// do, and allows it. What is signed by somebody else is not taken.
#[test]
fn an_extension_comes_from_the_store() {
    let dir = own_dir("store");
    let (package, id) = crx(&zip(&whole()));
    let at = store(package);
    let mut t = window_in(&dir, false, |o| o.extension_store = Some(at));
    let ask_for = |t: &mut Bench, text: &str| {
        t.go("about:settings", "Settings");
        t.until("the field", |b| b.reading().is_some_and(|r| r.find("TextField", "Chrome Web Store address or extension ID").is_some()));
        let field = t.b.reading().and_then(|r| r.find("TextField", "Chrome Web Store address or extension ID")).map(|f| f.0).unwrap();
        t.b.reader_wants(field, Touch::Focus, Instant::now());
        t.until("the keyboard", |b| b.takes_text());
        t.b.composed(text, Instant::now());
        t.press("Get extension");
    };
    ask_for(&mut t, "https://example.test/some-extension");
    t.until("that it is none", |b| b.window_title().contains("no address of an extension"));
    ask_for(&mut t, "abcdefghijklmnopabcdefghijklmnop");
    t.until("that it is another", |b| b.window_title().contains("not signed as this extension"));
    let copies = || std::fs::read_dir(dir.join("profile/extensions")).map_or(0, |d| d.count());
    assert_eq!(copies(), 0, "nothing is left of it");

    ask_for(&mut t, &format!("https://chromewebstore.google.com/detail/visits/{id}?hl=de"));
    t.until("the question", |b| b.reading().is_some_and(|r| r.find("Button", "Allow, and turn on").is_some()));
    assert_eq!(copies(), 1);
    t.press("Allow, and turn on");
    t.until("that it is on", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_some()));
    t.b.navigate(&serve(), Instant::now());
    t.until("the visit", |b| b.title() == "visit 1 true");
    t.popup_says("popup 1 1 install");

    ask_for(&mut t, &id);
    t.until("that it is there", |b| b.window_title().contains("already installed"));
    t.press("Remove");
    t.until("that it is gone", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_none()));
    assert_eq!(copies(), 0);
    drop(t);
    let _ = std::fs::remove_dir_all(dir);
}

/// A file or a folder that is dropped on the settings is added, and nowhere else.
#[test]
fn extensions_are_dropped_on_the_settings() {
    let dir = own_dir("dropped");
    let folder = files(&dir, &whole());
    let file = dir.join("visits.zip");
    std::fs::write(&file, zip(&whole())).unwrap();
    let mut t = window_in(&dir, false, |_| {});
    let drop_it = |t: &mut Bench, path: &Path| t.b.files_dropped(&[path.to_owned()], (500.0, 400.0), Default::default(), Instant::now());
    t.go(&serve(), "paper");
    drop_it(&mut t, &file);
    for (path, name) in [(&file, "zip"), (&folder, "folder")] {
        t.go("about:settings", "Settings");
        t.until("the settings", |b| b.reading().is_some_and(|r| r.find("Button", "Choose a file").is_some()));
        assert!(!t.has_button("Allow, and turn on"), "{name}");
        drop_it(&mut t, path);
        t.press("Allow, and turn on");
        t.until("that it is on", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_some()));
        t.press("Remove");
        t.until("that it is gone", |b| b.reading().is_some_and(|r| r.find("Button", "Turn off").is_none()));
    }
    assert!(folder.join("manifest.json").exists(), "the folder of the user stays");
    drop(t);
    let _ = std::fs::remove_dir_all(dir);
}
