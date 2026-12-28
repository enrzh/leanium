//! What pages keep, and say to each other, if they have processes of their own (`--page-processes`): it is with
//! the browser, so it is there for the next page, for other tabs and for the network. The
//! page is at `127.0.0.1`, frames of another site at `localhost`.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_shell::open_profile;
use lean_window::{Browser, Options};

/// Cookies that the server was sent, by path.
type Sent = Arc<Mutex<Vec<(String, String)>>>;

/// Path, more headers and body. `NEAR` and `FAR` are the server by its two names.
type Pages = &'static [(&'static str, &'static str, &'static str)];

fn serve(pages: Pages, sent: Sent) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let near = format!("http://127.0.0.1:{port}");
    let at = near.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (near, sent) = (near.clone(), sent.clone());
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let path = lines.next().unwrap_or_default().split(' ').nth(1).unwrap_or_default().to_owned();
                let head: Vec<String> = lines.take_while(|l| !l.is_empty()).collect();
                let cookie = head.iter().find_map(|l| l.split_once(": ").filter(|h| h.0.eq_ignore_ascii_case("cookie")));
                sent.lock().unwrap().push((path.clone(), cookie.map_or(String::new(), |c| c.1.to_owned())));
                let (status, more, body) = pages.iter().find(|p| p.0 == path).map_or(("404 X", "", ""), |p| ("200 OK", p.1, p.2));
                let body = body.replace("TOOLS", TOOLS).replace("NEAR", &near).replace("FAR", &format!("http://localhost:{port}"));
                let body = format!("<!doctype html>{body}");
                let head = format!("HTTP/1.1 {status}\r\nconnection: close\r\ncontent-type: text/html; charset=utf-8\r\n{more}");
                let _ = write!(stream, "{head}content-length: {}\r\n\r\n{body}", body.len());
            });
        }
    });
    at
}

struct Bench {
    b: Browser,
    wake: Receiver<()>,
    at: String,
    sent: Sent,
}

impl Bench {
    /// Opens the first page.
    fn open(pages: Pages, options: Options) -> Bench {
        Self::mode(pages, options, true)
    }

    fn mode(pages: Pages, options: Options, page_processes: bool) -> Bench {
        let sent = Sent::default();
        let at = serve(pages, sent.clone());
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let options = Options { page_processes, page_processes_given: true, page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()), ..options };
        let mut t = Bench { b: Browser::new(options, (400, 300), 1.0, waker), wake, at, sent };
        t.go(pages[0].0);
        t
    }

    fn go(&mut self, path: &str) {
        self.b.navigate(&format!("{}{path}", self.at), Instant::now());
        self.step();
        self.until(path, |t| t.b.complete() && t.b.settled());
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut vec![0; 400 * 300], Instant::now());
        }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Bench) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}", self.b.title());
            self.step();
        }
    }

    fn titled(&mut self, title: &str) {
        self.until(title, |t| t.b.title() == title);
    }

    /// Has the page run something.
    fn eval(&mut self, js: &str) -> String {
        self.b.eval(js);
        let start = Instant::now();
        loop {
            if let Some(r) = self.b.take_evaluated() {
                return r.unwrap_or_else(|e| panic!("{js}: {e}"));
            }
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {js}");
            self.step();
        }
    }

    /// What the server was sent with the last request for a path.
    fn cookies_of(&self, path: &str) -> Option<String> {
        self.sent.lock().unwrap().iter().rev().find(|s| s.0 == path).map(|s| s.1.clone())
    }
}

const COOKIES: Pages = &[
    ("/", "set-cookie: open=1\r\nset-cookie: secret=1; HttpOnly\r\n", "<title>first</title><script>0</script>"),
    ("/next", "set-cookie: later=1\r\n", "<title>next</title><script>document.title = document.cookie</script>"),
    ("/gone", "set-cookie: later=; max-age=0\r\n", ""),
];

