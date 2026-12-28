//! Service workers and caches of pages that have processes of their own
//! (`--page-processes`): the browser says who answers for whom, and the script of a worker
//! runs in a process like that of a page.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_window::{Browser, Options};

const WORKER: &str = "
    const news = new BroadcastChannel('news');
    news.onmessage = (e) => news.postMessage('worker heard ' + e.data);
    addEventListener('install', (e) => { skipWaiting(); e.waitUntil(caches.open('v1').then((c) => c.add('/kept'))) });
    addEventListener('activate', (e) => e.waitUntil(clients.claim()));
    let held;
    addEventListener('message', (e) => {
      if (!e.ports.length) return;
      // It answers through the port, and with one of its own.
      const own = new MessageChannel(), [port] = held = e.ports;
      own.port1.onmessage = (m) => own.port1.postMessage('own ' + m.data);
      port.onmessage = (m) => port.postMessage('back ' + m.data, m.data === 'more' ? [own.port2] : []);
    });
    addEventListener('message', (e) => e.ports.length || e.source.postMessage([e.data.text, new Uint8Array(e.data.buffer)[2], e.data.buffer.byteLength, e.source.url].join()));
    addEventListener('fetch', (e) => {
      const { pathname } = new URL(e.request.url);
      if (pathname === '/made') e.respondWith(e.request.text().then((t) => new Response('made of ' + t, { headers: { 'x-from': 'worker' } })));
      if (pathname === '/kept') e.respondWith(caches.match('/kept'));
      if (pathname === '/passed') e.respondWith(fetch('/kept'));
      if (pathname === '/large') e.respondWith(new Response(new Uint8Array(3e6).fill(7)));
      if (pathname === '/offline') e.respondWith(new Response('<title>made offline</title><script>document.title += \" \" + !!navigator.serviceWorker.controller</script>', { headers: { 'content-type': 'text/html' } }));
      if (pathname === '/end') while (true);
    });";

/// Path, type and body.
const PAGES: &[(&str, &str, &str)] = &[
    ("/", "text/html", "<title>first</title><script>0</script>"),
    ("/two", "text/html", "<title>two</title><script>0</script>"),
    ("/sw.js", "text/javascript", WORKER),
    ("/kept", "text/plain", "kept"),
    ("/framed", "text/html", "<title>framed</title><script>0</script><iframe src='/inner'></iframe>"),
    ("/inner", "text/html", "<script>fetch('/made', { method: 'POST', body: 'frame' }).then((r) => r.text()).then((t) => top.document.title = t)</script>"),
];

type Asked = Arc<Mutex<Vec<String>>>;

fn serve(asked: Asked) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let asked = asked.clone();
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let path = lines.next().unwrap_or_default().split(' ').nth(1).unwrap_or_default().to_owned();
                lines.take_while(|l| !l.is_empty()).for_each(drop);
                asked.lock().unwrap().push(path.clone());
                let (status, kind, body) = PAGES.iter().find(|p| p.0 == path).map_or(("404 X", "text/plain", "none"), |p| ("200 OK", p.1, p.2));
                let _ = write!(stream, "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
            });
        }
    });
    at
}

struct Bench {
    b: Browser,
    wake: Receiver<()>,
    at: String,
    asked: Asked,
}

impl Bench {
    /// Opens the first page.
    fn open(page_processes: bool) -> Bench {
        let asked = Asked::default();
        let at = serve(asked.clone());
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let options = Options { page_processes, page_processes_given: true, page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()), ..Options::default() };
        let mut t = Bench { b: Browser::new(options, (400, 300), 1.0, waker), wake, at, asked };
        t.go("/");
        t
    }

    /// The same with a worker that controls it.
    fn served() -> Bench {
        Self::registered(true)
    }

    fn registered(page_processes: bool) -> Bench {
        let mut t = Bench::open(page_processes);
        t.run("navigator.serviceWorker.register('/sw.js').then(() => navigator.serviceWorker.controller ?? new Promise((ok) => navigator.serviceWorker.oncontrollerchange = ok)).then(() => 'served')", "served");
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
            assert!(start.elapsed() < Duration::from_secs(40), "waiting for: {what}; {:?}", self.b.title());
            self.step();
        }
    }

    fn titled(&mut self, title: &str) {
        self.until(title, |t| t.b.title() == title);
    }

    /// Has the page run something that comes to a text in the end.
    fn run(&mut self, promise: &str, result: &str) {
        self.b.eval(&format!("document.title = '-'; Promise.resolve({promise}).then((v) => document.title = v, (e) => document.title = e.name); 0"));
        self.until("the script", |t| t.b.take_evaluated().is_some());
        self.titled(result);
    }

    fn times(&self, path: &str) -> usize {
        self.asked.lock().unwrap().iter().filter(|p| *p == path).count()
    }
}

