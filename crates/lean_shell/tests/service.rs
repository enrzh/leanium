//! Service workers: who may have one, what they answer, how long they stay.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::{AddressSpace, ClearWhat, Client, ClientConfig, Profile};
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions, Update};
use lean_shell::{clear_data, open_profile, TabStorage};

const WORKER: &str = "
    addEventListener('install', (e) => e.waitUntil(caches.open('v1').then((c) => c.add('/kept'))));
    addEventListener('activate', (e) => e.waitUntil(clients.claim()));
    addEventListener('message', (e) => e.source.postMessage('heard ' + e.data));
    addEventListener('fetch', (e) => {
      const url = new URL(e.request.url);
      if (url.pathname === '/made') e.respondWith(new Response('made by ' + e.request.method, { headers: { 'x-from': 'worker' } }));
      if (url.pathname === '/kept') e.respondWith(caches.match('/kept'));
      if (url.pathname === '/bad') e.respondWith(Promise.reject(new Error('no')));
      if (url.pathname === '/error') e.respondWith(Response.error());
      if (url.pathname === '/page/offline') e.respondWith(new Response('<!doctype html><title>offline</title><script>0</script>', { headers: { 'content-type': 'text/html' } }));
      if (url.pathname === '/w.js') {
        const r = new Response('postMessage([self.origin, location.origin].join())', { headers: { 'content-type': 'text/javascript' } });
        for (const [name, value] of [['url', 'http://b.localhost/x.js'], ['type', 'basic'], ['redirected', true]]) Object.defineProperty(r, name, { value });
        e.respondWith(r);
      }
      if (url.pathname === '/go') e.respondWith(Response.redirect('/page/offline?gone'));
      if (url.pathname === '/round') e.respondWith(Response.redirect('/round'));
      if (url.pathname === '/away') e.respondWith(Response.redirect('http://b.localhost/there'));
      if (url.pathname === '/dir/passed') e.respondWith(fetch(e.request));
      if (url.pathname === '/odd') e.respondWith(new Response(null, { status: 302, headers: { location: 'data:text/html,x' } }));
      const cached = (work) => e.respondWith(caches.open('big').then(work).then((r) => r ?? new Response('done'), (e) => new Response(e.name)));
      const put = (c) => fetch('http://b.localhost/big', { mode: 'no-cors' }).then((r) => c.put('/x' + url.search, r));
      if (url.pathname === '/put') cached(put);
      if (url.pathname === '/get') cached((c) => c.match('/x' + url.search));
      if (url.pathname === '/forget') cached(() => caches.delete('big').then(() => {}));
      if (url.pathname === '/break') cached(async (c) => {
        const { add } = IDBObjectStore.prototype;
        IDBObjectStore.prototype.add = () => { throw new RangeError('full') };
        try { await put(c) } finally { IDBObjectStore.prototype.add = add }
      });
      if (url.pathname === '/large') e.respondWith(new Response(new Uint8Array(5e6).map((_, i) => i % 251)));
      if (url.pathname === '/flow') {
        const parts = [new Uint8Array(3e6).fill(1), new Uint8Array(1).fill(2), new Uint8Array(2e6).fill(3)];
        e.respondWith(new Response(new ReadableStream({ pull(c) { parts.length ? c.enqueue(parts.shift()) : c.close(); } })));
      }
      if (url.pathname === '/moved') e.respondWith(fetch('/secret?moved'));
      if (url.pathname === '/other') e.respondWith(fetch('http://b.localhost/secret', { mode: 'no-cors' }));
    });";

#[derive(Default)]
struct Site {
    /// By path: headers and body.
    files: HashMap<String, (String, String)>,
    /// Requests as they came, without their headers.
    asked: Vec<String>,
    /// Those for scripts of service workers that said so.
    marked: usize,
    heads: Vec<(String, Vec<String>)>,
    hold_fetches: bool,
}

type Shared = Arc<Mutex<Site>>;