#[test]
fn cookies_of_script_are_those_of_the_browser() {
    let mut t = Bench::open(COOKIES, Options::default());
    assert_eq!(t.eval("document.cookie"), "open=1");
    // It is seen at once, and what is refused is not.
    assert_eq!(t.eval("document.cookie = 'mine=2'; document.cookie = 'secret=2'; document.cookie"), "open=1; mine=2");
    // The answer to a request brings one.
    t.eval("fetch('/next').then(() => document.title = document.cookie); 0");
    t.titled("open=1; mine=2; later=1");
    assert_eq!(t.cookies_of("/next").as_deref(), Some("open=1; secret=1; mine=2"));
    t.go("/next");
    t.titled("open=1; mine=2; later=1");
    assert_eq!(t.eval("document.cookie = 'mine=; max-age=0'; document.cookie"), "open=1; later=1");
    // Answers set and delete one in turn, and script sees it each time, whatever it has read before.
    t.eval("(async () => {
        const wrong = [];
        for (let i = 0; i < 50; i++) for (const [path, seen] of [['/gone', 'open=1'], ['/next', 'open=1; later=1']]) {
            const read = setInterval(() => document.cookie);
            await fetch(path, { cache: 'no-store' });
            clearInterval(read);
            if (document.cookie !== seen) wrong.push(path + i + ' ' + document.cookie);
        }
        document.title = 'wrong ' + wrong.length + ' ' + wrong.slice(0, 3);
    })(); 0");
    t.titled("wrong 0");
}