#[test]
fn a_worker_answers_for_pages_in_other_processes() {
    let mut t = Bench::served();
    t.run("fetch('/made', { method: 'POST', body: 'words' }).then(async (r) => await r.text() + ' ' + r.headers.get('x-from'))", "made of words worker");
    assert_eq!(t.times("/made"), 0);
    t.until("the page and its service worker", |t| t.b.page_processes().0 == 2);
    // Out of the cache, which the page sees as well.
    let before = t.times("/kept");
    t.run("fetch('/kept').then((r) => r.text())", "kept");
    t.run("caches.open('v1').then((c) => c.match('/kept')).then((r) => r.text())", "kept");
    assert_eq!(t.times("/kept"), before);
    // Its own requests are made by the browser, and none of them is its own to answer.
    t.run("fetch('/passed').then(async (r) => 'passed ' + await r.text())", "passed kept");
    assert_eq!((t.times("/kept"), t.times("/passed")), (before + 1, 0));
    t.run("fetch('/large').then((r) => r.arrayBuffer()).then((b) => b.byteLength + ' ' + new Uint8Array(b)[2999999])", "3000000 7");
    // What it does not answer goes to the network.
    t.run("fetch('/two').then((r) => r.status)", "200");
    assert_eq!(t.times("/two"), 1);
    t.go("/framed");
    t.titled("made of frame");
    // A whole document.
    t.go("/offline");
    t.titled("made offline true");
    assert_eq!(t.times("/offline"), 0);
}

#[test]
fn messages_go_both_ways() {
    for separate in [false, true] {
        check_messages(separate);
    }
}

fn check_messages(separate: bool) {
    let mut t = Bench::registered(separate);
    let at = t.at.clone();
    let ask = "new Promise((ok) => { navigator.serviceWorker.onmessage = (e) => ok(e.data);
        const buffer = new Uint8Array([1, 2, 3, 4]).buffer;
        navigator.serviceWorker.controller.postMessage({ text: '\\u00e4', buffer }, [buffer]);
        if (buffer.byteLength !== 0) ok('it did not move') })";
    t.run(ask, &format!("\u{e4},3,4,{at}/"));
    let channel = "new Promise((ok) => { const c = new BroadcastChannel('news'); c.onmessage = (e) => ok(e.data); c.postMessage('x') })";
    t.run(channel, "worker heard x");
}

#[test]
fn ports_lead_to_the_worker_and_back() {
    let mut t = Bench::served();
    // One message is sent before the worker has the port.
    let ask = "new Promise((ok) => { const c = new MessageChannel(), all = [];
        c.port1.onmessage = (e) => { all.push(e.data); if (e.ports[0]) { e.ports[0].onmessage = (m) => ok([...all, m.data].join()); e.ports[0].postMessage('x') } };
        c.port1.postMessage('early');
        navigator.serviceWorker.controller.postMessage({}, [c.port2]);
        c.port1.postMessage('more') })";
    t.run(ask, "back early,back more,own x");
    // The page rests when the answer comes, and nothing else comes with it.
    let ask = "new Promise((ok) => { const c = new MessageChannel(); c.port1.onmessage = (e) => ok('late ' + e.data);
        navigator.serviceWorker.controller.postMessage({}, [c.port2]); setTimeout(() => c.port1.postMessage('one'), 300) })";
    t.run(ask, "late back one");
    // To a dedicated worker, which is in the process of the page.
    let ask = "new Promise((ok) => { const c = new MessageChannel(), code = 'onmessage = (e) => e.ports[0].postMessage(`from ` + e.data)';
        c.port1.onmessage = (e) => ok(e.data);
        new Worker(URL.createObjectURL(new Blob([code]))).postMessage('there', [c.port2]) })";
    t.run(ask, "from there");
}

#[test]
fn the_browser_judges_what_a_page_wants() {
    let mut t = Bench::open(true);
    let other = t.at.replace("127.0.0.1", "localhost");
    t.run(&format!("navigator.serviceWorker.register('{other}/sw.js')"), "SecurityError");
    assert_eq!(t.times("/sw.js"), 0);
    t.run("navigator.serviceWorker.getRegistrations().then((all) => all.length)", "0");
    t.run("navigator.serviceWorker.controller === null", "true");
    t.run("navigator.serviceWorker.register('/none.js')", "TypeError");
}

/// Script that does not come to rest is ended with its process, and the browser goes on.
#[test]
fn a_worker_that_hangs_is_ended() {
    let mut t = Bench::served();
    t.run("fetch('/end').then((r) => r.status)", "404");
    assert_eq!(t.times("/end"), 1);
    // The next request gets a new one.
    t.run("fetch('/made', { method: 'POST', body: 'again' }).then((r) => r.text())", "made of again");
}

#[test]
fn unregistered_ones_go_with_their_last_page() {
    let mut t = Bench::served();
    t.run("navigator.serviceWorker.ready.then((r) => r.unregister())", "true");
    // It still has this page.
    t.run("fetch('/kept').then((r) => r.text())", "kept");
    t.go("/two");
    t.run("navigator.serviceWorker.getRegistrations().then((all) => all.length + ' ' + navigator.serviceWorker.controller)", "0 null");
    t.run("fetch('/made').then((r) => r.status)", "404");
}