fn serve() -> (SocketAddr, Shared) {
    let site = Shared::default();
    let ours = site.clone();
    let mut files = HashMap::new();
    let js = "Content-Type: text/javascript";
    let many: String = (0..10_000).map(|n| format!("import '/many?{n}';")).collect();
    for (path, head, body) in [
        ("/sw.js", js, WORKER),
        ("/dir/sw.js", js, "0"),
        ("/wide/sw.js", "Content-Type: text/javascript\r\nService-Worker-Allowed: /", "0"),
        ("/few.js", js, "import '/n?1'; import '/n?2';"),
        ("/n?1", js, "export {}"),
        ("/n?2", js, "export {}"),
        ("/many.js", js, many.as_str()),
        ("/missing-type.js", "X-Content-Type-Options: nosniff", "0"),
        ("/text.js", "Content-Type: text/plain", "0"),
        ("/throws.js", js, "throw new Error('no')"),
        ("/kept", "Content-Type: text/plain", "from the server"),
        ("/bad", "Content-Type: text/plain", "the network"),
        ("/secret", "Content-Type: text/plain", "secret"),
        ("/dir/passed", "Location: ../page/offline?passed", ""),
    ] {
        files.insert(path.to_owned(), (head.to_owned(), body.to_owned()));
    }
    site.lock().unwrap().files = files;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let site = ours.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut lines = Vec::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    lines.push(line.trim().to_ascii_lowercase());
                }
                let length = lines.iter().find_map(|l| l.strip_prefix("content-length: ")?.parse().ok()).unwrap_or(0);
                let _ = reader.read_exact(&mut vec![0; length]);
                let mut words = lines.first().map_or("", String::as_str).split(' ');
                let (method, path) = (words.next().unwrap_or_default(), words.next().unwrap_or_default().to_owned());
                let (head, body) = {
                    let site = &mut *site.lock().unwrap();
                    site.asked.push(format!("{method} {path}"));
                    site.heads.push((path.clone(), lines.clone()));
                    site.marked += usize::from(lines.iter().any(|l| l == "service-worker: script"));
                    let page = || ("Content-Type: text/html".to_owned(), "<!doctype html><title>online</title><script>0</script>".to_owned());
                    site.files.get(&path).cloned().unwrap_or_else(page)
                };
                if path.starts_with("/hold?") {
                    let until = Instant::now() + Duration::from_secs(10);
                    while site.lock().unwrap().hold_fetches && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                let status = if head.starts_with("Location:") { "302 Found" } else { "200 OK" };
                let _ = write!(stream, "HTTP/1.1 {status}\r\n{head}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            });
        }
    });
    (addr, site)
}

fn config(server: SocketAddr, profile: Profile) -> ClientConfig {
    ClientConfig {
        test_address_spaces: vec![(server, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |_, _| Some(vec![server]))),
        profile: Some(profile),
        ..ClientConfig::default()
    }
}

fn client(server: SocketAddr, profile: Profile) -> Arc<Client> {
    Arc::new(Client::new(config(server, profile)))
}

struct Tab<'a>(PageSession<'a>);

/// Opens a page and closes it after `f`.
fn on<R>(client: &Arc<Client>, url: &str, f: impl FnOnce(&mut Tab) -> R) -> R {
    let mut options = SessionOptions::default();
    options.load.tab = TabStorage::default();
    let mut arrived = Arrived::fetch(client, &Navigation::to(url), options).unwrap();
    let mut tab = Tab(PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap());
    tab.wait("document.readyState", "complete");
    f(&mut tab)
}

/// Whether there is a document at a URL.
fn opens(client: &Arc<Client>, url: &str) -> bool {
    Arrived::fetch(client, &Navigation::to(url), SessionOptions::default()).is_ok()
}