const LEAVES: Pages = &[
    ("/", "", "<title>first</title><script>0</script>"),
    ("/there", "", "<script>
        const all = (s) => Object.keys(s).length + ' ' + (s.getItem('499') ?? '').length;
        document.title = [all(localStorage), all(sessionStorage), document.cookie].join()</script>"),
];

/// A thousand changes of two megabytes and a cookie, and gone with the next statement.
#[test]
fn a_page_that_writes_and_leaves_loses_nothing() {
    let mut t = Bench::open(LEAVES, Options::default());
    t.b.eval("for (const s of [localStorage, sessionStorage]) for (let i = 0; i < 500; i++) s.setItem(i, 'x'.repeat(2000));
        document.cookie = 'last=1'; location = '/there'");
    t.titled("500 2000,500 2000,last=1");
    assert_eq!(t.cookies_of("/there").as_deref(), Some("last=1"));
}

const TABS: Pages = &[
    ("/", "", "<title>-</title><script>
        const heard = [];
        onstorage = (e) => { heard.push([e.key, e.oldValue, e.newValue, new URL(e.url).pathname, e.storageArea === localStorage].join()); document.title = heard.join('; ') }</script>"),
    ("/two", "", "<title>two</title><script>0</script>"),
];

#[test]
fn another_tab_hears_of_storage_and_has_a_session_of_its_own() {
    let mut t = Bench::open(TABS, Options::default());
    t.eval("sessionStorage.tab = 'one'; localStorage.a = '1'; 0");
    let two = format!("{}/two", t.at);
    t.b.open_tab(&two, false, Instant::now());
    t.titled("two");
    t.until("the tab", |t| t.b.complete() && t.b.settled());
    assert_eq!(t.eval("[localStorage.a, sessionStorage.tab].join()"), "1,");
    t.eval("localStorage.a = '2'; localStorage.removeItem('a'); sessionStorage.tab = 'two'; 0");
    t.b.select_tab(0, Instant::now());
    t.titled("a,1,2,/two,true; a,2,,/two,true");
    assert_eq!(t.eval("[localStorage.length, sessionStorage.tab].join()"), "0,one");
}

const CHANNELS: Pages = &[
    ("/", "", "<title>-</title><script>
        const heard = [];
        const channel = new BroadcastChannel('news');
        channel.onmessage = (e) => { heard.push(e.data.text ?? e.data.length); document.title = heard.join(); };
        new BroadcastChannel('else').onmessage = () => document.title = 'wrong';
        const text = 'const c = new BroadcastChannel(\"news\"); c.onmessage = (e) => { if (e.data.text === \"ask\") c.postMessage({ text: \"worker\" }); }; postMessage(0)';
        const ready = new Promise((ok) => { new Worker(URL.createObjectURL(new Blob([text]))).onmessage = ok; });</script>"),
    ("/two", "", "<title>two</title><script>onmessage = (e) => document.title = e.data</script><iframe src='FAR/in'></iframe>
        <iframe sandbox='allow-scripts' srcdoc='<script>try { new BroadcastChannel(\"news\").postMessage({ text: \"boxed\" }) } catch {}</script>'></iframe>"),
    ("/in", "", "<script>
        const channel = new BroadcastChannel('news');
        channel.onmessage = () => top.postMessage('wrong', '*');
        channel.postMessage({ text: 'far' }); top.postMessage('sent', '*')</script>"),
];

/// Tabs and workers of one origin, but no frame of another site, and none in a sandbox.
#[test]
fn channels_reach_all_tabs_of_an_origin() {
    let mut t = Bench::open(CHANNELS, Options::default());
    t.eval("ready.then(() => document.title = 'ready'); 0");
    t.titled("ready");
    let two = format!("{}/two", t.at);
    t.b.open_tab(&two, false, Instant::now());
    t.titled("sent");
    t.until("the tab", |t| t.b.complete() && t.b.settled());
    t.eval("const c = new BroadcastChannel('news'); c.onmessage = (e) => document.title = 'back ' + e.data.text; c.postMessage({ text: 'ask' }); c.postMessage('x'.repeat(300000)); 0");
    t.titled("back worker");
    t.b.select_tab(0, Instant::now());
    t.until("all of it", |t| t.b.title().split(',').count() == 3);
    let title = t.b.title().to_owned();
    // The worker says its word while the long one is on its way or after it.
    assert!(["ask,300000,worker", "ask,worker,300000"].contains(&title.as_str()), "{title}");
}

const LOCKS: Pages = &[
    ("/", "", "<title>-</title><script>navigator.locks.request('x', () => new Promise((ok) => { document.title = 'held'; globalThis.free = ok; }))</script>"),
    ("/two", "", "<title>two</title><script>onmessage = (e) => document.title += ' ' + e.data;
        navigator.locks.request('x', { ifAvailable: true }, (lock) => document.title += ' ' + lock);</script><iframe src='FAR/in'></iframe>"),
    ("/in", "", "<script>navigator.locks.request('x', { ifAvailable: true }, (lock) => top.postMessage(lock.name, '*'))</script>"),
];

/// Tabs of one origin share locks, no matter in which processes, and a frame of another
/// site has its own. A tab that is closed has none.
#[test]
fn locks_are_shared_by_all_tabs_of_an_origin() {
    let mut t = Bench::open(LOCKS, Options::default());
    t.titled("held");
    let two = format!("{}/two", t.at);
    t.b.open_tab(&two, false, Instant::now());
    t.until("both answers", |t| t.b.title().split(' ').count() == 3);
    let title = t.b.title().to_owned();
    assert!(["two null x", "two x null"].contains(&title.as_str()), "{title}");
    t.eval("navigator.locks.request('x', () => { document.title = 'mine'; }); 0");
    t.b.close_tab(0, Instant::now());
    t.titled("mine");
}

const FRAMED: Pages = &[
    ("/", "set-cookie: top=1\r\n", "<title>-</title><script>localStorage.who = 'page'; onmessage = (e) => document.title = e.data</script><iframe src='FAR/in'></iframe>"),
    ("/in", "", "<script>
        const before = [localStorage.who, document.cookie].join();
        localStorage.who = sessionStorage.who = 'frame';
        addEventListener('message', () => top.postMessage([before, localStorage.who, sessionStorage.who].join(), '*'));
        top.postMessage(before, '*')</script>"),
    ("/far", "", "<title>far</title><script>0</script>"),
];

#[test]
fn a_far_frame_has_storage_of_its_own() {
    for separate in [false, true] {
        check_frame_storage(separate);
    }
}

fn check_frame_storage(separate: bool) {
    let mut t = Bench::mode(FRAMED, Options::default(), separate);
    t.titled(",");
    t.eval("frames[0].postMessage('', '*'); 0");
    t.titled(",,frame,frame");
    assert_eq!(t.eval("localStorage.who"), "page");
    // It is there for the next one in the same page.
    t.go("/");
    t.titled("frame,");
    // As a page, the site of the frame has other storage.
    let far = t.at.replace("127.0.0.1", "localhost") + "/far";
    t.b.navigate(&far, Instant::now());
    t.titled("far");
    assert_eq!(t.eval("String(localStorage.who)"), "undefined");
}

#[test]
fn storage_is_a_file_of_the_profile() {
    let dir = std::env::temp_dir().join(format!("lean_window-page-storage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let profile = open_profile(&dir, Some([3; 32])).unwrap();
    let mut t = Bench::open(TABS, Options { profile: Some(profile), ..Options::default() });
    t.eval("localStorage.kept = 'yes'; 0");
    t.go("/two");
    assert_eq!(t.eval("localStorage.kept"), "yes");
    assert!(dir.join("databases").is_dir());
    drop(t);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the pages below do with databases.
const TOOLS: &str = "<script>
    const ask = (r) => new Promise((ok, no) => { r.onsuccess = () => ok(r.result); r.onerror = () => no(r.error); });
    const open = (version) => {
        const r = indexedDB.open('d', version);
        r.onupgradeneeded = () => r.result.objectStoreNames.contains('s') || r.result.createObjectStore('s');
        return ask(r);
    };
    const put = (db, key, value) => new Promise((ok, no) => {
        const tx = db.transaction('s', 'readwrite');
        tx.objectStore('s').put(value, key);
        tx.oncomplete = () => ok('put');
        tx.onabort = () => no(tx.error);
    });
    const get = (db, key) => ask(db.transaction('s').objectStore('s').get(key));
    const show = (f) => f().then((v) => document.title = v, (e) => document.title = e.name + ': ' + e.message);</script>";

const BASES: Pages = &[
    ("/", "", "<title>-</title>TOOLS"),
    ("/two", "", "<title>two</title>TOOLS"),
    ("/frame", "", "<title>-</title>TOOLS<script>onmessage = (e) => document.title = e.data</script><iframe src='FAR/in'></iframe>"),
    ("/in", "", "TOOLS<script>open().then(async (db) => {
        const before = String(await get(db, 'who'));
        await put(db, 'who', 'frame');
        top.postMessage('frame ' + before + ' ' + await get(db, 'who'), '*');
    }, (e) => top.postMessage(e.name, '*'))</script>"),
    ("/worker", "", "<title>-</title>TOOLS<script>
        const text = 'indexedDB.open(\"d\").onsuccess = (e) => { const r = e.target.result.transaction(\"s\").objectStore(\"s\").get(\"k\"); r.onsuccess = () => postMessage(\"worker \" + r.result); }';
        new Worker(URL.createObjectURL(new Blob([text]))).onmessage = (e) => document.title = e.data</script>"),
];

#[test]
fn databases_are_there_for_the_next_page_and_for_workers() {
    let mut t = Bench::open(BASES, Options::default());
    t.eval("show(async () => put(await open(1), 'k', 'v'.repeat(300000))); 0");
    t.titled("put");
    t.go("/two");
    t.eval("show(async () => { const db = await open(); return (await get(db, 'k')).length + ' ' + await put(db, 'k', 'short'); }); 0");
    t.titled("300000 put");
    t.go("/worker");
    t.titled("worker short");
}

#[test]
fn another_tab_is_asked_to_close_its_database() {
    let mut t = Bench::open(BASES, Options::default());
    t.eval("show(async () => { const db = await open(1); db.onversionchange = (e) => { document.title = 'closed for ' + e.newVersion; db.close(); }; return 'open'; }); 0");
    t.titled("open");
    let two = format!("{}/two", t.at);
    t.b.open_tab(&two, false, Instant::now());
    t.titled("two");
    t.until("the tab", |t| t.b.complete() && t.b.settled());
    t.eval("show(async () => 'version ' + (await open(2)).version); 0");
    t.titled("version 2");
    t.b.select_tab(0, Instant::now());
    t.titled("closed for 2");
}

#[test]
fn a_far_frame_has_databases_of_its_own() {
    let mut t = Bench::open(BASES, Options::default());
    t.eval("show(async () => put(await open(1), 'who', 'page')); 0");
    t.titled("put");
    t.go("/frame");
    t.titled("frame undefined frame");
    t.go("/frame");
    t.titled("frame frame frame");
    // Neither that of the page nor that of the same site in a tab.
    t.eval("show(async () => get(await open(), 'who')); 0");
    t.titled("page");
    let far = t.at.replace("127.0.0.1", "localhost") + "/two";
    t.b.navigate(&far, Instant::now());
    t.titled("two");
    t.until("the page", |t| t.b.complete() && t.b.settled());
    t.eval("show(async () => String(await get(await open(), 'who'))); 0");
    t.titled("undefined");
}