impl Tab<'_> {
    fn eval(&mut self, js: &str) -> String {
        self.0.command(Command::Eval(js.into()), Instant::now());
        self.0.run(Instant::now());
        self.0.refresh();
        let answer = self.0.take_updates().into_iter().rev().find_map(|u| match u {
            Update::Evaluated(r) => Some(r.unwrap_or_else(|e| panic!("{js}: {e}"))),
            _ => None,
        });
        answer.unwrap()
    }

    fn wait(&mut self, js: &str, want: &str) {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let got = self.eval(js);
            if got == want {
                return;
            }
            assert!(Instant::now() < end, "{js}: {got}, not {want}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// What a promise comes to.
    fn promised(&mut self, js: &str) -> String {
        self.eval(&format!("window.end = ''; (async () => {js})().then((v) => {{ end = 'is ' + v }}, (e) => {{ end = 'is ' + e.name }}); 0"));
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let got = self.eval("end");
            if let Some(got) = got.strip_prefix("is ") {
                return got.to_owned();
            }
            assert!(Instant::now() < end, "{js} has not ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Registers the worker and waits until it has the page.
    fn register(&mut self) {
        assert_eq!(self.promised("(await navigator.serviceWorker.register('/sw.js')).scope"), "http://a.localhost/");
        self.wait("navigator.serviceWorker.controller?.state ?? ''", "activated");
    }
}

fn times(site: &Shared, what: &str) -> usize {
    site.lock().unwrap().asked.iter().filter(|a| *a == what).count()
}

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn only_secure_documents_have_them() {
    let (server, _) = serve();
    let c = client(server, Profile::ephemeral());
    let there = "'serviceWorker' in navigator";
    assert_eq!(on(&c, "http://a.localhost/", |t| t.eval(there)), "true");
    assert_eq!(on(&c, "http://a.test/", |t| t.eval(there)), "false");
}

#[test]
fn what_cannot_be_registered() {
    let (server, _) = serve();
    let c = client(server, Profile::ephemeral());
    on(&c, "http://a.localhost/", |t| {
        let mut register = |what: &str| t.promised(&format!("(await navigator.serviceWorker.register({what})).scope"));
        assert_eq!(register("'http://b.localhost/sw.js'"), "SecurityError");
        assert_eq!(register("'/sw.js', { scope: 'http://b.localhost/' }"), "SecurityError");
        assert_eq!(register("'/dir/sw.js', { scope: '/' }"), "SecurityError");
        assert_eq!(register("'/dir%2fsw.js'"), "TypeError");
        assert_eq!(register("'/text.js'"), "SecurityError");
        assert_eq!(register("'/missing-type.js'"), "SecurityError");
        assert_eq!(register("'/throws.js'"), "TypeError");
        assert_eq!(register("'/dir/sw.js'"), "http://a.localhost/dir/");
        assert_eq!(register("'/wide/sw.js', { scope: '/x' }"), "http://a.localhost/x");
        assert_eq!(t.promised("(await navigator.serviceWorker.getRegistrations()).length"), "2");
    });
}

#[test]
fn it_answers_for_its_pages() {
    let (server, site) = serve();
    let c = client(server, Profile::ephemeral());
    on(&c, "http://a.localhost/", |t| {
        t.register();
        assert_eq!(site.lock().unwrap().marked, 1);
        assert_eq!(t.promised("(await fetch('/made', { method: 'POST', body: 'x' })).text()"), "made by POST");
        assert_eq!(t.promised("(await fetch('/made')).headers.get('x-from')"), "worker");
        assert_eq!(times(&site, "post /made") + times(&site, "get /made"), 0);
        assert_eq!(t.promised("(await fetch('/kept')).text()"), "from the server");
        assert_eq!(times(&site, "get /kept"), 1, "only when it was installed");
        // What it does not want, and what it fails to do.
        assert_eq!(t.promised("(await fetch('/secret')).text()"), "secret");
        assert_eq!(t.promised("(await fetch('/bad')).text()"), "TypeError");
        assert_eq!(t.promised("(await fetch('/error')).text()"), "TypeError");
        // Nobody may read it because a worker passes it on.
        assert_eq!(t.promised("(await fetch('/other', { mode: 'no-cors' })).type"), "opaque");
        assert_eq!(t.promised("(await (await fetch('/other', { mode: 'no-cors' })).text()).length"), "0");
        assert_eq!(t.promised("(await fetch('/other')).type"), "TypeError");
        t.eval("navigator.serviceWorker.onmessage = (e) => { document.title = e.data }; navigator.serviceWorker.controller.postMessage('you'); 0");
        t.wait("document.title", "heard you");
    });
    on(&c, "http://a.localhost/page/offline", |t| {
        assert_eq!(t.eval("document.title"), "offline");
        assert_eq!(t.eval("navigator.serviceWorker.controller !== null"), "true");
    });
    assert_eq!(times(&site, "get /page/offline"), 0);
    // An error is no reason to ask the server behind its back.
    for path in ["/bad", "/error"] {
        assert!(!opens(&c, &format!("http://a.localhost{path}")));
        assert_eq!(times(&site, &format!("get {path}")), 0);
    }
    // Not for others.
    assert_eq!(on(&c, "http://b.localhost/page/offline", |t| t.eval("document.title")), "online");
}

/// The address and the origin of an answer are not for the worker to say.
#[test]
fn an_answer_cannot_pretend_to_be_from_elsewhere() {
    let (server, _) = serve();
    let c = client(server, Profile::ephemeral());
    on(&c, "http://a.localhost/", |t| {
        t.register();
        assert_eq!(t.promised("new Promise((yes) => { new Worker('/w.js').onmessage = (e) => yes(e.data) })"), "http://a.localhost,http://a.localhost");
        assert_eq!(t.promised("(await fetch('/w.js')).url"), "http://a.localhost/w.js");
        // One that is passed on has the address that it came from.
        assert_eq!(t.promised("(await fetch('/moved')).url"), "http://a.localhost/secret?moved");
    });
}

/// They come in pieces, each of which somebody has asked for.
#[test]
fn large_bodies_arrive_as_they_were() {
    let (server, _) = serve();
    let c = client(server, Profile::ephemeral());
    on(&c, "http://a.localhost/", |t| {
        t.register();
        let body = |path: &str| format!("(async () => {{ window.b = await (await fetch('{path}')).bytes(); return b.length }})()");
        assert_eq!(t.promised(&body("/large")), "5000000");
        assert_eq!(t.eval("b.every((n, i) => n === i % 251)"), "true");
        assert_eq!(t.promised(&body("/flow")), "5000001");
        assert_eq!(t.eval("[b[0], b[2999999], b[3000000], b[3000001], b[5000000]].join()"), "1,1,2,3,3");
    });
}

/// Each import was a thread once, and the process has only so many.
#[test]
fn imports_have_a_limit() {
    let (server, site) = serve();
    let c = client(server, Profile::ephemeral());
    on(&c, "http://a.localhost/", |t| {
        let register = |what: &str| format!("(await navigator.serviceWorker.register('{what}', {{ type: 'module' }})).scope");
        assert_eq!(t.promised(&register("/many.js")), "TypeError");
        assert!(site.lock().unwrap().asked.iter().filter(|a| a.contains("/many?")).count() <= 200);
        assert_eq!(t.promised(&register("/few.js")), "http://a.localhost/");
    });
}

#[test]
fn a_new_version_waits_for_the_old_one_to_go() {
    let (server, site) = serve();
    let c = client(server, Profile::ephemeral());
    on(&c, "http://a.localhost/", |t| {
        t.register();
        t.eval("navigator.serviceWorker.ready.then((r) => { window.r = r }); 0");
        t.wait("typeof r", "object");
        // The same bytes are the same version.
        t.promised("(await r.update()).scope");
        assert_eq!(t.eval("r.installing === null && r.waiting === null"), "true");
        site.lock().unwrap().files.get_mut("/sw.js").unwrap().1.push_str("\naddEventListener('message', (e) => { if (e.data === 'go') skipWaiting(); });");
        t.promised("(await r.update()).scope");
        t.wait("r.waiting?.state", "installed");
        assert_eq!(t.eval("r.waiting !== navigator.serviceWorker.controller"), "true");
        t.eval("window.old = navigator.serviceWorker.controller; r.waiting.postMessage('go'); 0");
        t.wait("navigator.serviceWorker.controller !== old && old.state", "redundant");
    });
}

#[test]
fn unregistered_ones_go_with_their_last_page() {
    let (server, _) = serve();
    let c = client(server, Profile::ephemeral());
    on(&c, "http://a.localhost/", |t| {
        t.register();
        assert_eq!(t.promised("(await navigator.serviceWorker.getRegistration()).unregister()"), "true");
        assert_eq!(t.promised("(await fetch('/made')).text()"), "made by GET");
        assert_eq!(t.promised("(await navigator.serviceWorker.getRegistrations()).length"), "0");
    });
    on(&c, "http://a.localhost/page/offline", |t| assert_eq!(t.eval("document.title"), "online"));
}

#[test]
fn they_are_in_the_profile_until_the_user_removes_them() {
    let (server, _) = serve();
    let dir = Dir(std::env::temp_dir().join(format!("leanium-service-{}", std::process::id())));
    {
        let c = client(server, open_profile(&dir.0, None).unwrap());
        on(&c, "http://a.localhost/", |t| t.register());
    }
    // Threads of the first one may still have it for a moment.
    std::thread::sleep(Duration::from_secs(2));
    let c = client(server, open_profile(&dir.0, None).unwrap());
    let title = |c: &Arc<Client>| on(c, "http://a.localhost/page/offline", |t| t.eval("document.title"));
    assert_eq!(title(&c), "offline");
    clear_data(&c, ClearWhat::Cookies, Some("b.localhost")).unwrap();
    assert_eq!(title(&c), "offline");
    on(&c, "http://a.localhost/", |t| {
        clear_data(&c, ClearWhat::Cookies, None).unwrap();
        assert_eq!(t.promised("(await navigator.serviceWorker.getRegistrations()).length"), "0");
        assert_eq!(t.promised("(await fetch('/kept')).text()"), "from the server");
    });
    assert_eq!(title(&c), "online");
}

fn copy(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let to = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy(&entry.path(), &to);
        } else {
            // One that is only there for a moment may be gone.
            let _ = std::fs::copy(entry.path(), to);
        }
    }
}

/// The browser ends while a new version waits for the page of the old one.
#[test]
fn the_active_version_answers_after_a_restart_though_another_waits() {
    let (server, site) = serve();
    let dir = |n: usize| Dir(std::env::temp_dir().join(format!("leanium-service-waits-{n}-{}", std::process::id())));
    let (first, second) = (dir(1), dir(2));
    let c = client(server, open_profile(&first.0, None).unwrap());
    on(&c, "http://a.localhost/", |t| {
        t.register();
        let newer = WORKER.replace("<title>offline</title>", "<title>newer</title>");
        site.lock().unwrap().files.get_mut("/sw.js").unwrap().1 = newer;
        t.eval("navigator.serviceWorker.ready.then((r) => { window.r = r; r.update() }); 0");
        t.wait("window.r?.waiting?.state", "installed");
        // As if it had crashed now.
        copy(&first.0, &second.0);
    });
    let c = client(server, open_profile(&second.0, None).unwrap());
    on(&c, "http://a.localhost/page/offline", |t| {
        assert_eq!(t.eval("document.title"), "offline");
        assert_eq!(t.promised("(await navigator.serviceWorker.getRegistration()).waiting?.state"), "installed");
    });
    // That was its last page.
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let title = on(&c, "http://a.localhost/page/offline", |t| t.eval("document.title"));
        if title == "newer" {
            break;
        }
        assert!(Instant::now() < end, "{title}");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(times(&site, "get /page/offline"), 0);
}

/// Redirects of the worker's own, and those that it has got from the server and
/// cannot read.
#[test]
fn a_document_follows_the_redirects_of_a_worker() {
    let (server, site) = serve();
    let c = client(server, Profile::ephemeral());
    on(&c, "http://a.localhost/", |t| t.register());
    let place = |path: &str| on(&c, &format!("http://a.localhost{path}"), |t| t.eval("document.title + ' ' + location.href"));
    assert_eq!(place("/go#here"), "offline http://a.localhost/page/offline?gone#here");
    assert_eq!(times(&site, "get /go"), 0);
    // The address is from where the redirect was found.
    assert_eq!(place("/dir/passed"), "offline http://a.localhost/page/offline?passed");
    assert_eq!(times(&site, "get /dir/passed"), 1);
    assert_eq!(place("/away"), "online http://b.localhost/there");
    for path in ["/round", "/odd"] {
        assert!(!opens(&c, &format!("http://a.localhost{path}")), "{path}");
        assert_eq!(times(&site, &format!("get {path}")), 0);
    }
    // Script that wants to see it as one, does.
    on(&c, "http://a.localhost/", |t| {
        assert_eq!(t.promised("(await fetch('/dir/passed', { redirect: 'manual' })).type"), "opaqueredirect");
    });
}

/// What the page gets from the worker for a path: the type of an answer that
/// nobody may read, or a text.
const ASKS: &str = "window.ask = async (path) => { const r = await fetch(path, { mode: 'no-cors' }); return r.type === 'opaque' ? r.type : r.text() }; 0";

#[test]
fn an_entry_that_cannot_be_replaced_keeps_its_body() {
    let (server, site) = serve();
    site.lock().unwrap().files.insert("/big".into(), ("Content-Type: text/plain".into(), "big".into()));
    let c = client(server, Profile::ephemeral());
    on(&c, "http://a.localhost/", |t| {
        t.register();
        t.eval(ASKS);
        assert_eq!(t.promised("await ask('/put?1')"), "done");
        assert_eq!(t.promised("await ask('/get?1')"), "opaque");
        assert_eq!(t.promised("await ask('/break?1')"), "RangeError");
        assert_eq!(t.promised("await ask('/get?1')"), "opaque");
        assert_eq!(t.promised("await ask('/put?1')"), "done");
        assert_eq!(t.promised("await ask('/get?1')"), "opaque");
        assert_eq!(times(&site, "get /get?1"), 0, "not from the server");
    });
}

#[test]
fn a_cache_says_when_there_is_no_room_for_a_body() {
    let (server, site) = serve();
    let c = client(server, Profile::ephemeral());
    on(&c, "http://a.localhost/", |t| {
        t.register();
        t.eval(ASKS);
        // There is room for 64 MB in all.
        site.lock().unwrap().files.insert("/big".into(), ("Content-Type: text/plain".into(), "x".repeat(25 << 20)));
        assert_eq!(t.promised("await ask('/put?1')"), "done");
        assert_eq!(t.promised("await ask('/put?2')"), "done");
        assert_eq!(t.promised("await ask('/put?3')"), "QuotaExceededError");
        // Also in place of another, which stays.
        assert_eq!(t.promised("await ask('/put?1')"), "QuotaExceededError");
        assert_eq!(t.promised("await ask('/get?1')"), "opaque");
        assert_eq!(times(&site, "get /get?1"), 0, "not from the server");
        assert_eq!(t.promised("await ask('/forget')"), "done");
        assert_eq!(t.promised("await ask('/put?3')"), "done");
    });
}

#[test]
fn forwarding_a_request_preserves_only_the_real_destination() {
    let (server, site) = serve();
    let c = client(server, Profile::ephemeral());
    let worker = r#"
        addEventListener('activate', e => e.waitUntil(clients.claim()));
        addEventListener('fetch', e => {
            const r = e.request;
            Object.defineProperty(r, 'destination', {value:'document'});
            if (r.url.endsWith('/fresh')) {
                const f = new Request('/fresh', { destination:'image', headers:{'Sec-Fetch-Dest':'iframe'} });
                Object.defineProperty(f, 'destination', {value:'script'});
                e.respondWith(fetch(f));
            } else e.respondWith(fetch(r));
        });
    "#;
    {
        let mut s = site.lock().unwrap();
        for (path, code) in [("/sw.js", worker), ("/forward.js", "window.forwarded=1")] {
            s.files.insert(path.into(), ("Content-Type: text/javascript".into(), code.into()));
        }
    }
    on(&c, "http://a.localhost/", |t| {
        t.register();
        t.eval("const el=document.createElement('script'); el.src='/forward.js'; document.head.appendChild(el); 0");
        t.wait("window.forwarded", "1");
        assert_eq!(t.promised("(await fetch('/fresh')).status"), "200");
    });
    let s = site.lock().unwrap();
    for (path, dest) in [("/fresh", "empty"), ("/forward.js", "script")] {
        let (_, lines) = s.heads.iter().find(|(p, _)| p == path).unwrap();
        let found: Vec<_> = lines.iter().filter_map(|l| l.strip_prefix("sec-fetch-dest: ")).collect();
        assert_eq!(found, [dest], "{path}");
        assert!(!lines.iter().any(|l| l.starts_with("sec-fetch-user:")));
    }
}

fn forwarding_site() -> (Arc<Client>, Shared) {
    let (server, site) = serve();
    let client = client(server, Profile::ephemeral());
    install_forwarder(&client, &site);
    (client, site)
}

fn install_forwarder(client: &Arc<Client>, site: &Shared) {
    let worker = r#"
        addEventListener('activate', e => e.waitUntil(clients.claim()));
        addEventListener('fetch', e => {
            const r = e.request;
            const path = new URL(r.url).pathname;
            if (path === '/queued') {
                // Occupy all 16 worker fetch slots. Return a synthetic response
                // so the event can end while the forwarded request waits.
                for (let i = 0; i < 16; ++i) fetch('/hold?' + i);
                fetch(r);
                e.respondWith(new Response('<title>queued</title><script>0</script>', {headers:{'Content-Type':'text/html'}}));
            } else if (path === '/changed') {
                e.respondWith(fetch(r, {headers: {'X-Changed':'yes','Sec-Fetch-User':'?1'}}));
            } else if (path === '/mode') {
                e.respondWith(fetch(r, {mode:'cors'}));
            } else if (path === '/copy') {
                const copy = r.clone();
                copy.headers.set('X-Changed', 'yes');
                e.respondWith(fetch(copy));
            } else if (path === '/fresh') {
                const other = new Request(r.url, {credentials:'include',redirect:'manual',headers:r.headers});
                Object.defineProperty(other,'mode',{value:'navigate'});
                Object.defineProperty(other,'destination',{value:'document'});
                e.respondWith(fetch(other));
            } else e.respondWith(fetch(r));
        });
    "#;
    {
        let mut s = site.lock().unwrap();
        s.files.insert("/sw.js".into(), ("Content-Type: text/javascript".into(), worker.into()));
        s.files.insert("/start".into(), ("Location: http://b.localhost/middle".into(), String::new()));
        s.files.insert("/middle".into(), ("Location: http://a.localhost/back".into(), String::new()));
    }
    on(client, "http://a.localhost/", |t| t.register());
}

fn check_forward(site: &Shared, path: &str, relation: &str, mode: &str, dest: &str, user: bool) {
    let s = site.lock().unwrap();
    let matches: Vec<_> = s.heads.iter().filter(|(p, _)| p == path).collect();
    assert_eq!(matches.len(), 1, "{path} {:?}", s.asked);
    let lines = &matches[0].1;
    for (name, value) in [("mode", Some(mode)), ("site", Some(relation)), ("dest", Some(dest)), ("user", user.then_some("?1"))] {
        let prefix = format!("sec-fetch-{name}: ");
        let got: Vec<_> = lines.iter().filter_map(|line| line.strip_prefix(&prefix)).collect();
        assert_eq!(got, value.into_iter().collect::<Vec<_>>(), "{path} {lines:?}");
    }
}

#[test]
fn forwarded_navigation_keeps_the_entire_redirect_chain() {
    let (c, site) = forwarding_site();
    let by = on(&c, "http://a.localhost/source", |t| t.0.security().as_initiator());
    let mut to = Navigation::to("http://a.localhost/start");
    to.initiator = Some(by);
    to.touched = Some(Instant::now());
    let page = Arrived::fetch(&c, &to, SessionOptions::default()).unwrap();
    assert_eq!(page.url(), "http://a.localhost/back");
    check_forward(&site, "/back", "cross-site", "navigate", "document", true);
    check_forward(&site, "/start", "same-origin", "navigate", "document", true);
    check_forward(&site, "/middle", "cross-site", "navigate", "document", true);
}

#[test]
fn forwarded_direct_and_frame_navigations_have_no_invented_activation() {
    let (c, site) = forwarding_site();
    on(&c, "http://a.localhost/direct", |t| {
        t.eval("const f=document.createElement('iframe'); f.src='/child'; document.body.appendChild(f); 0");
        let until = Instant::now() + Duration::from_secs(10);
        while times(&site, "get /child") == 0 {
            assert!(Instant::now() < until, "frame did not arrive");
            t.eval("0");
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    check_forward(&site, "/child", "same-origin", "navigate", "iframe", false);
    check_forward(&site, "/direct", "none", "navigate", "document", false);
}

#[test]
fn modified_worker_fetches_cannot_claim_navigation() {
    let (c, site) = forwarding_site();
    for path in ["/mode", "/changed", "/copy", "/fresh"] {
        let mut to = Navigation::to(format!("http://a.localhost{path}"));
        to.touched = Some(Instant::now());
        Arrived::fetch(&c, &to, SessionOptions::default()).unwrap();
        check_forward(&site, path, "same-origin", "cors", "empty", false);
    }
}

#[test]
fn queued_forward_keeps_metadata_after_the_event_ends() {
    let (c, site) = forwarding_site();
    site.lock().unwrap().hold_fetches = true;
    let title = on(&c, "http://a.localhost/queued", |t| t.eval("document.title"));
    {
        let mut s = site.lock().unwrap();
        s.hold_fetches = false;
        assert_eq!(title, "queued");
        assert!(!s.asked.iter().any(|r| r == "get /queued"));
    }
    let until = Instant::now() + Duration::from_secs(10);
    while times(&site, "get /queued") == 0 {
        assert!(Instant::now() < until, "queued fetch did not arrive");
        std::thread::sleep(Duration::from_millis(5));
    }
    check_forward(&site, "/queued", "none", "navigate", "document", false);
}

fn forwarding_with_cookies() -> (Arc<Client>, Shared) {
    let (server, site) = serve();
    let profile = Profile::ephemeral();
    let client = Arc::new(Client::new(ClientConfig {
        cookie_jar: Some(profile.cookie_jar()),
        ..config(server, profile)
    }));
    install_forwarder(&client, &site);
    let headers = "Content-Type: text/html\r\nSet-Cookie: strict=1; SameSite=Strict; Path=/; HttpOnly\r\nSet-Cookie: lax=1; SameSite=Lax; Path=/; HttpOnly";
    site.lock().unwrap().files.insert("/seed".into(), (headers.into(), "seed".into()));
    assert!(opens(&client, "http://a.localhost/seed"));
    assert_eq!(client.profile().cookie_jar().len(), 2);
    (client, site)
}

fn check_cookies(site: &Shared, path: &str, expected: &[&str]) {
    let s = site.lock().unwrap();
    let requests: Vec<_> = s.heads.iter().filter(|(p, _)| p == path).collect();
    assert_eq!(requests.len(), 1, "{path} {:?}", s.asked);
    let mut cookies: Vec<_> = requests[0].1.iter().filter_map(|line| line.strip_prefix("cookie: "))
        .flat_map(|value| value.split("; ")).collect();
    cookies.sort();
    assert_eq!(cookies, expected, "{path}");
}

#[test]
fn forwarded_return_to_the_original_site_withholds_strict() {
    let (c, site) = forwarding_with_cookies();
    let by = on(&c, "http://a.localhost/source", |t| t.0.security().as_initiator());
    let mut to = Navigation::to("http://a.localhost/start");
    to.initiator = Some(by);
    let arrived = Arrived::fetch(&c, &to, SessionOptions::default()).unwrap();
    assert_eq!(arrived.url(), "http://a.localhost/back");
    check_cookies(&site, "/start", &["lax=1", "strict=1"]);
    check_cookies(&site, "/middle", &[]);
    check_forward(&site, "/back", "cross-site", "navigate", "document", false);
    check_cookies(&site, "/back", &["lax=1"]);
}

#[test]
fn only_unchanged_worker_navigation_inherits_cross_site_cookies() {
    let (c, site) = forwarding_with_cookies();
    let by = on(&c, "http://b.localhost/source", |t| t.0.security().as_initiator());
    for path in ["/fresh", "/landing"] {
        let mut to = Navigation::to(format!("http://a.localhost{path}"));
        to.initiator = Some(by.clone());
        Arrived::fetch(&c, &to, SessionOptions::default()).unwrap();
    }
    check_forward(&site, "/fresh", "same-origin", "cors", "empty", false);
    check_cookies(&site, "/fresh", &["lax=1", "strict=1"]);
    check_forward(&site, "/landing", "cross-site", "navigate", "document", false);
    check_cookies(&site, "/landing", &["lax=1"]);
}

#[test]
fn forwarded_frame_return_withholds_lax_too() {
    let (c, site) = forwarding_with_cookies();
    on(&c, "http://a.localhost/outer", |t| {
        t.eval("const f=document.createElement('iframe'); f.src='/start'; document.body.appendChild(f); 0");
        let until = Instant::now() + Duration::from_secs(10);
        while times(&site, "get /back") == 0 {
            assert!(Instant::now() < until, "frame did not return");
            t.eval("0");
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    check_cookies(&site, "/start", &["lax=1", "strict=1"]);
    check_forward(&site, "/back", "cross-site", "navigate", "iframe", false);
    check_cookies(&site, "/back", &[]);
}

#[test]
fn forwarded_cross_site_navigation_does_not_reuse_a_strict_response() {
    let (c, site) = forwarding_with_cookies();
    let headers = "Content-Type: text/html\r\nCache-Control: max-age=600";
    site.lock().unwrap().files.insert("/cached".into(), (headers.into(), "<script>0</script>".into()));
    let url = "http://a.localhost/cached";
    on(&c, url, |_| ());
    check_cookies(&site, "/cached", &["lax=1", "strict=1"]);
    let mut to = Navigation::to(url);
    to.initiator = Some(on(&c, "http://b.localhost/from", |t| t.0.security().as_initiator()));
    Arrived::fetch(&c, &to, SessionOptions::default()).unwrap();
    let s = site.lock().unwrap();
    let visits: Vec<_> = s.heads.iter().filter(|(p, _)| p == "/cached").collect();
    assert_eq!(visits.len(), 2);
    assert!(visits[1].1.iter().any(|line| line == "cookie: lax=1"));
}

#[test]
fn forwarded_navigation_and_document_keep_the_reduced_referrer() {
    let (c, site) = forwarding_site();
    let by = on(&c, "http://a.localhost/source?q", |t| t.0.security().as_initiator());
    let mut to = Navigation::to("http://a.localhost/start");
    to.initiator = Some(by);
    let mut arrived = Arrived::fetch(&c, &to, SessionOptions::default()).unwrap();
    assert_eq!(arrived.url(), "http://a.localhost/back");
    let mut tab = Tab(PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap());
    tab.wait("document.readyState", "complete");
    let document = tab.eval("document.referrer");
    let s = site.lock().unwrap();
    let referer = |path: &str| {
        let (_, lines) = s.heads.iter().find(|(p, _)| p == path).unwrap();
        lines.iter().find_map(|line| line.strip_prefix("referer: "))
    };
    assert_eq!(referer("/start"), Some("http://a.localhost/source?q"));
    let root = "http://a.localhost/";
    assert_eq!((referer("/middle"), referer("/back"), document.as_str()), (Some(root), Some(root), root));
}
