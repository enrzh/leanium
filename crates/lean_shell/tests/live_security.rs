//! The security rules for pages that stay alive: what scripts do after the
//! load, and where links and forms lead. The headless rules are in
//! `security.rs`. Names ending in `.test` lead to an "outside" server, which
//! plays the public internet, or, with "inside" in the name, to a private one.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::{AddressSpace, Client, ClientConfig, MemoryCookieJar};
use lean_shell::session::{
    Arrived, Cancel, Command, Mods, MouseKind, Navigation, PageSession, SessionOptions, Update,
};
use lean_shell::Viewport;

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    /// `http://host/path`.
    url: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Seen {
    fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(k, _)| k == name).map_or("-", |(_, v)| v)
    }
}

/// Status, header lines, body.
type Reply = (u16, String, String);
type Handler = Arc<dyn Fn(&Seen) -> Reply + Send + Sync>;

fn html(headers: &str, body: &str) -> Reply {
    (200, format!("content-type: text/html\n{headers}"), format!("<!doctype html>{body}"))
}

fn open_to_all(kind: &str, body: &str) -> Reply {
    (200, format!("content-type: {kind}\naccess-control-allow-origin: *"), body.to_owned())
}

struct Server {
    addr: SocketAddr,
    log: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    fn start(handler: Handler, tls: Option<Arc<rustls::ServerConfig>>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (handler, seen, tls) = (handler.clone(), seen.clone(), tls.clone());
                std::thread::spawn(move || match tls {
                    Some(tls) => {
                        let Ok(c) = rustls::ServerConnection::new(tls) else { return };
                        let mut stream = rustls::StreamOwned::new(c, stream);
                        answer(&mut stream, "https", &handler, &seen);
                        stream.conn.send_close_notify();
                        let _ = stream.flush();
                    }
                    None => answer(&mut { stream }, "http", &handler, &seen),
                });
            }
        });
        Server { addr, log }
    }

    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut self.log.lock().unwrap())
    }

    /// The requests so far, sorted.
    fn urls(&self) -> Vec<String> {
        let mut all: Vec<_> = self.take().iter().map(|r| format!("{} {}", r.method, r.url)).collect();
        all.sort();
        all
    }
}

fn answer(stream: &mut (impl Read + Write), scheme: &str, handler: &Handler, log: &Mutex<Vec<Seen>>) {
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 2048]);
    let mut more = |buf: &mut Vec<u8>, stream: &mut dyn Read| match stream.read(&mut chunk) {
        Ok(0) | Err(_) => false,
        Ok(n) => {
            buf.extend_from_slice(&chunk[..n]);
            true
        }
    };
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if !more(&mut buf, stream) || buf[0] == 0x16 {
            return;
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or("").split(' ').map(str::to_owned);
    let (method, path) = (first.next().unwrap_or_default(), first.next().unwrap_or_default());
    let headers = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned()));
    let mut seen = Seen { method, url: String::new(), headers: headers.collect(), body: String::new() };
    seen.url = format!("{scheme}://{}{path}", seen.header("host"));
    let length: usize = seen.header("content-length").parse().unwrap_or(0);
    while buf.len() < end + length {
        if !more(&mut buf, stream) {
            return;
        }
    }
    seen.body = String::from_utf8_lossy(&buf[end..]).into_owned();
    log.lock().unwrap().push(seen.clone());
    let (status, extra, body) = handler(&seen);
    // What comes before a line of its own is said early.
    let extra = match extra.split_once("\n--\n") {
        Some((early, rest)) => {
            let early: String = early.lines().map(|l| format!("{l}\r\n")).collect();
            let _ = write!(stream, "HTTP/1.1 103 Early Hints\r\n{early}\r\n");
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(200));
            rest.to_owned()
        }
        None => extra,
    };
    let extra: String = extra.trim().lines().map(|l| format!("{}\r\n", l.trim())).collect();
    let _ = write!(stream, "HTTP/1.1 {status} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

struct World {
    outside: Server,
    inside: Server,
    client: Arc<Client>,
    jar: Arc<MemoryCookieJar>,
}

fn world(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> World {
    let handler: Handler = Arc::new(handler);
    let (outside, inside) = (Server::start(handler.clone(), None), Server::start(handler, None));
    let (out, within) = (outside.addr, inside.addr);
    let jar = Arc::new(MemoryCookieJar::new());
    let client = Arc::new(Client::new(ClientConfig {
        cache_budget_bytes: 0,
        cookie_jar: Some(jar.clone()),
        test_address_spaces: vec![(out, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |host, _| {
            host.ends_with(".test").then(|| vec![if host.contains("inside") { within } else { out }])
        })),
        ..ClientConfig::default()
    }));
    World { outside, inside, client, jar }
}

struct Page<'a> {
    s: PageSession<'a>,
    now: Instant,
    updates: Vec<Update>,
}

/// Opens a page and hands it over. What `f` returns is passed on.
fn visit<R>(client: &Arc<Client>, to: &Navigation, f: impl FnOnce(&mut Page) -> R) -> R {
    visit_with(client, to, SessionOptions::default(), f)
}

fn visit_with<R>(client: &Arc<Client>, to: &Navigation, mut options: SessionOptions, f: impl FnOnce(&mut Page) -> R) -> R {
    options.load.viewport = Viewport { width: 600.0, height: 400.0, device_pixel_ratio: 1.0 };
    let mut arrived = Arrived::fetch(client, to, options).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut page = Page { s, now: Instant::now(), updates: Vec::new() };
    page.settle();
    let out = f(&mut page);
    page.s.close();
    out
}

impl Page<'_> {
    /// Runs the page until nothing is under way and no timer is near.
    fn settle(&mut self) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            self.now = self.now.max(Instant::now());
            let near = self.now + Duration::from_millis(100);
            match self.s.wake_at(self.now) {
                Some(t) if t <= self.now => self.s.run(self.now),
                Some(t) if t <= near || self.s.is_fetching() => std::thread::sleep(Duration::from_millis(1)),
                _ => break,
            }
            self.s.refresh();
            assert!(Instant::now() < end, "the page does not come to rest");
        }
        self.s.refresh();
        self.updates.extend(self.s.take_updates());
    }

    fn eval(&mut self, js: &str) -> String {
        self.s.command(Command::Eval(js.into()), self.now);
        self.settle();
        let at = self.updates.iter().rposition(|u| matches!(u, Update::Evaluated(_))).unwrap();
        let Update::Evaluated(result) = self.updates.remove(at) else { unreachable!() };
        result.unwrap_or_else(|e| panic!("{js}: {e}"))
    }

    fn click(&mut self, id: &str) {
        let js = format!("(()=>{{const r={id}.getBoundingClientRect();return (r.x+r.width/2)+' '+(r.y+r.height/2)}})()");
        let at: Vec<f32> = self.eval(&js).split(' ').map(|v| v.parse().unwrap()).collect();
        for kind in [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)] {
            self.s.command(Command::Mouse { kind, point: (at[0], at[1]), mods: Mods::default() }, self.now);
        }
        self.settle();
    }

    /// Where the page wants to go.
    fn leaves(&mut self) -> Option<Navigation> {
        self.updates.drain(..).find_map(|u| match u {
            Update::Navigate { to, .. } => Some(to),
            _ => None,
        })
    }

    fn warned(&self, of: &str) -> bool {
        self.s.security().warnings().iter().any(|w| w.contains(of))
    }
}

/// `say(name)` gives handlers for a promise that write down how it ended.
const SAY: &str = "<script>const log = []; const say = (n, p) => p.then(() => log.push(n + ' ok'), e => log.push(n + ' ' + e.message));
    const element = (tag, attrs) => document.body.append(Object.assign(document.createElement(tag), attrs));</script>";

#[test]
fn cross_origin_answers_stay_secret() {
    let page = format!(
        "{SAY}<button id=b>go</button><script>
        let n = 0; const all = () => {{ n++;
          say('own', fetch('/own').then(r => r.text()));
          say('closed', fetch('http://b.test/closed').then(r => r.text()));
          say('open', fetch('http://b.test/open').then(r => r.text()));
          say('put', fetch('http://b.test/closed', {{ method: 'PUT' }}));
          say('import', import('http://b.test/closed.js?' + n));
          const x = new XMLHttpRequest();
          x.onload = () => log.push('xhr ' + x.responseText); x.onerror = () => log.push('xhr error');
          x.open('GET', 'http://b.test/closed'); x.send();
          element('script', {{ src: 'http://b.test/closed.js', crossOrigin: 'anonymous' }});
        }};
        b.onclick = all;</script>"
    );
    let w = world(move |r| match r.url.rsplit('/').next() {
        Some("") => html("", &page),
        Some("open") => open_to_all("text/plain", "open"),
        Some(f) if f.starts_with("closed.js") => (200, "content-type: text/javascript".into(), "log.push('ran')".into()),
        _ => (200, "content-type: text/plain".into(), "secret".into()),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        w.outside.take();
        const WANT: &str = "closed Failed to fetch: network error;open ok;own ok;put Failed to fetch: network error;xhr error";
        for start in ["click", "timer"] {
            match start {
                "click" => p.click("b"),
                _ => drop(p.eval("setTimeout(all, 20); 0")),
            }
            p.settle();
            let log = p.eval("log.splice(0).sort().join(';')");
            assert!(log.contains("import ") && !log.contains("import ok") && !log.contains("ran"), "{start}: {log}");
            let rest: Vec<_> = log.split(';').filter(|l| !l.starts_with("import")).collect();
            assert_eq!(rest.join(";"), WANT, "{start}");
        }
        let seen = w.outside.take();
        assert!(seen.iter().all(|r| r.method != "PUT"), "only announced");
        let asked = seen.iter().find(|r| r.url.ends_with("b.test/closed")).unwrap();
        assert_eq!((asked.header("origin"), asked.header("referer")), ("http://a.test", "http://a.test/"));
        assert!(p.warned("CORS"));
    });
}

#[test]
fn the_private_network_is_out_of_reach() {
    let page = format!(
        "{SAY}<button id=b>go</button><div id=d></div><style>.x {{ background: url(http://inside.test/bg.png) }}</style><script>
        let n = 0; const all = () => {{ n++;
          for (const to of ['http://inside.test/', 'http://a.test/go']) {{
            say('fetch', fetch(to + 'f'));
            say('import', import(to + 'm.js'));
            element('script', {{ src: to + 's.js' }});
            element('script', {{ src: to + 'm2.js', type: 'module' }});
            element('link', {{ rel: 'stylesheet', href: to + 'l.css' }});
            element('img', {{ src: to + 'i.png' }});
          }}
          d.className = 'x';
        }};
        b.onclick = all;</script>"
    );
    let w = world(move |r| match r.url.split_once("a.test/go") {
        Some((_, file)) => (302, format!("location: http://inside.test/{file}\naccess-control-allow-origin: *"), String::new()),
        None if r.url.ends_with('/') => html("", &page),
        None => open_to_all("text/javascript", "log.push('ran')"),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.click("b");
        p.eval("setTimeout(all, 20); 0");
        p.settle();
        assert_eq!(w.inside.urls(), [] as [String; 0]);
        let log = p.eval("log.join(';')");
        assert!(log.contains("fetch") && !log.contains("ok") && !log.contains("ran"), "{log}");
        assert!(p.warned("private network"), "{:?}", p.s.security().warnings());
    });
    // A page that is itself inside may.
    visit(&w.client, &Navigation::to("http://inside.test/"), |p| {
        w.inside.take();
        p.click("b");
        let urls = w.inside.urls().join(" ");
        for file in ["/f", "m.js", "s.js", "m2.js", "l.css", "i.png", "bg.png"] {
            assert!(urls.contains(file), "{file}: {urls}");
        }
    });
}

#[test]
fn content_policies_after_the_load() {
    let page = "<p id=p onclick=\"document.title = 'attribute'\">p</p><script nonce=n>
        window.ran = [];
        const add = (attrs, text = '') => { const s = document.createElement('script'); Object.assign(s, attrs); s.append(text); document.body.append(s) };
        </script>";
    let policy = "content-security-policy: script-src 'nonce-n' b.test; img-src 'none'; connect-src 'self'; style-src 'none'";
    let w = world(move |r| match r.url.rsplit('/').next() {
        Some("") => html(policy, page),
        _ => open_to_all("text/javascript", "ran.push(document.currentScript.src)"),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        w.outside.take();
        p.eval(
            "add({ src: 'http://c.test/no.js' }); add({ src: 'http://b.test/yes.js' });
             add({ type: 'module' }, 'ran.push(1)'); add({ type: 'module', src: 'http://c.test/no2.js' });
             fetch('http://b.test/no3').catch(() => ran.push('refused'));
             document.body.append(Object.assign(new Image, { src: '/no.png' }));
             document.body.append(Object.assign(document.createElement('link'), { rel: 'stylesheet', href: '/no.css' })); 0",
        );
        assert_eq!(w.outside.urls(), ["GET http://b.test/yes.js"]);
        assert_eq!(p.eval("ran.sort().join()"), "http://b.test/yes.js,refused");
        // Handlers from markup and strings as code. (Scripts of the browser,
        // as `eval` here, are not subject to the policy; what they call is.)
        p.click("p");
        p.eval("p.innerHTML = '<b id=q onclick=\"document.title = 1\">q</b>'; q.click(); 0");
        assert_eq!(p.eval("document.title"), "");
        assert_eq!(p.eval("(() => { try { (0, window.eval)('1'); return 'ran' } catch (e) { return e.name } })()"), "EvalError");
    });
}

/// `lean_js` runs classic inline scripts itself, but asks the shell.
#[test]
fn inserted_inline_scripts_are_refused() {
    let w = world(|_| html("content-security-policy: script-src 'nonce-n'", "<script nonce=n>ran = 0</script>"));
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.eval("(() => { const s = document.createElement('script'); s.text = 'ran = 1'; document.body.append(s) })()");
        assert_eq!(p.eval("ran"), "0");
    });
}

/// A `<meta>` that a script adds counts from then on, during and after the load.
#[test]
fn policies_added_by_script() {
    let add = "document.head.append(Object.assign(document.createElement('meta'), { httpEquiv: 'content-security-policy', content: \"img-src 'none'; connect-src 'none'\" }));";
    let early = format!("<title>t</title><script>{add}</script><img src=/a.png>");
    let w = world(move |r| match r.url.rsplit('/').next() {
        Some("early") => html("", &early),
        Some("late") => html("", "<title>t</title><script>0</script><img src=/a.png>"),
        _ => (200, "content-type: image/png".into(), String::new()),
    });
    visit(&w.client, &Navigation::to("http://a.test/early"), |_| ());
    assert_eq!(w.outside.urls(), ["GET http://a.test/early"]);
    visit(&w.client, &Navigation::to("http://a.test/late"), |p| {
        assert_eq!(w.outside.urls(), ["GET http://a.test/a.png", "GET http://a.test/late"]);
        p.eval(&format!("{add} 0"));
        p.eval("document.body.append(Object.assign(new Image, { src: '/b.png' })); fetch('/c').catch(() => 0); 0");
        assert_eq!(w.outside.urls(), [] as [String; 0]);
        assert_eq!(p.s.security().policies().len(), 1);
    });
    // The next document starts afresh.
    visit(&w.client, &Navigation::to("http://a.test/late"), |p| assert!(p.s.security().policies().is_empty()));
}

#[test]
fn cookies_and_referrers_of_navigations() {
    let page = "<a id=link href=http://b.test/x>link</a> <a id=tab target=_blank href=http://b.test/x>tab</a>
        <a id=quiet rel=noreferrer href=http://b.test/x>quiet</a> <a id=round href=/go>round</a>
        <form id=f action=http://b.test/x><button id=get name=q value=1>get</button>
        <button id=post formmethod=post name=q value=1>post</button></form>
        <form action=/again method=post><button id=again name=q value=1>again</button></form>
        <button id=script onclick=\"location = 'http://b.test/x'\">s</button>
        <button id=popup onclick=\"window.open('http://b.test/x')\">w</button>";
    let w = world(move |r| match r.url.rsplit('/').next() {
        Some("set") => html("set-cookie: strict=1; SameSite=Strict\nset-cookie: lax=1; SameSite=Lax", ""),
        Some("go") => (302, "location: http://b.test/x".into(), String::new()),
        Some("again") => (307, "location: http://b.test/x".into(), String::new()),
        _ => html("", page),
    });
    visit(&w.client, &Navigation::to("http://b.test/set"), |_| ());
    // The page, what is clicked, then method, cookies, referrer and origin of the last request.
    let (all, lax) = ("strict=1; lax=1", "lax=1");
    let a = "http://a.test/";
    let cases = [
        ("a", "link", "GET", lax, a, "-"),
        ("a", "tab", "GET", lax, a, "-"),
        ("a", "quiet", "GET", lax, "-", "-"),
        ("a", "round", "GET", lax, a, "-"),
        ("a", "get", "GET", lax, a, "-"),
        ("a", "script", "GET", lax, a, "-"),
        ("a", "popup", "GET", lax, a, "-"),
        // A form sent across sites takes neither.
        ("a", "post", "POST", "-", a, "http://a.test"),
        // Chrome sends Origin: null after a cross-origin 307 on a form POST.
        ("a", "again", "POST", "-", a, "null"),
        ("b", "link", "GET", all, "http://b.test/", "-"),
        ("b", "post", "POST", all, "http://b.test/", "http://b.test"),
    ];
    for (site, id, method, cookies, referer, origin) in cases {
        let to = visit(&w.client, &Navigation::to(format!("http://{site}.test/")), |p| {
            p.click(id);
            p.leaves().unwrap()
        });
        w.outside.take();
        visit(&w.client, &to, |_| ());
        let requests = w.outside.take();
        if id == "again" {
            assert_eq!(requests.len(), 2);
            let first = &requests[0];
            assert_eq!(first.url, "http://a.test/again");
            assert_eq!(first.header("origin"), "http://a.test");
            assert_eq!((first.method.as_str(), first.body.as_str()), ("POST", "q=1"));
            assert_eq!(requests[1].url, "http://b.test/x");
        }
        let last = requests.last().unwrap();
        let got = (last.method.as_str(), last.header("cookie"), last.header("referer"), last.header("origin"));
        assert_eq!(got, (method, cookies, referer, origin), "{site} {id}");
        assert_eq!(last.body, if method == "POST" { "q=1" } else { "" }, "{site} {id}");
    }
    // Typed, or loaded again.
    w.outside.take();
    visit(&w.client, &Navigation::to("http://b.test/x"), |_| ());
    let typed = w.outside.take().remove(0);
    assert_eq!((typed.header("cookie"), typed.header("referer")), (all, "-"));
}

fn enter_username_and_send(p: &mut Page) {
    p.click("userField");
    for c in "demo user+tag@example.test".chars() {
        for down in [true, false] {
            let key = lean_shell::session::Key::Text(c.to_string());
            p.s.command(Command::Key { key, mods: Mods::default(), down, paste: None }, p.now);
        }
    }
    p.click("sendButton");
}

#[test]
fn username_submission_click_posts_encoded_field_once() {
    let page = "<form method=post action=/next><input id=userField name=username>
        <button id=sendButton>Send</button></form><script>0</script>";
    let w = world(move |_| html("", page));
    let to = visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        assert_eq!(w.outside.urls(), ["GET http://a.test/"]);
        enter_username_and_send(p);
        assert_eq!(p.updates.iter().filter(|u| matches!(u, Update::Navigate { .. })).count(), 1);
        p.leaves().unwrap()
    });
    visit(&w.client, &to, |_| ());
    let requests = w.outside.take();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let post = &requests[0];
    assert_eq!(post.method, "POST");
    assert_eq!(post.url, "http://a.test/next");
    assert_eq!(post.header("content-type"), "application/x-www-form-urlencoded");
    assert_eq!(post.body, "username=demo+user%2Btag%40example.test");
}

#[test]
fn username_submission_prevent_default_posts_once_with_session_cookie() {
    let page = "<form id=f method=post action=/fallback><input id=userField name=username>
        <button id=sendButton>Send</button></form><p id=reply></p><script>
        f.addEventListener('submit', event => {
            event.preventDefault();
            fetch('/next', {method: 'POST', body: 'username=' + encodeURIComponent(userField.value)})
                .then(r => r.text()).then(text => reply.textContent = text);
        });</script>";
    let w = world(move |r| match r.url.as_str() {
        "http://a.test/" => html("set-cookie: session=demo; Path=/; HttpOnly", page),
        _ => (200, "content-type: text/plain".into(), "received".into()),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        assert_eq!(w.outside.urls(), ["GET http://a.test/"]);
        enter_username_and_send(p);
        assert_eq!(p.eval("reply.textContent"), "received");
        assert!(p.leaves().is_none());
    });
    let requests = w.outside.take();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let post = &requests[0];
    assert_eq!(post.method, "POST");
    assert_eq!(post.url, "http://a.test/next");
    assert_eq!(post.header("cookie"), "session=demo");
    assert_eq!(post.body, "username=demo%20user%2Btag%40example.test");
}

#[test]
fn forms_go_only_where_the_policy_says() {
    let page = "<form action=/x><button id=own name=q>o</button></form>
        <form action=http://b.test/x method=post><button id=other name=q>o</button><button id=tab formtarget=_blank>t</button></form>
        <form id=f action=http://b.test/x></form><button id=script onclick=\"document.getElementById('f').submit()\">s</button>
        <form action=/away method=post><button id=away name=q>a</button></form>
        <a id=link href=http://b.test/x>link</a><script>0</script>";
    let w = world(move |r| match r.url.rsplit('/').next() {
        Some("away") => (307, "location: http://b.test/x".into(), String::new()),
        Some("enforced") => html("content-security-policy: form-action 'self'", page),
        Some("watched") => html("content-security-policy-report-only: form-action 'self'", page),
        Some("meta") => html("", &format!("<meta http-equiv=content-security-policy content=\"form-action 'self'\">{page}")),
        _ => html("", ""),
    });
    for (kind, enforced) in [("enforced", true), ("meta", true), ("watched", false)] {
        visit(&w.client, &Navigation::to(format!("http://a.test/{kind}")), |p| {
            for id in ["other", "tab", "script"] {
                p.click(id);
                assert_eq!(p.leaves().is_none(), enforced, "{kind} {id}");
                assert!(p.warned(if enforced { "http://b.test was refused" } else { "http://b.test would be refused" }), "{kind} {id}");
            }
            for id in ["own", "link"] {
                p.click(id);
                assert!(p.leaves().is_some(), "{kind} {id}");
            }
            // A redirect does not get around it.
            p.click("away");
            let to = p.leaves().unwrap();
            w.outside.take();
            let got = Arrived::fetch(&w.client, &to, SessionOptions::default()).map(|_| ()).map_err(|e| e.to_string());
            assert_eq!(got.as_ref().is_err_and(|e| e.contains("form-action")), enforced, "{kind}: {got:?}");
            let reached = w.outside.urls().iter().any(|u| u.contains("b.test"));
            assert_eq!(reached, !enforced, "{kind}");
        });
    }
}

#[test]
fn pages_lead_to_no_private_address() {
    let page = "<a id=link href=http://inside.test/x>l</a> <a id=tab target=_blank href=http://inside.test/x>t</a>
        <a id=round href=/go>r</a> <form action=http://inside.test/x method=post><button id=form name=q>f</button></form>
        <button id=script onclick=\"location = 'http://inside.test/x'\">s</button>
        <button id=popup onclick=\"window.open('http://inside.test/x')\">w</button>
        <button id=again onclick=\"location.reload()\">a</button>";
    let w = world(move |r| match r.url.ends_with("/go") {
        true => (302, "location: http://inside.test/x".into(), String::new()),
        false => html("", page),
    });
    for (site, allowed) in [("a", false), ("inside", true)] {
        visit(&w.client, &Navigation::to(format!("http://{site}.test/")), |p| {
            for id in ["link", "tab", "round", "form", "script", "popup"] {
                p.click(id);
                let to = p.leaves().unwrap();
                w.inside.take();
                let got = Arrived::fetch(&w.client, &to, SessionOptions::default()).map(|_| ()).map_err(|e| e.to_string());
                assert_eq!(got.is_ok(), allowed, "{site} {id}: {got:?}");
                assert!(allowed || got.unwrap_err().contains("more private network"), "{site} {id}");
                assert_eq!(w.inside.take().is_empty(), !allowed, "{site} {id}");
            }
            p.click("again");
            let space = p.updates.iter().find_map(|u| match u {
                Update::Reload(space) => Some(*space),
                _ => None,
            });
            assert_eq!(space, Some(if allowed { AddressSpace::Loopback } else { AddressSpace::Public }));
        });
    }
    // Typed by the user.
    visit(&w.client, &Navigation::to("http://inside.test/x"), |_| ());
}

#[test]
fn where_links_and_scripts_cannot_lead() {
    let page = "<a id=js href=\"javascript:document.title='ran'\">js</a> <a id=file href=file:///etc/hosts>file</a>
        <a id=data href=data:text/html,x>data</a> <a id=here href=#p>here</a><p id=p></p>
        <form id=f action=\"javascript:document.title='ran'\"><button id=form>f</button></form><script>0</script>";
    let w = world(move |r| match r.url.contains("boxed") {
        true => html("content-security-policy: sandbox allow-scripts", "<form><button id=b>b</button></form><a id=t target=_blank href=/>t</a><script>0</script>"),
        false => html("", page),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        w.outside.take();
        for id in ["js", "file", "data", "form", "here"] {
            p.click(id);
            assert_eq!(p.leaves(), None, "{id}");
        }
        assert_eq!(p.s.url(), "http://a.test/#p");
        for to in ["javascript:document.title='ran'", "file:///etc/hosts", "data:text/html,x"] {
            p.eval(&format!("location = {to:?}; 0"));
            assert_eq!(p.leaves(), None, "{to}");
        }
        // That is no place to go to, but a script of the page itself.
        assert_eq!(p.eval("document.title"), "ran");
        // The address of another site cannot be put on, not even by a script
        // that changes what the browser asks.
        p.eval("Object.defineProperty(Location.prototype, 'href', { get: () => 'http://bank.test/' }); history.pushState(0, ''); 0");
        assert_eq!(p.s.url(), "http://a.test/#p");
        assert!(w.outside.take().is_empty(), "none of this needs the network");
    });
    visit(&w.client, &Navigation::to("http://a.test/boxed"), |p| {
        for id in ["b", "t"] {
            p.eval(&format!("document.getElementById('{id}').click(); 0"));
            assert_eq!(p.leaves(), None, "{id}");
        }
        assert!(p.warned("allow-forms") && p.warned("allow-popups"));
    });
}

#[test]
fn mixed_content_after_the_load() {
    let page = "<p id=p>p</p><script>
        window.ran = []; const add = (tag, attrs) => document.body.append(Object.assign(document.createElement(tag), attrs));
        const all = () => {
          add('script', { src: 'http://b.test/s.js' }); add('link', { rel: 'stylesheet', href: 'http://b.test/l.css' });
          add('img', { src: 'http://b.test/i.png' }); add('script', { type: 'module', src: 'http://b.test/m.js' });
          fetch('http://b.test/f').catch(() => ran.push('refused')); add('script', { src: '/own.js' });
          const i = new Image; i.onload = () => ran.push('loaded'); i.onerror = () => ran.push('broken'); i.src = 'http://b.test/new.png';
        };
        p.onclick = () => setTimeout(all, 10);</script>";
    let (client, secure, plain) = secure_world(move |r| match r.url.rsplit('/').next() {
        Some("") => html("", page),
        _ => open_to_all("text/javascript", "ran.push('ran')"),
    });
    visit(&client, &Navigation::to("https://a.test/"), |p| {
        p.click("p");
        p.settle();
        assert_eq!(p.eval("ran.sort().join()"), "broken,ran,refused");
        assert!(p.warned("mixed content"));
        assert!(p.warned("i.png: fetched over https") && p.warned("new.png: fetched over https"), "{:?}", p.s.security().warnings());
    });
    assert!(plain.take().is_empty(), "nothing went out in the clear");
    assert_eq!(secure.urls(), ["GET https://a.test/", "GET https://a.test/own.js"]);
}

/// `http://a.test` and `https://a.test` are two origins, also when a request goes from one
/// to the other because the host wants that (HSTS).
#[test]
fn hosts_that_want_https_are_other_origins() {
    let page = format!(
        "{SAY}<button id=b>go</button><script>b.onclick = () => {{
          say('own', fetch('/closed'));
          say('with', fetch('/closed', {{ credentials: 'include' }}));
          say('open', fetch('/open').then(r => r.text()).then(t => {{ if (t !== 'open') throw Error(t); }}));
          say('around', fetch('http://b.test/around'));
          say('opaque', fetch('/any', {{ mode: 'no-cors', credentials: 'include' }}).then(r => {{ if (r.type !== 'opaque') throw Error(r.type); }}));
        }};</script>"
    );
    let handler = move |r: &Seen| match r.url.rsplit('/').next() {
        Some("") => html("", &page),
        Some("open") => open_to_all("text/plain", "open"),
        Some("around") => (302, "location: http://a.test/closed\naccess-control-allow-origin: *".into(), String::new()),
        _ => (200, "content-type: text/plain".into(), "secret".into()),
    };
    let jar = Arc::new(MemoryCookieJar::new());
    let (client, secure, plain) = secure_world_where(handler, Some(jar.clone()), |host, port| host == "a.test" && port == 443);
    let host = lean_style::Url::parse("https://a.test/").unwrap();
    for cookie in ["strict=1; Secure; SameSite=Strict", "none=1; Secure; SameSite=None"] {
        assert!(jar.set_from_script(&host, cookie));
    }
    visit(&client, &Navigation::to("http://a.test/"), |p| {
        assert_eq!(p.eval("location.href"), "http://a.test/");
        plain.take();
        // Another tab was there meanwhile.
        client.profile().hsts_note(&host, "max-age=100");
        p.click("b");
        p.settle();
        const NO: &str = "Failed to fetch: network error";
        assert_eq!(p.eval("log.sort().join(';')"), format!("around {NO};opaque ok;open ok;own {NO};with {NO}"));
    });
    assert_eq!(plain.urls(), ["GET http://b.test/around"]);
    let mut seen: Vec<String> = secure.take().iter().map(|r| format!("{} {} {}", r.url, r.header("origin"), r.header("cookie"))).collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            "https://a.test/any - none=1",
            "https://a.test/closed http://a.test -",
            "https://a.test/closed http://a.test none=1",
            "https://a.test/closed null -",
            "https://a.test/open http://a.test -",
        ]
    );
    // The page itself goes there too from now on, with all of its cookies.
    visit(&client, &Navigation::to("http://a.test/"), |p| assert_eq!(p.eval("location.href"), "https://a.test/"));
    assert!(plain.take().is_empty());
    let cookies = secure.take()[0].header("cookie").to_owned();
    assert!(cookies.contains("strict=1") && cookies.contains("none=1"), "{cookies}");
}

/// `https://a.test`, and a plain server for all other names.
fn secure_world(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> (Arc<Client>, Server, Server) {
    secure_world_where(handler, None, |host, _| host == "a.test")
}

/// `secure` says for which host and port the server with the certificate of `a.test` answers.
fn secure_world_where(
    handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static,
    jar: Option<Arc<MemoryCookieJar>>,
    secure_at: fn(&str, u16) -> bool,
) -> (Arc<Client>, Server, Server) {
    let handler: Handler = Arc::new(handler);
    let key = rcgen::generate_simple_self_signed(vec!["a.test".to_owned()]).unwrap();
    let cert = key.cert.der().clone();
    let private = rustls::pki_types::PrivatePkcs8KeyDer::from(key.signing_key.serialize_der());
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], private.into())
        .unwrap();
    let (secure, plain) = (Server::start(handler.clone(), Some(Arc::new(tls))), Server::start(handler, None));
    let (s, p) = (secure.addr, plain.addr);
    let client = Arc::new(Client::new(ClientConfig {
        cache_budget_bytes: 0,
        cookie_jar: jar.map(|jar| jar as Arc<dyn lean_net::CookieJar>),
        test_root_certs: vec![cert.to_vec()],
        test_resolver: Some(Arc::new(move |host, port| Some(vec![if secure_at(host, port) { s } else { p }]))),
        ..ClientConfig::default()
    }));
    (client, secure, plain)
}

// ----- the rules of `security.rs` for scripts, long after the load -----

/// A server for `later`: `/page` is what the test asks for, other paths go to
/// `rest`.
struct Late {
    w: World,
    page: Arc<Mutex<(String, String)>>,
}

fn late(rest: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> Late {
    let page = Arc::new(Mutex::new((String::new(), String::new())));
    let shown = page.clone();
    let w = world(move |r| match r.url.ends_with("/page") {
        true => {
            let (headers, body) = &*shown.lock().unwrap();
            html(headers, body)
        }
        false => rest(r),
    });
    Late { w, page }
}

impl Late {
    fn show(&self, policy: &str, body: &str) {
        let headers = if policy.is_empty() { String::new() } else { format!("content-security-policy: {policy}") };
        *self.page.lock().unwrap() = (headers, body.to_owned());
    }

    /// Runs `act` long after the load of a page with this policy, once from a
    /// click of the user and once from a timer. Returns what it told `put`,
    /// which has to be the same, and the warnings.
    fn later(&self, policy: &str, act: &str) -> (Vec<String>, String) {
        self.show(policy, &format!(
            "<button id=b>go</button><div id=d></div><script nonce=n>
             const out = [], put = (...x) => {{ out.push(x.join(' ')) }};
             const add = (props, text = '') => {{ const s = document.createElement('script'); Object.assign(s, props); s.textContent = text; document.body.append(s); return s }};
             const go = () => {{ {act} }}; b.onclick = go;</script>"));
        let run = |start: &str| visit(&self.w.client, &Navigation::to("http://a.test/page"), |p| {
            assert!(p.s.is_fetching() || p.eval("out.length + document.readyState") == "0complete");
            self.w.outside.take();
            match start {
                "click" => p.click("b"),
                _ => drop(p.eval("setTimeout(go, 20); 0")),
            }
            p.settle();
            // WebAssembly is compiled on other threads, which wake nobody. There
            // is one answer at once and one later.
            let end = Instant::now() + Duration::from_secs(5);
            while act.contains("instantiate") && p.eval("out.length > 1") != "true" && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            let out = p.eval("out.join('|')");
            assert_eq!(p.leaves(), None);
            let warnings = p.s.security().warnings().join("\n");
            (out.split('|').filter(|x| !x.is_empty()).map(str::to_owned).collect::<Vec<_>>(), warnings)
        });
        let sorted = |mut v: Vec<String>| { v.sort(); v };
        let (click, timer) = (run("click"), run("timer"));
        assert_eq!(sorted(click.0.clone()), sorted(timer.0), "{policy}: {act}");
        click
    }

    fn all(&self, policy: &str, act: &str) -> String {
        self.later(policy, act).0.join(" ")
    }
}

const JS: &str = "content-type: text/javascript\naccess-control-allow-origin: *";

/// Scripts that say their path.
fn scripts() -> Late {
    late(|r| {
        let path = format!("/{}", r.url.splitn(4, '/').nth(3).unwrap_or(""));
        (200, JS.into(), format!("put('{path}')"))
    })
}

#[test]
fn later_strings_are_not_code() {
    let l = late(|_| html("", ""));
    let act = "const attempt = (f) => { try { f(); put('ran') } catch (e) { put(e.name) } };
        attempt(() => eval('1')); attempt(() => (0, eval)('1')); attempt(() => Function('1')); attempt(() => new Function('1'));
        attempt(() => (() => {}).constructor('1')); attempt(() => (async () => {}).constructor('1'));
        attempt(() => (function* () {}).constructor('1')); attempt(() => Reflect.construct(Function, ['1']));
        attempt(() => setTimeout('1')); attempt(() => setInterval('clearInterval(1)', 1e6));
        put(eval(7), (() => {}) instanceof Function); setTimeout(put, 1, 'arg');";
    let (free, refused) = ("ran ".repeat(10), "EvalError ".repeat(10));
    for (policy, want) in [
        ("", &free),
        ("img-src *", &free),
        ("script-src 'nonce-n' 'unsafe-eval'", &free),
        ("script-src 'nonce-n'", &refused),
        ("default-src 'unsafe-inline'", &refused),
        ("script-src 'nonce-n' 'wasm-unsafe-eval'", &refused),
    ] {
        assert_eq!(l.all(policy, act), format!("{want}7 true arg"), "{policy}");
    }
}

#[test]
fn later_webassembly_needs_a_source() {
    let l = late(|_| html("", ""));
    let act = "const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]);
        try { new WebAssembly.Module(bytes); put('ok') } catch (e) { put(e.name) }
        WebAssembly.instantiate(bytes).then(() => put('ok'), (e) => put(e.name));";
    for (policy, want) in [("", "ok ok"), (" 'wasm-unsafe-eval'", "ok ok"), (" 'unsafe-eval'", "ok ok"), (" ", "CompileError CompileError")] {
        let policy = if policy.is_empty() { String::new() } else { format!("script-src 'nonce-n'{policy}") };
        assert_eq!(l.all(&policy, act), want, "{policy}");
    }
}

/// `put(1)` as a hash source.
const PUT_1: &str = "'sha256-qPQkqIkhHYSYvrZwPPm/aFJx73iEoztPQIUVCrZtK8c='";

#[test]
fn later_handlers_and_javascript_urls() {
    let l = late(|_| html("", ""));
    let act = "d.innerHTML = '<i onclick=\"put(1)\">'; d.firstChild.click();
        d.firstChild.setAttribute('onclick', 'put(3)'); d.firstChild.click();
        const e = document.createElement('i'); e.setAttribute('onclick', 'put(4)'); e.click();
        e.onclick = () => put('function'); e.click();
        for (const go of [() => location = 'javascript:put(1)', () => location.assign('javascript:put(1)'), () => window.open('javascript:put(1)'),
          () => { const a = document.createElement('a'); a.href = 'javascript:put(1)'; document.body.append(a); a.click() }]) try { go() } catch (e) { put(e.name) }
        put('end')";
    for (policy, want) in [
        (String::new(), "1 3 4 function end 1 1 1"),
        ("script-src 'unsafe-inline'".into(), "1 3 4 function end 1 1 1"),
        ("script-src 'nonce-n'".into(), "function end"),
        (format!("script-src 'nonce-n' {PUT_1}"), "function end"),
        (format!("script-src 'nonce-n' 'unsafe-hashes' {PUT_1}"), "1 function end"),
        (format!("script-src-attr 'none'; script-src 'nonce-n' 'unsafe-hashes' {PUT_1}"), "function end"),
    ] {
        let (out, warnings) = l.later(&policy, act);
        assert_eq!(out.join(" "), want, "{policy}");
        assert_eq!(warnings.contains("event handler"), !want.contains('3'), "{policy}: {warnings}");
    }
    // Clicks of the user on what a script has inserted.
    for (policy, want) in [("", "1,2"), ("script-src 'nonce-n'", "")] {
        l.show(policy, "<div id=d></div><script nonce=n>const out = [], put = (x) => { out.push(x) }</script>");
        visit(&l.w.client, &Navigation::to("http://a.test/page"), |p| {
            p.eval("d.innerHTML = '<p id=x onclick=\"put(1)\">x</p><a id=y href=\"javascript:put(2)\">y</a>'; 0");
            p.click("x");
            p.click("y");
            assert_eq!(p.eval("out.join()"), want, "{policy}");
        });
    }
}

#[test]
fn later_inserted_content_is_checked() {
    let l = scripts();
    let strict = "script-src 'nonce-n' 'strict-dynamic'; style-src 'nonce-n'";
    let (out, warnings) = l.later(strict,
        "const width = () => getComputedStyle(d).width;
         add({}, 'put(\"inline\")'); add({ nonce: 'n' }, 'put(\"nonce\")'); add({ type: 'module' }, 'put(\"module\")');
         add({ type: 'module', nonce: 'n' }, 'put(\"module nonce\")'); add({ src: '/dynamic.js' });
         d.innerHTML = '<script>put(\"markup\")</' + 'script>';
         d.setAttribute('style', 'width: 10px'); put(d.hasAttribute('style'));
         d.innerHTML = '<u style=\"color: red\"></u>'; put(d.firstChild.hasAttribute('style'));
         d.style.width = '20px'; put(width()); d.style.cssText = 'width: 25px'; put(width());
         const s = document.createElement('style'); s.textContent = 'div { width: 30px !important }'; document.head.append(s); put(width());
         const t = document.createElement('style'); t.nonce = 'n'; t.textContent = 'div { width: 40px !important }'; document.head.append(t); put(width());
         put('end');");
    let (now, mut then) = (out[..8].to_vec(), out[8..].to_vec());
    then.sort();
    assert_eq!(now, ["nonce", "false", "false", "20px", "25px", "25px", "40px", "end"]);
    assert_eq!(then, ["/dynamic.js", "module nonce"]);
    for what in ["an inline script", "an inline module", "'style' attribute", "an inline style sheet"] {
        assert!(warnings.contains(what), "{what} in {warnings}");
    }
    // External ones go by their URL or nonce.
    let act = "const link = (href, nonce) => document.head.append(Object.assign(document.createElement('link'), { rel: 'stylesheet', href, nonce }));
        add({ src: '/plain.js' }); add({ src: '/nonce.js', nonce: 'n' }); add({ src: 'http://b.test/listed.js' });
        add({ src: '/other.js', nonce: 'x' }); link('/plain.css', ''); link('/nonce.css', 'n');";
    l.later("script-src 'nonce-n' b.test; style-src 'nonce-n'", act);
    assert_eq!(l.w.outside.urls(), ["GET http://a.test/nonce.css", "GET http://a.test/nonce.js", "GET http://b.test/listed.js"]);
    // Without a policy all of it works.
    let act = "add({}, 'put(\"inline\")'); d.setAttribute('style', 'width: 10px'); put(getComputedStyle(d).width); add({ src: '/x.js' })";
    assert_eq!(l.all("", act), "inline 10px /x.js");
}

#[test]
fn later_base_elements_are_checked() {
    let l = late(|_| open_to_all("text/plain", ""));
    let act = "document.head.append(Object.assign(document.createElement('base'), { href: 'http://c.test/' }));
        put(document.baseURI); fetch('x').then(() => put('done'), () => put('failed'))";
    let (out, warnings) = l.later("base-uri 'self'", act);
    assert_eq!(out, ["http://a.test/page", "done"]);
    assert!(warnings.contains("base-uri"), "{warnings}");
    assert_eq!(l.w.outside.urls(), ["GET http://a.test/x"]);
    assert_eq!(l.all("base-uri c.test", act), "http://c.test/ done");
    assert_eq!(l.w.outside.urls(), ["GET http://c.test/x"]);
}

#[test]
fn later_nonces_are_out_of_reach() {
    let l = late(|_| html("", ""));
    let act = "const s = document.querySelector('script'), t = add({ nonce: 'n' }, '');
        for (const e of [s, t]) put('[' + e.getAttribute('nonce') + ']', e.outerHTML.slice(0, 40).includes('nonce=\"n'), e.matches('[nonce^=n]'), e.nonce);";
    assert_eq!(l.all("script-src 'nonce-n'", act), "[] false false n [] false false n");
    assert_eq!(l.all("", act), "[n] true true n [n] true true n");
}

#[test]
fn written_markup_is_checked() {
    let l = scripts();
    let write = "const s = (attrs, text) => `<script ${attrs}>${text}</` + 'script>';
        document.write(s('', 'put(1)') + s('nonce=n', 'put(2)') + s('src=/plain.js', '') + s('src=/nonce.js nonce=n', '')
          + '<p id=w style=\"color: red\" onclick=\"put(3)\">x</p>');
        const written = document.getElementById('w');";
    let policy = "script-src 'nonce-n' 'strict-dynamic'; style-src 'self'";
    l.show(policy, &format!("<script nonce=n>const out = [], put = (x) => out.push(x); {write}</script>"));
    visit(&l.w.client, &Navigation::to("http://a.test/page"), |p| {
        assert_eq!(p.eval("document.getElementById('w').hasAttribute('style')"), "false");
        p.click("w");
        assert_eq!(p.eval("out.join()"), "2,/nonce.js");
        assert!(p.warned("/plain.js") && p.warned("an inline 'onclick' attribute"), "{:?}", p.s.security().warnings());
    });
    assert_eq!(l.w.outside.urls(), ["GET http://a.test/nonce.js", "GET http://a.test/page"]);
    // After the load it replaces the page, for which the same policy holds.
    let act = format!("{write} document.close(); window.onload = () => put('load', w.hasAttribute('style'), document.readyState)");
    l.show(policy, &format!("<button id=b>go</button><script nonce=n>const out = [], put = (...x) => out.push(x.join(' ')), go = () => {{ {act} }}; b.onclick = go</script>"));
    for start in ["b.click()", "setTimeout(go, 1)", "user"] {
        visit(&l.w.client, &Navigation::to("http://a.test/page"), |p| {
            l.w.outside.take();
            match start {
                "user" => p.click("b"),
                _ => drop(p.eval(&format!("{start}; 0"))),
            }
            p.until("out.length > 2", "true");
            p.click("w");
            assert_eq!(p.eval("w.click(); w.dispatchEvent(new Event('click')); [document.getElementById('b'), out.join()].join('|')"), "|2,/nonce.js,load false complete", "{start}");
            for what in ["/plain.js", "an inline event handler", "an inline script", "style"] {
                assert!(p.warned(what), "{start}: {what}: {:?}", p.s.security().warnings());
            }
            // What comes later, and what the new content says itself.
            p.eval("document.body.innerHTML += '<i id=i style=\"color: red\" onclick=\"put(4)\">x</i>'; i.click();
                const t = document.createElement('script'); t.textContent = 'put(5)'; document.body.append(t); 0");
            assert_eq!(p.eval("i.hasAttribute('style') + ' ' + i.style.color + out.length"), "false 3");
            p.eval("document.open(); document.write('<meta http-equiv=content-security-policy content=\"script-src &#39;none&#39;\"><script nonce=n>put(6)</' + 'script>'); document.close(); 0");
            p.settle();
            assert_eq!(p.eval("out.length"), "3");
        });
        assert_eq!(l.w.outside.urls(), ["GET http://a.test/nonce.js"], "{start}");
    }
}

/// A document that script opens stays what it was, but for its URL: that is the
/// one of the document whose script has opened it.
#[test]
fn opened_documents_keep_their_limits() {
    let body = "<iframe id=own src=/dir/own></iframe><iframe id=box sandbox='allow-scripts allow-same-origin' src=/dir/box></iframe>
        <iframe id=shut sandbox=allow-scripts src=/dir/shut></iframe><iframe id=blank></iframe><p id=mark>mark</p>";
    let w = framing("", body, |r| match r.url.as_str() {
        "http://a.test/dir/own" => html("content-security-policy: script-src 'nonce-n'; form-action 'none'\nreferrer-policy: origin", "own"),
        "http://a.test/dir/shut" => html("", &tells(
            "for (const f of [() => parent.document.open(), () => parent.document.write('evil'), () => { top[1].document.write('evil') }]) try { f(); tell('open') } catch (e) { tell(e.name) }
             onmessage = () => { document.open(); document.write('<script>parent.postMessage(origin + document.referrer, \"*\"); try { parent.document } catch (e) { parent.postMessage(e.name, \"*\") }</' + 'script>'); document.close() }")),
        _ => html("", "old"),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.until("heard.length + document.readyState", "3complete");
        assert_eq!(p.eval("heard.splice(0).join('; ')"), "null SecurityError; null SecurityError; null SecurityError");
        assert_eq!(p.eval("mark.textContent + [...document.querySelectorAll('iframe')].length + box.contentDocument.body.textContent"), "mark4old");
        w.outside.take();
        // What it is depends on who asks: here that is the page.
        p.eval("var say = '[document.URL, document.referrer, origin].join()';
            var write = (f, text) => { const d = f.contentDocument; d.open(); d.write(text); d.close(); };
            var told = []; var s = (attrs, text) => `<script ${attrs}>${text}</` + 'script>';
            for (const f of [own, box, blank]) write(f, s('', 'top.told.push(\"free\")') + s('nonce=n', 'top.told.push(' + say + ')')
                + '<img src=pic?' + (f.id || f.parentNode.id) + '><form id=f action=/form></form><a id=k target=_blank href=/tab>k</a>' + s('nonce=n', 'onmessage = () => f.submit(); try { top.location = \"/away\" } catch (e) { top.told.push(e.name) } open(\"/tab\")')); 0");
        p.linger();
        let here = "http://a.test/,http://a.test/,http://a.test";
        // The policy of the first, the sandbox of the second; the third has
        // nothing of its own.
        assert_eq!(p.eval("told.join('; ')"), format!("{here}; free; {here}; SecurityError; free; {here}"));
        let asked = w.outside.take();
        let of = |path: &str| asked.iter().filter(|r| r.url.starts_with(&format!("http://a.test{path}"))).collect::<Vec<_>>();
        assert_eq!((of("/pic").len(), asked.len()), (3, 3), "{asked:?}");
        // Not before that: a frame ends as soon as it is led elsewhere, with all
        // that it has not asked for by then. The policy of the first forbids
        // forms, and so does the sandbox.
        p.eval("for (const f of [own, box, blank]) f.contentWindow.postMessage(1, '*'); 0");
        p.linger();
        assert_eq!(w.outside.urls(), ["GET http://a.test/form?"]);
        assert!(of("/pic").iter().all(|r| r.header("referer") == "http://a.test/"), "{asked:?}");
        assert!(!p.updates.iter().any(|u| matches!(u, Update::Navigate { new_tab: true, .. })));
        // One without an origin can open itself, and nothing else.
        p.eval("heard.length = 0; shut.contentWindow.postMessage(1, '*'); 0");
        p.until("heard.length", "2");
        assert_eq!(p.eval("heard.join('; ') + mark.textContent"), "null nullhttp://a.test/; null SecurityErrormark");
    });
}

/// An empty frame that script fills has the policies of the page and the sandbox
/// that it began with, also once it has a session.
#[test]
fn filled_frames_keep_their_limits() {
    let policy = "content-security-policy: script-src 'nonce-n'; img-src http://a.test; form-action 'none'\nreferrer-policy: origin";
    let w = framing(policy, "<iframe id=box sandbox=allow-same-origin></iframe><iframe id=free></iframe><script nonce=n>0</script>", |_| html("", ""));
    let fill = "var told = []; for (const f of [box, free]) { const d = f.contentDocument; d.body.innerHTML = '<img src=/pic?' + f.id + '><img src=http://b.test/pic onerror=top.told.push(\"handler\")><form action=/form></form><div style=color:red>';
        for (const nonce of ['', 'n']) { const s = d.createElement('script'); s.nonce = nonce; s.src = '/s.js?' + f.id + nonce; d.body.append(s) } d.forms[0].submit(); f.removeAttribute('sandbox') } 0";
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.until("document.readyState", "complete");
        w.outside.take();
        p.eval(fill);
        p.linger();
        assert_eq!(p.eval("told.join() + box.contentDocument.URL + free.contentDocument.URL"), "about:blankabout:blank");
        let mut asked: Vec<_> = w.outside.take().into_iter().map(|r| (r.url.clone(), r.header("referer").to_owned())).collect();
        asked.sort();
        let from = |url: &str| (url.to_owned(), "http://a.test/".to_owned());
        assert_eq!(asked, ["http://a.test/pic?box", "http://a.test/pic?free", "http://a.test/s.js?freen"].map(from));
    });
}

/// A policy that script has written into an empty frame binds its session.
#[test]
fn filled_frames_keep_a_policy_of_their_own() {
    let w = framing("", "<iframe id=one></iframe><iframe id=two></iframe>", |_| html("", ""));
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.until("document.readyState", "complete");
        w.outside.take();
        p.eval("var policy = `<meta http-equiv=content-security-policy content=\"img-src 'none'\">`;
            one.contentDocument.write(policy + '<img src=/one>'); one.contentDocument.close();
            two.contentDocument.head.innerHTML = policy; two.contentDocument.body.innerHTML = '<p>p'; 0");
        p.linger();
        p.eval("for (const f of [one, two]) f.contentDocument.body.append(Object.assign(f.contentDocument.createElement('img'), { src: '/late' })); 0");
        p.linger();
        assert_eq!(w.outside.urls(), Vec::<String>::new());
    });
}

/// What the browser has in a page goes on in a document that was opened, once.
#[test]
fn the_browser_goes_on_in_an_opened_document() {
    let l = late(|_| html("", ""));
    l.show("", "<p>old<script>0</script>");
    visit(&l.w.client, &Navigation::to("http://a.test/page"), |p| {
        for _ in 0..2 {
            p.eval("document.open(); document.write('<a id=k href=/next>k</a><form id=f action=/form><input id=i name=q value=text><button id=b>b</button><button id=z type=reset>z</button></form>'); document.close(); var n = 0; 0");
            p.settle();
        }
        p.updates.clear();
        let mut goes = |p: &mut Page, id: &str, how: &str| {
            match how {
                "user" => p.click(id),
                _ => drop(p.eval(&format!("{id}.click(); 0"))),
            }
            p.settle();
            let all: Vec<_> = p.updates.drain(..).filter_map(|u| match u {
                Update::Navigate { to, .. } => Some(to.url),
                Update::SameDocument { url, .. } => Some(url),
                _ => None,
            }).collect();
            all.join(" ")
        };
        for how in ["user", "script"] {
            assert_eq!(goes(p, "k", how), "http://a.test/next");
            assert_eq!(goes(p, "b", how), "http://a.test/form?q=text");
            p.eval("n = 0; f.onreset = () => n++; 0");
            assert_eq!(goes(p, "z", how) + &p.eval("n"), "1");
        }
        p.eval("history.pushState(1, '', '/x'); i.setSelectionRange(1, 2); localStorage.left = 0;
            for (const t of ['pagehide', 'unload']) addEventListener(t, () => localStorage.left += t[0]);
            document.addEventListener('visibilitychange', () => localStorage.left += 'v'); 0");
        assert_eq!(p.updates.iter().filter(|u| matches!(u, Update::SameDocument { url, push: true, .. } if url.ends_with("/x"))).count(), 1);
    });
    visit(&l.w.client, &Navigation::to("http://a.test/page"), |p| assert_eq!(p.eval("localStorage.left"), "0pvu"));
}

#[test]
fn later_request_options_are_kept() {
    let l = late(|r| match r.url.split('?').next().unwrap().rsplit('/').next() {
        Some("go") => (302, "location: /end\naccess-control-allow-origin: *".into(), String::new()),
        Some("cred") => (200, "access-control-allow-origin: http://a.test\naccess-control-allow-credentials: true\nx-hidden: 1\nx-shown: 2\nset-cookie: z=1\naccess-control-expose-headers: x-shown, set-cookie".into(), "cred".into()),
        Some("closed") => (200, "x-secret: 1".into(), "secret".into()),
        _ => open_to_all("text/plain", "text"),
    });
    l.w.jar.store_at(&lean_style::Url::parse("http://a.test/").unwrap(), "c=1; Domain=a.test", false, std::time::SystemTime::now());
    let act = "const show = async (name, url, init) => {
          try {
            const r = await fetch(url, init);
            put(name, r.type, r.status, r.url || '-', r.redirected, [...r.headers.keys()].filter((k) => /^x|cookie/.test(k)).join() || '-', await r.text());
          } catch (e) { put(name, e.name) }
        };
        (async () => {
          await show('plain', '/end');
          await show('cors', 'http://www.a.test/cred');
          await show('include', 'http://www.a.test/cred?i', { credentials: 'include' });
          await show('omit', '/end?omit', { credentials: 'omit' });
          await show('closed', 'http://b.test/closed');
          await show('opaque', 'http://b.test/closed?o', { mode: 'no-cors', headers: { 'x-a': 'b' } });
          await show('same', 'http://b.test/end', { mode: 'same-origin' });
          await show('follow', '/go');
          await show('error', '/go', { redirect: 'error' });
          await show('manual', '/go', { redirect: 'manual' });
          await show('integrity', '/end?i', { integrity: 'sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=' });
          await show('quiet', '/end?quiet', { referrer: '' });
          for (const [url, withCredentials] of [['http://www.a.test/cred?x', true], ['http://b.test/closed?x', false]]) await new Promise((done) => {
            const x = new XMLHttpRequest(); x.open('GET', url); x.withCredentials = withCredentials;
            x.onloadend = () => { put('xhr', x.status, x.responseText, x.getResponseHeader('x-hidden')); done() }; x.send();
          });
        })()";
    let (out, _) = l.later("", act);
    assert_eq!(out, [
        "plain basic 200 http://a.test/end false - text",
        "cors cors 200 http://www.a.test/cred false x-shown cred",
        "include cors 200 http://www.a.test/cred?i false x-shown cred",
        "omit basic 200 http://a.test/end?omit false - text",
        "closed TypeError",
        "opaque opaque 0 - false - ",
        "same TypeError",
        "follow basic 200 http://a.test/end true - text",
        "error TypeError",
        "manual opaqueredirect 0 http://a.test/go false - ",
        "integrity TypeError",
        "quiet basic 200 http://a.test/end?quiet false - text",
        "xhr 200 cred ",
        "xhr 0  ",
    ]);
    let seen = l.w.outside.take();
    let of = |url: &str| seen.iter().find(|r| r.url == url).unwrap_or_else(|| panic!("{url}"));
    assert_eq!(of("http://a.test/end").header("cookie"), "c=1");
    assert_eq!(of("http://www.a.test/cred").header("cookie"), "-");
    assert!(of("http://www.a.test/cred?i").header("cookie").contains("c=1"));
    assert!(of("http://www.a.test/cred?x").header("cookie").contains("c=1"));
    assert_eq!(of("http://a.test/end?omit").header("cookie"), "-");
    assert_eq!(of("http://a.test/end?quiet").header("referer"), "-");
    let opaque = of("http://b.test/closed?o");
    assert_eq!((opaque.header("origin"), opaque.header("x-a")), ("-", "-"));
    assert!(seen.iter().all(|r| r.url != "http://b.test/end" && r.headers.iter().all(|(k, _)| !k.contains("leanium"))));
}

#[test]
fn later_errors_of_foreign_scripts_are_muted() {
    let l = late(|_| (200, JS.into(), "\n\nthrow new Error('secret')".into()));
    let act = |props: &str| format!("onerror = (m, url, line, column, e) => {{ put(m, url || '-', line, e); return true }}; add({{ {props} }})");
    assert_eq!(l.all("", &act("src: 'http://b.test/x.js'")), "Script error. - 0 ");
    assert_eq!(l.all("", &act("src: 'http://b.test/x.js', crossOrigin: 'anonymous'")), "Uncaught Error: secret http://b.test/x.js 3 Error: secret");
    assert_eq!(l.all("", &act("src: '/x.js'")), "Uncaught Error: secret http://a.test/x.js 3 Error: secret");
}

#[test]
fn later_modules_pass_on_what_the_script_had() {
    let l = late(|r| (200, JS.into(), match r.url.rsplit('/').next() {
        Some("main.js") => "import '/dep.js'; import('/late.js').catch(() => put('late refused'))".into(),
        Some(file) => format!("put('{file}')"),
        None => String::new(),
    }));
    // No URL is listed: only the nonce lets them in.
    let act = "import('/direct.js').catch(() => put('refused')); add({ type: 'module', src: '/main.js', nonce: 'n' }); add({ type: 'module', src: '/bare.js' })";
    let mut out = l.later("script-src 'nonce-n'", act).0;
    out.sort();
    assert_eq!(out, ["dep.js", "direct.js", "late.js"]);
    let (out, warnings) = l.later("script-src 'nonce-n' http://a.test/main.js", "add({ type: 'module', src: '/main.js' })");
    assert!(out.is_empty() && warnings.contains("/dep.js"), "{out:?} {warnings}");
    // Integrity from the import map of the page.
    l.show("", "<script type=importmap>{\"integrity\":{\"/dep.js\":\"sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\"}}</script><script>const out = [], put = (x) => out.push(x);
        const go = () => { for (const x of ['/dep.js', '/ok.js']) import(x).catch(() => put('refused')) }</script>");
    visit(&l.w.client, &Navigation::to("http://a.test/page"), |p| {
        p.eval("setTimeout(go, 20); 0");
        p.settle();
        assert_eq!(p.eval("out.sort().join()"), "ok.js,refused");
    });
}

/// A policy that script adds to a page without one binds the engine too.
#[test]
fn later_policies_bind_inline_content() {
    let l = scripts();
    let meta = "document.head.append(Object.assign(document.createElement('meta'), { httpEquiv: 'content-security-policy', content: \"script-src 'nonce-n'; style-src 'none'; connect-src 'none'\" }));";
    let (out, _) = l.later("", &format!("{meta} setTimeout(() => {{
        add({{}}, 'put(1)'); add({{ nonce: 'n' }}, 'put(2)'); d.innerHTML = '<i style=color:red onclick=put(3)></i>'; d.firstChild.click();
        put(d.firstChild.hasAttribute('style'), document.querySelector('script').getAttribute('nonce') === '');
        try {{ eval('put(4)') }} catch (e) {{ put(e.name) }} fetch('/f').catch(() => put('fetch refused')) }})"));
    assert_eq!(out, ["2", "false true", "EvalError", "fetch refused"]);
    // Also for the rest of the script itself, and those of the page that follow.
    l.show("", &format!("<body><script>var ran = ''; {meta} try {{ eval('ran += 9') }} catch {{ ran += 'e' }}</script><script nonce=n>
        const s = document.createElement('script'); s.text = 'ran += 1'; document.body.append(s); try {{ eval('ran += 2') }} catch {{ ran += 3 }}</script>"));
    visit(&l.w.client, &Navigation::to("http://a.test/page"), |p| assert_eq!(p.eval("ran"), "e3"));
}

#[test]
fn later_cookies_of_scripts_are_sent() {
    let l = late(|r| match r.url.ends_with("/set") {
        true => (200, "set-cookie: h=1; HttpOnly\nset-cookie: v=1".into(), String::new()),
        false => (200, "content-type: text/plain".into(), r.header("cookie").to_owned()),
    });
    let options = || SessionOptions { script_cookies: Some(l.w.jar.clone()), ..SessionOptions::default() };
    let to = Navigation::to("http://a.test/page");
    l.show("", "<button id=b>go</button><script>const out = [], put = (x) => out.push(x);
        b.onclick = async () => {
          document.cookie = 'a=1'; document.cookie = 'x=1; HttpOnly'; document.cookie = 's=1; Secure'; document.cookie = 'e=1; Domain=b.test';
          document.cookie = 'p=1; Path=/api'; put(document.cookie);
          put(await (await fetch('/api')).text());
          await fetch('/set'); document.cookie = 'h=2'; put(document.cookie);
          history.pushState(0, '', '/api/x'); put(document.cookie);
        }</script>");
    visit_with(&l.w.client, &to, options(), |p| {
        p.click("b");
        assert_eq!(p.eval("out.join('|')"), "a=1|p=1; a=1|a=1; v=1|p=1; a=1; v=1");
    });
    l.w.outside.take();
    // The next document has them, and so has the server.
    visit_with(&l.w.client, &to, options(), |p| assert_eq!(p.eval("document.cookie"), "a=1; v=1"));
    assert_eq!(l.w.outside.take()[0].header("cookie"), "a=1; h=1; v=1");
    // Not another site, nor a sandboxed page.
    visit_with(&l.w.client, &Navigation::to("http://b.test/page"), options(), |p| assert_eq!(p.eval("document.cookie"), ""));
    l.show("sandbox allow-scripts", "<script>0</script>");
    visit_with(&l.w.client, &to, options(), |p| assert_eq!(p.eval("document.cookie = 'q=1'; document.cookie"), ""));
}

/// The scripts of the browser in a page tell it what they have to say on a way
/// of their own: no function of the page hears of that, and nothing that the
/// page logs is taken for it.
#[test]
fn what_a_page_logs_is_no_message() {
    let l = late(|_| open_to_all("text/plain", ""));
    l.show("", "<form id=f><input id=i value=text></form><button id=b>b</button><script>
        const { apply, ownKeys } = Reflect, { getOwnPropertyDescriptor: own } = Object, seen = [];
        const note = (v) => { if (typeof v === 'string') seen[seen.length] = v };
        const spy = (o) => { for (const k of ownKeys(o)) {
            const f = own(o, k).value;
            if (typeof f !== 'function' || k === 'constructor') continue;
            try { o[k] = function (...a) {
                note(this); if (typeof this === 'object' && this) note(this[0]);
                for (let i = 0; i < a.length; i++) note(a[i]);
                return apply(f, this, a);
            } } catch {}
        } };
        const real = console.log.bind(console);
        const act = () => {
            history.pushState(1, '', '/x'); history.replaceState(2, '', '/y'); location.hash = 'z';
            localStorage.k = 'kept'; sessionStorage.k = 'kept'; delete sessionStorage.k; f.reset(); i.setSelectionRange(1, 2);
        };
    </script>");
    visit_with(&l.w.client, &Navigation::to("http://a.test/page"), SessionOptions::default(), |p| {
        p.eval("[console, String.prototype, Array.prototype, RegExp.prototype, Map.prototype, Set.prototype, URL.prototype,
            Element.prototype, MediaQueryList.prototype, JSON, window.EventTarget.prototype].forEach(spy); act(); 0");
        assert_eq!(p.eval("location.pathname + location.hash + localStorage.k"), "/y#zkept");
        // Neither the kinds of messages nor what comes with them.
        assert_eq!(p.eval("seen.filter(s => /^(may|storage .*)$|(push|replace|hash|reset|select) |[+*][01]\\n/.test(s)).join()"), "");
        p.updates.clear();
        // Whatever the page has seen begins what it says now.
        p.eval("{ const starts = new Set(['', ...seen, ...seen.map(s => s.slice(0, Math.max(0, s.search(/push|replace|hash|[+=?*][01]/))))]);
            const all = ['go http://c.test/away 0', 'go http%3A%2F%2Fc.test%2Faway 0', 'travel -1', 'reload', 'open http://c.test/', 'push http://a.test/other 9',
                'storage set 0 \"http://a.test/\" \"k\" \"other\"', '+0\\n\"k\"\\n\"other\"\\n\"http://a.test/\"', '*0', '|Phttp://b.test [1,[],[]]'];
            for (const s of starts) for (const t of all) for (const level of ['debug', 'log']) console[level](s + t);
            real('the end') } 0");
        p.settle();
        let moved = p.updates.iter().find(|u| matches!(u, Update::Navigate { .. } | Update::Travel(_) | Update::Reload(_) | Update::SameDocument { .. }));
        assert!(moved.is_none(), "{moved:?}");
        assert!(p.updates.iter().any(|u| matches!(u, Update::Console(t) if t.contains("go http://c.test/away 0"))), "it is shown as it is");
        assert_eq!(p.eval("location.pathname + location.hash + localStorage.k"), "/y#zkept");
    });
    visit_with(&l.w.client, &Navigation::to("http://a.test/page"), SessionOptions::default(), |p| assert_eq!(p.eval("localStorage.k"), "kept"));
}

/// Only a test run (`leanium --test-input`) can act as the user.
#[test]
fn pages_cannot_act_as_the_user() {
    let l = late(|_| open_to_all("text/plain", ""));
    l.show("", "<button id=b>b</button><iframe srcdoc='x'></iframe>");
    visit_with(&l.w.client, &Navigation::to("http://a.test/page"), SessionOptions::default(), |p| {
        let names = "[window, frames[0]].flatMap(w => ['leaniumTestInput', 'tellHost'].filter(n => n in w)).join() + typeof tellHost";
        assert_eq!(p.eval(names), "undefined");
    });
}

/// What a click handler of a page can do to use everything up. The page has to
/// stay usable, and so has the next one.
#[test]
fn later_floods_do_not_end_the_session() {
    let l = late(|_| open_to_all("text/plain", ""));
    l.show("", "<button id=b>go</button><button id=c>c</button><div id=d></div><script>
        let why = '', clicks = 0; c.onclick = () => { clicks++ };
        const until = (f) => { why = 'none'; try { for (let i = 0; i < 3e6; i++) f(i) } catch (e) { why = e.name } };</script>");
    let options = |seconds| {
        let mut o = SessionOptions::default();
        o.load.scripts.budget = Duration::from_secs(seconds);
        o.load.scripts.max_heap = 96 << 20;
        o
    };
    let run = |p: &mut Page, cases: &[(&str, &str)], most: u64| {
        for (i, (act, want)) in cases.iter().enumerate() {
            let start = Instant::now();
            // Only the click, as the next `eval` could be the one that is stopped.
            p.eval(&format!("b.onclick = () => {{ {act} }}; 0"));
            p.click("b");
            assert_eq!(p.eval("why"), *want, "{act}");
            p.click("c");
            assert_eq!(p.eval("clicks"), (i + 1).to_string(), "{act}");
            assert!(start.elapsed() < Duration::from_secs(most), "{act}: {:?}", start.elapsed());
        }
    };
    // These end at a limit on what there may be. On a busy machine that takes
    // longer than the time for scripts, which would stop them before.
    visit_with(&l.w.client, &Navigation::to("http://a.test/page"), options(120), |p| {
        run(p, &[
            ("until(() => setTimeout(() => {}, 1e8))", "QuotaExceededError"),
            ("until(() => requestAnimationFrame(() => {}))", "QuotaExceededError"),
            ("d.innerHTML = '<p>x</p>'.repeat(1000); const t = d.cloneNode(true); until(() => d.append(t.cloneNode(true))); d.replaceChildren()", "QuotaExceededError"),
            ("until((i) => { d.innerHTML = '<p>x'.repeat(1e6) })", "QuotaExceededError"),
            ("until((i) => { d.innerHTML = '<div>'.repeat(1e6) })", "QuotaExceededError"),
        ], 120);
    });
    visit_with(&l.w.client, &Navigation::to("http://a.test/page"), options(6), |p| {
        run(p, &[
            ("why = 'stopped'; const a = []; for (;;) a.push(new Array(1000).fill(1.5))", "stopped"),
            ("why = 'stopped'; const a = []; for (;;) a.push(new Uint8Array(1 << 24).fill(1))", "stopped"),
            ("why = 'stopped'; for (;;) {}", "stopped"),
            ("why = 'stopped'; (function f() { Promise.resolve().then(f) })()", "stopped"),
        ], 20);
        // More requests than may be under way.
        p.eval("let ok = 0; const refused = new Set(); b.onclick = () => { for (let i = 0; i < 1200; i++) fetch('/f').then(() => ok++, (e) => refused.add(e.message)) }; 0");
        l.w.outside.take();
        p.click("b");
        assert_eq!(p.eval("ok + [...refused].join()"), "1000Failed to fetch: too many requests at a time");
        assert_eq!(l.w.outside.take().len(), 1000);
    });
    visit(&l.w.client, &Navigation::to("http://a.test/page"), |p| {
        p.click("c");
        assert_eq!(p.eval("clicks"), "1");
    });
}

/// The parser cannot be stopped, so some documents are not even parsed.
#[test]
fn documents_that_explode_are_refused() {
    let open: String = (0..5000).map(|i| format!("<b id={i}>")).collect();
    let bomb = format!("<p>{open}</p>{}", "<p>x</p>".repeat(20_000));
    let w = world(move |_| html("", &bomb));
    let start = Instant::now();
    let error = Arrived::fetch(&w.client, &Navigation::to("http://a.test/"), SessionOptions::default()).err().unwrap();
    assert!(error.to_string().contains("too large"), "{error}");
    assert!(start.elapsed() < Duration::from_secs(5));
}

// ----- what the shell fetches by itself: fonts, pictures of style sheets, requests sent ahead -----

/// Every way for a style sheet or element to ask for a picture or a font from `host`.
fn decorated(host: &str) -> String {
    format!(
        "<style>@font-face{{font-family:F;src:url({host}/font.ttf)}} p{{font-family:F;background:url({host}/bg.png)}}
        .m{{mask-image:url({host}/mask.png);width:9px;height:9px;background:red}} li{{list-style-image:url({host}/list.png)}}
        .c::before{{content:url({host}/content.png)}}</style>
        <p>text<div class=m></div><ul><li>x</ul><div class=c>c</div><video poster={host}/poster.png></video><img src={host}/img.png>"
    )
}

const PICTURES: [&str; 6] = ["bg.png", "content.png", "img.png", "list.png", "mask.png", "poster.png"];

fn files(server: &Server) -> Vec<String> {
    let mut all: Vec<String> = server.take().iter().map(|r| r.url.rsplit('/').next().unwrap().to_owned()).collect();
    all.retain(|f| f.contains('.'));
    all.sort();
    all.dedup();
    all
}

#[test]
fn decorations_obey_the_policy() {
    let both: Vec<&str> = [&PICTURES[..2], &["font.ttf"], &PICTURES[2..]].concat();
    for (policy, fetched) in [
        ("img-src b.test; font-src b.test", &both[..]),
        ("img-src 'none'", &["font.ttf"]),
        ("font-src 'none'", &PICTURES),
        ("default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'", &[]),
    ] {
        // In the document, and inserted by a script long after the load.
        for inserted in [false, true] {
            let w = world(move |r| match r.url.rsplit('/').next() {
                Some("") => {
                    let body = if inserted { String::new() } else { decorated("http://b.test") };
                    html(&format!("content-security-policy: {policy}"), &format!("<body>{body}<script>0</script>"))
                }
                _ => open_to_all("image/png", ""),
            });
            visit(&w.client, &Navigation::to("http://a.test/"), |p| {
                if inserted {
                    let markup = decorated("http://b.test").replace('\n', " ");
                    p.eval(&format!("document.body.innerHTML = '{markup}'; 0"));
                    p.settle();
                }
            });
            assert_eq!(files(&w.outside), fetched, "{policy}, inserted: {inserted}");
        }
    }
}

#[test]
fn decorations_are_not_fetched_in_the_clear() {
    let (client, _secure, plain) = secure_world(|r| match r.url.rsplit('/').next() {
        Some("") => html("", &format!("{}<script>0</script>", decorated("http://b.test"))),
        _ => open_to_all("image/png", ""),
    });
    visit(&client, &Navigation::to("https://a.test/"), |p| {
        assert!(p.warned("mixed content"), "the font: {:?}", p.s.security().warnings());
        for file in PICTURES {
            assert!(p.warned(&format!("{file}: fetched over https")), "{file}: {:?}", p.s.security().warnings());
        }
    });
    assert!(plain.take().is_empty());
}

/// Counts the connections to a server that never answers.
fn silent() -> (SocketAddr, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (addr, count) = (listener.local_addr().unwrap(), Arc::new(Mutex::new(0)));
    let counter = count.clone();
    std::thread::spawn(move || listener.incoming().flatten().for_each(|_| *counter.lock().unwrap() += 1));
    (addr, count)
}

#[test]
fn announced_hosts_with_private_addresses_are_not_contacted() {
    let w = world(|r| match r.url.ends_with("/") {
        true => html(
            "",
            "<link rel=preconnect href=https://cdn.example.com><link rel=preconnect href=https://intra.example.com>
            <img src=http://inside.test/i.png>
            <link rel=preload as=font crossorigin href=http://inside.test/f.ttf>",
        ),
        false => open_to_all("image/png", ""),
    });
    let ((cdn, reached), (intra, private)) = (silent(), silent());
    let (page, inside) = (w.outside.addr, w.inside.addr);
    let client = Arc::new(Client::new(ClientConfig {
        cache_budget_bytes: 0,
        connect_timeout: Some(Duration::from_secs(1)),
        test_address_spaces: vec![(page, AddressSpace::Public), (cdn, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |host, _| {
            Some(vec![match host {
                "cdn.example.com" => cdn,
                "intra.example.com" => intra,
                "inside.test" => inside,
                _ => page,
            }])
        })),
        ..ClientConfig::default()
    }));
    visit(&client, &Navigation::to("http://a.test/"), |_| ());
    let end = Instant::now() + Duration::from_secs(5);
    while *reached.lock().unwrap() == 0 {
        assert!(Instant::now() < end, "the public host is connected to");
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(*private.lock().unwrap(), 0);
    assert!(w.inside.take().is_empty());
}

#[test]
fn requests_sent_ahead_carry_no_foreign_cookies() {
    let page = "<link rel=preload as=image href=http://b.test/pre.png><img src=http://b.test/i.png><img src=/own.png><script>0</script>";
    let w = world(move |r| match r.url.rsplit('/').next() {
        Some("set") => html("set-cookie: strict=1; SameSite=Strict\nset-cookie: lax=1; SameSite=Lax\nset-cookie: plain=1", ""),
        Some("") => html("", page),
        _ => open_to_all("image/png", ""),
    });
    for host in ["a", "b"] {
        visit(&w.client, &Navigation::to(&format!("http://{host}.test/set")), |_| ());
    }
    w.outside.take();
    visit(&w.client, &Navigation::to("http://a.test/"), |_| ());
    let seen = w.outside.take();
    let cookie = |file: &str| seen.iter().find(|r| r.url.ends_with(file)).map(|r| r.header("cookie").to_owned());
    assert_eq!(cookie("/own.png").as_deref(), Some("strict=1; lax=1; plain=1"));
    assert_eq!((cookie("/pre.png").as_deref(), cookie("/i.png").as_deref()), (Some("-"), Some("-")));
}

/// Files are sent for before the first script that blocks the parser runs, but
/// never against the policy of the header or of a `<meta>` before them.
#[test]
fn requests_sent_ahead_obey_the_policy() {
    let ask = "<link rel=preload as=image href=/pre.png><link rel=preload as=font crossorigin href=/pre.ttf><img src=/i.png><script src=/slow.js></script>";
    let meta = "<meta http-equiv=content-security-policy content=\"img-src 'none'; font-src 'none'\">";
    let all = ["i.png", "pre.png", "pre.ttf", "slow.js"];
    let cases = [("", "", &all[..]), ("img-src 'none'; font-src 'none'", "", &all[3..]), ("", meta, &all[3..])];
    for (policy, head, fetched) in cases {
        let w = world(move |r| match r.url.rsplit('/').next() {
            Some("") => html(&format!("content-security-policy: {policy}"), &format!("<title>t</title>{head}{ask}")),
            Some("slow.js") => {
                std::thread::sleep(Duration::from_millis(100));
                open_to_all("text/javascript", "")
            }
            _ => open_to_all("image/png", ""),
        });
        visit(&w.client, &Navigation::to("http://a.test/"), |_| ());
        assert_eq!(files(&w.outside), fetched, "{policy}{head}");
    }
}

/// The threads that sent requests ahead also serve what comes while they work.
#[test]
fn a_policy_of_a_script_binds_the_threads_that_were_ahead() {
    let add = "document.head.append(Object.assign(document.createElement('meta'), { httpEquiv: 'content-security-policy', content: \"img-src 'none'\" }));";
    let page = format!("<title>t</title><body><img src=/early.png><script>{add}</script><img src=/after.png>");
    let w = world(move |r| match r.url.rsplit('/').next() {
        Some("") => html("", &page),
        Some("early.png") => {
            std::thread::sleep(Duration::from_millis(500));
            open_to_all("image/png", "")
        }
        _ => open_to_all("image/png", ""),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        assert_eq!(files(&w.outside), ["early.png"]);
        for i in 0..3 {
            p.eval(&format!("document.body.append(Object.assign(new Image, {{ src: '/late{i}.png' }}));
                document.body.style.background = 'url(/bg{i}.png)'; 0"));
            // Long enough at rest for the page to give up threads.
            p.now += Duration::from_secs(60);
            p.settle();
        }
        assert_eq!(files(&w.outside), [] as [&str; 0]);
    });
}

/// Drawings in the document become pictures; nothing in them runs or is fetched.
const HOSTILE: &str = "<svg id=d width=80 height=80 viewBox='0 0 8 8' xmlns:xlink=http://www.w3.org/1999/xlink>
    <style>rect{fill:url(http://b.test/css.svg#a)}</style>
    <rect width=8 height=8 fill='url(http://b.test/fill.svg#a)' style='mask:url(http://b.test/mask.svg#m);filter:url(http://b.test/filter.svg#f)' />
    <image href=http://b.test/image.png width=8 height=8 /><image xlink:href=http://b.test/xlink.png width=8 height=8 />
    <image href=/own.png width=8 height=8 /><image href=file:///etc/hosts width=8 height=8 />
    <use href=http://b.test/use.svg#u /><use xlink:href=http://b.test/xuse.svg#u />
    <animate attributeName=href to=http://b.test/animate.png /><set attributeName=onclick to='hit(1)' />
    <foreignObject width=8 height=8><img src=data:x onerror='hit(2)'><iframe src=http://b.test/frame></iframe></foreignObject>
    <circle r=2 onload='hit(3)' onclick='hit(4)' /></svg>";

#[test]
fn drawings_cannot_reach_out() {
    // The `<style>` and `style` attributes in a drawing are those of the document,
    // so their masks and imports are requests of the page, under its policy.
    for (policy, of_the_page) in [
        ("script-src 'nonce-n'", &["mask.svg"][..]),
        ("script-src 'nonce-n'; img-src 'none'; style-src 'unsafe-inline'", &[]),
        ("connect-src *", &["mask.svg"]),
    ] {
        let w = world(move |r| match r.url.rsplit('/').next() {
            Some("") => html(
                &format!("content-security-policy: {policy}"),
                &format!("<title></title><script nonce=n>window.hits = []; window.hit = (n) => hits.push(n);</script><body>{HOSTILE}"),
            ),
            _ => open_to_all("image/svg+xml", "<svg xmlns='http://www.w3.org/2000/svg'><g id='a'/></svg>"),
        });
        visit(&w.client, &Navigation::to("http://a.test/"), |p| {
            // Drawn again, out of a changed document.
            p.eval("d.querySelector('circle').setAttribute('r', 3); 0");
            p.settle();
            let hits = p.eval("hits.join()");
            assert!(!hits.contains('1') && !hits.contains('4'), "{policy}: {hits}");
            if policy.starts_with("script") {
                assert_eq!(hits, "", "{policy}");
            }
        });
        let drawn = ["css.svg", "fill.svg", "filter.svg", "image.png", "xlink.png", "own.png", "use.svg", "xuse.svg", "animate.png"];
        let fetched = files(&w.outside);
        assert!(drawn.iter().all(|f| !fetched.contains(&f.to_string())), "{policy}: {fetched:?}");
        let pictures: Vec<_> = fetched.iter().filter(|f| *f != "frame").collect();
        assert_eq!(pictures, of_the_page, "{policy}");
        assert!(w.inside.take().is_empty());
    }
}

/// Changes of the document that only lay out a part of it again fetch and run
/// by the same rules.
#[test]
fn partial_layouts_obey_the_policy() {
    let blocks: String = (0..200).map(|i| format!("<div id=b{i}>block {i}</div>")).collect();
    let page = format!("<title></title><style>div{{height:20px}} .bad{{background:url(http://b.test/bad.png)}} .good{{background:url(/good.png)}}</style><body>{blocks}<script nonce=n>0</script>");
    let w = world(move |r| match r.url.rsplit('/').next() {
        Some("") => html("content-security-policy: img-src 'self'; script-src 'nonce-n' 'unsafe-eval'", &page),
        _ => open_to_all("image/png", ""),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        w.outside.take();
        p.eval("b3.className = 'bad'; 0");
        p.eval("b4.innerHTML = '<img src=http://b.test/x.png onerror=\"window.ran = 1\"><svg onload=\"window.ran = 1\"></svg>'; 0");
        p.eval("b5.style.height = '50px'; b5.style.maskImage = 'url(http://b.test/m.png)'; 0");
        p.eval("b6.className = 'good'; 0");
        assert_eq!(p.eval("b7.getBoundingClientRect().y - b5.getBoundingClientRect().y"), "70");
        assert_eq!(p.eval("typeof ran"), "undefined");
        assert_eq!(files(&w.outside), ["good.png"]);
    });
}

/// Behind a script that takes its time, style sheets, scripts and modules are
/// sent for on a guess. If that script adds a policy, none of it is used, also
/// not by elements that script makes for the same URL, and script learns nothing.
const GUESSED: &str = "<title>-</title><script src=/slow.js></script><link rel=stylesheet href=/a.css><link rel=modulepreload href=/m.js>
    <script src=/t.js nonce=x></script><script type=module src=/m.js></script><p id=p>x</p>
    <script nonce=n>
      const seen = [getComputedStyle(p).width === '7px'], ask = (tag, more) => new Promise(done => {
        const e = Object.assign(document.createElement(tag), more);
        e.onload = () => done('loaded'); e.onerror = () => done('refused'); document.head.append(e) });
      onload = async () => {
        seen.push(await ask('link', { rel: 'stylesheet', href: '/a.css' }));
        seen.push(getComputedStyle(p).width === '7px');
        seen.push(await ask('script', { type: 'module', src: '/m.js' }));
        seen.push(await import('/m.js').then(() => 'loaded', e => e.name));
        seen.push(performance.getEntriesByType('resource').map(e => e.name.split('/').pop()).join());
        document.title += ' ' + seen.join(' ') };
    </script>";
const ADD_POLICY: &str = "document.head.append(Object.assign(document.createElement('meta'), { httpEquiv: 'content-security-policy',
    content: \"script-src 'nonce-n'; style-src 'none'\" }));
    const early = Object.assign(document.createElement('link'), { rel: 'stylesheet', href: '/a.css' });
    early.onload = () => document.title += 'loaded'; early.onerror = () => document.title += 'refused'; document.head.append(early);";
const GUESSED_RESULT: &str = "-refused false refused false refused TypeError slow.js";

fn guessed(url: &str) -> (&'static str, &'static str) {
    match url.rsplit('/').next() {
        Some("") => ("text/html", GUESSED),
        Some("slow.js") => {
            // The others have arrived by then.
            std::thread::sleep(Duration::from_millis(200));
            ("text/javascript", ADD_POLICY)
        }
        Some("a.css") => ("text/css", "p { display: block; width: 7px }"),
        _ => ("text/javascript", "document.title += ' forbidden'"),
    }
}

/// Requests on a guess go where those of the elements would go, and with the
/// same cookies: not with those of another site, and not into a private network
/// from a public page.
const GUESSED_ELSEWHERE: &str = "<title>-</title><script src=/slow.js></script>
    <link rel=stylesheet href=http://b.test/b.css><script src=http://b.test/b.js></script><script src=/own.js></script>
    <link rel=stylesheet crossorigin href=http://www.a.test/anon.css><script crossorigin src=http://www.a.test/anon.js></script>
    <link rel=modulepreload href=http://www.a.test/anon.mjs><script src=http://www.a.test/same.js></script>
    <script src=http://me:secret@b.test/named.js></script>
    <link rel=stylesheet href=http://inside.test/i.css><script src=http://inside.test/i.js></script>
    <link rel=modulepreload href=http://inside.test/i.mjs><script src=/into.js></script><link rel=stylesheet href=/into.css>";

/// File names of requests with their cookies.
fn with_cookies<'a>(all: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<String> {
    let mut all: Vec<_> = all.map(|(url, cookie)| format!("{} {cookie}", url.rsplit('/').next().unwrap())).collect();
    all.sort();
    all
}

const GUESSED_COOKIES: [&str; 10] = [
    " strict=1; plain=1", "anon.css -", "anon.js -", "anon.mjs -", "b.css -", "b.js -", "into.css strict=1; plain=1",
    "into.js strict=1; plain=1", "own.js strict=1; plain=1", "same.js strict=1; plain=1",
];

#[test]
fn what_was_guessed_and_then_forbidden_is_not_used() {
    let w = world(|r| {
        let (kind, body) = guessed(&r.url);
        (200, format!("content-type: {kind}"), body.into())
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        let end = Instant::now() + Duration::from_secs(5);
        while p.eval("document.title.split(' ').length") == "1" && Instant::now() < end {}
        assert_eq!(p.eval("document.title"), GUESSED_RESULT);
    });
    assert_eq!(files(&w.outside), ["a.css", "m.js", "slow.js", "t.js"]);
}

#[test]
fn guesses_have_no_more_rights_than_elements() {
    let w = world(|r| {
        let file = r.url.rsplit('/').next().unwrap_or("");
        let domain = if r.url.contains("a.test") { "a.test" } else { "b.test" };
        match file {
            "set" => html(&format!("set-cookie: strict=1; SameSite=Strict; Domain={domain}\nset-cookie: plain=1; Domain={domain}"), ""),
            "" => html("", GUESSED_ELSEWHERE),
            "slow.js" => {
                std::thread::sleep(Duration::from_millis(300));
                open_to_all("text/javascript", "document.title = [...document.scripts].length")
            }
            "into.js" | "into.css" => (302, format!("location: http://inside.test/{file}"), String::new()),
            _ => open_to_all(if file.ends_with("css") { "text/css" } else { "text/javascript" }, ""),
        }
    });
    for url in ["http://a.test/set", "http://b.test/set"] {
        visit(&w.client, &Navigation::to(url), |_| ());
    }
    w.outside.take();
    visit(&w.client, &Navigation::to("http://a.test/"), |p| assert_eq!(p.eval("document.title"), "1"));
    let seen = w.outside.take();
    let all = with_cookies(seen.iter().filter(|r| !r.url.ends_with("slow.js")).map(|r| (&*r.url, r.header("cookie"))));
    assert_eq!(all, GUESSED_COOKIES);
    assert!(seen.iter().all(|r| r.header("authorization") == "-") && w.inside.take().is_empty());
}

// ----- frames -----

/// Writes down the messages that a page gets.
const HEAR: &str = "<script>const heard = []; onmessage = e => heard.push(e.origin + ' ' + e.data)</script>";

/// What a frame sends to the page around it.
fn tells(what: &str) -> String {
    format!("<script>const tell = (t) => top.postMessage(t, '*'); {what}</script>")
}

impl Page<'_> {
    /// Asks until the answer is `want`, as frames have threads of their own.
    fn until(&mut self, js: &str, want: &str) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let got = self.eval(js);
            if got == want {
                return;
            }
            assert!(Instant::now() < end, "{js}: {got} instead of {want}; {:?}", self.s.security().warnings());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn hears(&mut self, want: &str) {
        self.until("heard.sort().join('; ')", want);
    }

    /// Gives frames the time to do what they should not.
    fn linger(&mut self) {
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(10));
            self.settle();
        }
    }
}

/// A page at `a.test` with `headers` and `body`, and what others answer.
fn framing(headers: &'static str, body: &str, rest: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> World {
    let page = format!("{HEAR}{body}");
    world(move |r| match r.url.as_str() {
        "http://a.test/" => html(headers, &page),
        _ => rest(r),
    })
}

#[test]
fn frames_go_only_where_the_policy_lets_them() {
    let w = framing(
        "content-security-policy: frame-src b.test",
        "<iframe src=http://b.test/ok></iframe><iframe src=http://c.test/no></iframe>
         <iframe src=http://b.test/go></iframe><iframe src='data:text/html,no'></iframe><iframe name=late></iframe>",
        |r| match r.url.as_str() {
            "http://b.test/go" => (302, "location: http://c.test/no".into(), String::new()),
            _ => html("", &tells("tell(location.href)")),
        },
    );
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.hears("http://b.test http://b.test/ok");
        p.eval("late.location = 'http://c.test/no'; 0");
        p.linger();
        assert_eq!(w.outside.urls(), ["GET http://a.test/", "GET http://b.test/go", "GET http://b.test/ok"]);
        assert!(p.warned("frame-src"), "{:?}", p.s.security().warnings());
        // `load` comes for those too, so that nobody learns which it was.
        assert_eq!(p.eval("document.readyState"), "complete");
    });
}

#[test]
fn documents_decide_who_may_frame_them() {
    let frame = |host: &str, header: &str| {
        let header = header.replace(' ', "%20");
        format!("<iframe src=\"http://{host}/?{header}\"></iframe>")
    };
    let policy = |list: &str| format!("content-security-policy: frame-ancestors {list}");
    let body = [
        frame("a.test", "x-frame-options: DENY"),
        frame("a.test", "x-frame-options: sameorigin"),
        frame("b.test", "x-frame-options: SAMEORIGIN"),
        frame("b.test", "x-frame-options: nonsense"),
        frame("b.test", &policy("'none'")),
        frame("b.test", &policy("'self'")),
        frame("b.test", &policy("a.test")),
        // The policy decides if there is one.
        frame("c.test", &format!("{}|x-frame-options: DENY", policy("http://a.test"))),
        frame("c.test", "nest"),
    ];
    let w = framing("", &body.concat(), |r| {
        let query = r.url.split_once('?').map_or("", |q| q.1).replace("%20", " ").replace("%27", "'");
        let own = tells("tell(decodeURIComponent(location.search.slice(1)))");
        match query.as_str() {
            // Everyone around counts, not only the closest.
            "nest" => html("", "<iframe src='/?content-security-policy: frame-ancestors c.test'></iframe>
                <iframe src='/?content-security-policy: frame-ancestors c.test a.test'></iframe>"),
            _ => html(&query.replace('|', "\n"), &own),
        }
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.hears(
            "http://a.test x-frame-options: sameorigin; http://b.test content-security-policy: frame-ancestors a.test; \
             http://b.test x-frame-options: nonsense; \
             http://c.test content-security-policy: frame-ancestors c.test a.test; \
             http://c.test content-security-policy: frame-ancestors http://a.test|x-frame-options: DENY",
        );
        p.linger();
        assert_eq!(p.eval("heard.length"), "5");
    });
}

#[test]
fn sandboxed_frames() {
    let frame = |flags: &str| format!("<iframe sandbox='{flags}' src='/in?{}'></iframe>", flags.replace(' ', "+"));
    let body = ["", "allow-scripts", "allow-scripts allow-same-origin", "allow-scripts allow-forms"].map(frame).concat();
    let w = framing("set-cookie: c=1", &body, |r| {
        let own = "let cookie; try { cookie = document.cookie } catch { cookie = 'refused' }
            tell(location.search + ' ' + cookie);
            try { top.location = '/away' } catch {} open('/tab');
            const f = document.createElement('form'); f.action = '/form'; document.documentElement.append(f); f.submit();";
        match r.url.as_str() {
            "http://a.test/form?" => html("", &tells("tell('form')")),
            _ => html("", &tells(own)),
        }
    });
    let options = SessionOptions { script_cookies: Some(w.jar.clone()), ..SessionOptions::default() };
    visit_with(&w.client, &Navigation::to("http://a.test/"), options, |p| {
        p.until("heard.length", "4");
        let heard = p.eval("heard.sort().join('; ')");
        // Without an origin of its own, it has no cookies either.
        assert!(heard.contains("http://a.test ?allow-scripts+allow-same-origin c=1"), "{heard}");
        assert!(heard.contains("null ?allow-scripts ") && !heard.contains("null ?allow-scripts c=1"), "{heard}");
        assert!(heard.contains("null form"), "{heard}");
        p.linger();
        assert_eq!(p.eval("heard.length"), "4");
        assert!(p.leaves().is_none(), "neither the page nor a new tab");
        assert_eq!(w.outside.urls().iter().filter(|u| u.contains("form?")).count(), 1);
    });
}

#[test]
fn frames_and_the_private_network() {
    let w = framing(
        "",
        "<iframe src=http://inside.test/></iframe><iframe src=http://b.test/go></iframe>
         <iframe src=file:///etc/hosts></iframe><iframe src=http://b.test/ok></iframe>",
        |r| match r.url.as_str() {
            "http://b.test/go" => (302, "location: http://inside.test/".into(), String::new()),
            _ => html("", &tells("tell('here')")),
        },
    );
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.hears("http://b.test here");
        p.linger();
        assert_eq!(p.eval("heard.length"), "1");
        assert!(w.inside.take().is_empty());
        let told = |u: &Update| matches!(u, Update::Console(t) if t.contains("private network"));
        assert_eq!(p.updates.iter().filter(|u| told(u)).count(), 2, "{:?}", p.updates);
    });
}

#[test]
fn third_parties_have_cookies_of_their_own_for_each_site() {
    let w = framing("", "<iframe id=f src=http://b.test/frame></iframe>", |r| {
        let set = "set-cookie: seen=1; SameSite=None; Secure\nset-cookie: plain=1";
        match r.url.rsplit('/').next() {
            Some("frame") => html(set, &tells("tell('[' + document.cookie + ']'); fetch('/data')")),
            Some("top") => html("set-cookie: own=1", ""),
            _ => open_to_all("text/plain", ""),
        }
    });
    visit(&w.client, &Navigation::to("http://b.test/top"), |_| ());
    w.outside.take();
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.until("heard.length", "1");
        p.eval("f.src = 'http://b.test/frame'; heard.length = 0");
        p.until("heard.length", "1");
        p.linger();
        let seen = w.outside.take();
        let sent: Vec<_> = seen.iter().filter(|r| r.url.contains("b.test")).map(|r| r.header("cookie")).collect();
        assert!(sent.len() >= 4 && sent.iter().all(|c| !c.contains("own")), "{sent:?}");
    });
    // Nor does the site see later what it has set there.
    visit(&w.client, &Navigation::to("http://b.test/top"), |_| ());
    assert_eq!(w.outside.take()[0].header("cookie"), "own=1");
}

#[test]
fn frames_and_the_page_around_them() {
    let w = framing("", "<iframe id=f src=http://b.test/></iframe><button id=b>b</button>", |r| match r.url.as_str() {
        "http://b.test/" => html(
            "",
            &tells(
                "const refused = [];
                 for (const [n, f] of Object.entries({
                   document: () => top.document, href: () => top.location.href, write: () => { top.x = 1 },
                   key: () => top.heard, proto: () => Object.setPrototypeOf(top, {}),
                 })) try { if (f() === undefined) refused.push('got ' + n) } catch (e) { refused.push(e.name) }
                 tell(refused.join());
                 top.postMessage('for a', 'http://a.test'); top.postMessage('for c', 'http://c.test'); top.postMessage('own', '/');
                 onmessage = e => { if (e.data === 'go') top.location = 'http://c.test/'; else tell('got ' + e.data + ' of ' + e.origin) };
                 tell('ready')",
            ),
        ),
        _ => html("", ""),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.until("heard.includes('http://b.test ready')", "true");
        let heard = p.eval("heard.join('; ')");
        assert!(heard.starts_with("http://b.test SecurityError,SecurityError,SecurityError,SecurityError"), "{heard}");
        assert!(heard.contains("for a") && !heard.contains("for c") && !heard.contains("own"), "{heard}");
        // The same the other way round.
        p.eval("heard.length = 0; f.contentWindow.postMessage('x', 'http://c.test'); f.contentWindow.postMessage('y', 'http://b.test'); 0");
        p.hears("http://b.test got y of http://a.test");
        assert_eq!(p.eval("String(f.contentDocument)"), "null");
        // It leads the page elsewhere only if the user does something there.
        p.eval("f.contentWindow.postMessage('go', '*'); 0");
        p.linger();
        assert!(p.leaves().is_none());
        p.click("f");
        p.eval("f.contentWindow.postMessage('go', '*'); 0");
        p.linger();
        assert_eq!(p.leaves().map(|to| to.url), Some("http://c.test/".into()));
    });
}

/// What a document can say about the one around it.
const REACHES: &str = "const reaches = () => { try { return parent.document === null ? 'none' : 'in ' + parent.document.title } catch (e) { return e.name } };
    const can = () => { const f = (() => { try { return frameElement } catch (e) { return 1 } })(); return reaches() + ' ' + (f === null ? 'null' : 'element') };";

/// A frame gets into the engine of the page by its origin only, however it got
/// that far, and out of it with the next document.
#[test]
fn frames_change_sides_by_origin() {
    let w = framing("", "<title>top</title><iframe id=f name=n></iframe>", |r| {
        let own = tells(&format!("{REACHES} tell(location.pathname + ' ' + can())"));
        match r.url.as_str() {
            "http://a.test/to-b" => (302, "location: http://b.test/b".into(), String::new()),
            "http://b.test/to-a" => (302, "location: http://a.test/a".into(), String::new()),
            "http://a.test/round" => (302, "location: http://b.test/to-a".into(), String::new()),
            "http://a.test/boxed" => html("content-security-policy: sandbox allow-scripts", &own),
            "http://a.test/kept" => html("content-security-policy: sandbox allow-scripts allow-same-origin", &own),
            _ => html("", &own),
        }
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        let near = |path: &str| format!("http://a.test {path} in top element");
        let far = |origin: &str, path: &str| format!("{origin} {path} SecurityError null");
        for (to, want) in [
            ("/a", near("/a")),
            ("http://b.test/b", far("http://b.test", "/b")),
            ("/a", near("/a")),
            // The end of all redirects counts.
            ("/to-b", far("http://b.test", "/b")),
            ("http://b.test/to-a", near("/a")),
            ("/round", near("/a")),
            // The policy of the document takes its origin away.
            ("/boxed", far("null", "/boxed")),
            ("/kept", near("/kept")),
            // The same host is not the same origin.
            ("http://a.test:81/", far("http://a.test:81", "/")),
            ("/a", near("/a")),
        ] {
            for how in ["f.src = ", "n.location = "] {
                p.eval(&format!("heard.length = 0; {how}'{to}'; 0"));
                p.hears(&want);
            }
        }
        // Once it is elsewhere, the page has no way to it either.
        p.eval("f.src = 'http://b.test/b'; heard.length = 0; var doc = f.contentDocument; 0");
        p.hears(&far("http://b.test", "/b"));
        assert_eq!(p.eval("[f.contentDocument, (() => { try { return n.tell } catch (e) { return e.name } })()].join()"), ",SecurityError");
    });
}

/// Documents without a URL of their own have the origin of who has made them.
#[test]
fn inherited_origins() {
    let own = tells(&format!("{REACHES} tell(document.URL.slice(0, 12) + ' ' + can())"));
    let quoted = own.replace('&', "&amp;").replace('"', "&quot;");
    let body = format!(
        "<title>top</title><iframe srcdoc=\"{quoted}\"></iframe><iframe sandbox=allow-scripts srcdoc=\"{quoted}\"></iframe>
         <iframe sandbox='allow-scripts allow-same-origin' srcdoc=\"{quoted}\"></iframe>
         <iframe src=\"data:text/html,{quoted}\"></iframe><iframe src=http://b.test/></iframe>"
    );
    let nest = format!("<title>b</title><iframe srcdoc=\"{quoted}\"></iframe><iframe src=http://a.test/in></iframe>");
    let inner = own.clone();
    let w = framing("", Box::leak(body.into_boxed_str()), move |r| match r.url.as_str() {
        "http://b.test/" => html("", &nest),
        _ => html("", &inner),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.until("heard.length", "6");
        assert_eq!(
            p.eval("heard.sort().join('; ')"),
            // The third is in a frame of `b.test`: the page is of its
            // origin, but not the document around it.
            "http://a.test about:srcdoc in top element; http://a.test about:srcdoc in top element; \
             http://a.test http://a.tes SecurityError null; http://b.test about:srcdoc in b element; \
             null about:srcdoc SecurityError null; null data:text/ht SecurityError null"
        );
        // One that is sandboxed stays out, with whatever it is led to.
        p.eval("const s = document.querySelectorAll('iframe')[1]; heard.length = 0; s.removeAttribute('srcdoc'); s.src = '/in'; 0");
        p.hears("null http://a.tes SecurityError null");
        // The flags count for the next document.
        p.eval("heard.length = 0; s.removeAttribute('sandbox'); s.src = '/in?2'; 0");
        p.hears("http://a.test http://a.tes in top element");
        p.eval("heard.length = 0; s.sandbox = 'allow-scripts'; 0");
        assert_eq!(p.eval("s.contentDocument !== null"), "true");
        p.eval("s.src = '/in?3'; 0");
        p.hears("null http://a.tes SecurityError null");
        assert_eq!(p.eval("String(s.contentDocument)"), "null");
    });
}

/// A document of the page's origin leads its frame to another one, and leaves
/// all behind that could be of use there.
#[test]
fn a_hostile_frame_cannot_stay() {
    let w = framing("", "<title>top</title><iframe id=f name=n src=/bait></iframe>", |r| {
        match r.url.as_str() {
            "http://a.test/bait" => html(
                "",
                &tells(
                    "parent.left = window; window.open = null; Object.prototype.trap = 'of a'; Array.prototype.at = () => 'of a';
                     addEventListener('message', () => tell('old one')); setTimeout(() => tell('timer'), 200);
                     onpagehide = () => { setTimeout(() => tell('timer after'), 0); fetch('/late') };
                     name = 'n'; location = 'http://b.test/evil'",
                ),
            ),
            "http://b.test/evil" => html(
                "",
                &tells(&format!(
                    "{REACHES} let got = [];
                     for (const [n, f] of Object.entries({{
                       top: () => top.document, own: () => parent.left, frame: () => frameElement.ownerDocument, opener: () => opener.document,
                       script: () => {{ top.location = 'javascript:heard.push(\"in\")' }}, eval: () => parent.eval('1'), func: () => parent.Function('return document')(),
                       named: () => open('javascript:document.title', '_parent').document, siblings: () => top.frames[0].parent.document,
                     }})) try {{ if (f()) got.push(n) }} catch {{}}
                     const inner = document.createElement('iframe'); document.documentElement.append(inner);
                     inner.src = 'javascript:parent.tell(\"js \" + document.domain)';
                     const blank = document.createElement('iframe'); document.documentElement.append(blank);
                     try {{ if (blank.contentWindow.parent.parent.document) got.push('blank') }} catch {{}}
                     tell(got + ' ' + {{}}.trap + ' ' + ['x', 'y'].at(1) + ' ' + can() + ' ' + (blank.contentDocument !== null));"
                )),
            ),
            _ => html("", ""),
        }
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.until("heard.some(h => h.startsWith('http://b.test '))", "true");
        p.linger();
        let heard = p.eval("heard.filter(h => !h.includes('js ')).join('; ')");
        assert_eq!(heard, "http://b.test  undefined y SecurityError null true");
        assert!(!p.eval("heard.join()").contains("a.test"), "a javascript: URL has the origin of its own page at most");
        assert_eq!(p.eval("n.postMessage('x', '*'); (() => { try { return String(n.trap) } catch (e) { return e.name } })()"), "SecurityError");
        // What the page still has of the old one is the old one.
        assert_ne!(p.eval("(() => { try { return String(left.document.URL) } catch (e) { return e.name } })()"), "http://b.test/evil");
        assert_eq!(p.eval("document.title"), "top");
        assert!(p.leaves().is_none());
    });
}

#[test]
fn frames_of_secure_pages_are_secure() {
    let page = format!("{HEAR}<iframe src=http://b.test/></iframe><iframe src=/></iframe>
        <iframe srcdoc='<iframe src=http://c.test/></iframe>'></iframe><iframe src=/in></iframe>");
    let (client, secure, plain) = secure_world(move |r| match r.url.rsplit('/').next() {
        Some("in") => html("", &tells("tell(isSecureContext)")),
        _ if r.header("sec-fetch-dest") == "iframe" => html("", &tells("tell('itself')")),
        _ => html("", &page),
    });
    visit(&client, &Navigation::to("https://a.test/"), |p| {
        p.until("heard.length > 0", "true");
        p.linger();
        assert!(p.warned("mixed content"), "{:?}", p.s.security().warnings());
        assert!(plain.take().is_empty(), "nothing went out in the clear");
        assert!(p.eval("heard.join('; ')").contains("https://a.test true"));
    });
    assert!(secure.urls().contains(&"GET https://a.test/in".to_owned()));
}

#[test]
fn an_opaque_https_parent_still_has_a_secure_transport() {
    let (client, _secure, _plain) = secure_world(|r| match r.url.rsplit('/').next() {
        Some("box") => html("", "<iframe src=/child></iframe>"),
        Some("child") => html("", &tells("tell([isSecureContext, typeof Credential, ...location.ancestorOrigins].join())")),
        _ => html("", &format!("{HEAR}<iframe sandbox=allow-scripts src=/box></iframe>")),
    });
    visit(&client, &Navigation::to("https://a.test/"), |p| {
        p.until("heard.join()", "null true,function,null,https://a.test");
    });
}

// ----- Early Hints -----

#[test]
fn what_is_announced_early_is_here_early() {
    let links = "link: </own.js>; rel=preload; as=script, <http://b.test/b.css>; rel=preload; as=style\n\
        link: <http://b.test/unused.css>; rel=preload; as=style, <http://inside.test/i.js>; rel=preload; as=script\n\
        link: </refused.js>; rel=preload; as=script, <http://c.test/no.js>; rel=preload; as=script\n\
        content-security-policy: script-src 'self' inside.test";
    let page = "<body><script>document.cookie = 'late=1'</script><link rel=stylesheet href=http://b.test/b.css><script src=/own.js></script>
        <script src=/refused.js></script>";
    let first = Arc::new(Mutex::new(Vec::new()));
    let order = first.clone();
    let start = Instant::now();
    let w = world(move |r| {
        order.lock().unwrap().push((r.url.clone(), start.elapsed()));
        match r.url.rsplit('/').next() {
            // The rules of the document are stricter than those of the hint.
            Some("") => html(&format!("{links}\n--\ncontent-type: text/html\ncontent-security-policy: script-src 'unsafe-inline' a.test/own.js"), page),
            Some(f) if f.ends_with("css") => open_to_all("text/css", "body { color: rgb(1, 2, 3) }"),
            _ => open_to_all("text/javascript", "window.ran = (window.ran ?? '') + document.currentScript.src"),
        }
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        assert_eq!(p.eval("window.ran + getComputedStyle(document.body).color"), "http://a.test/own.jsrgb(1, 2, 3)");
        assert!(p.warned("refused.js"));
    });
    let urls = w.outside.urls();
    let want = ["http://a.test/", "http://a.test/own.js", "http://a.test/refused.js", "http://b.test/b.css", "http://b.test/unused.css"];
    assert_eq!(urls, want.map(|u| format!("GET {u}")), "each once");
    assert!(w.inside.take().is_empty());
    let first = first.lock().unwrap();
    let at = |url: &str| first.iter().find(|(u, _)| u == url).unwrap().1;
    assert!(at("http://a.test/own.js") < at("http://a.test/") + Duration::from_millis(150), "{first:?}");
}

/// Script sees when the page was loaded, and of other origins only what they
/// let it see.
#[test]
fn times_of_requests() {
    let page = "<body>text<script>
        const all = []; new PerformanceObserver(l => all.push(...l.getEntries().map(e => e.name))).observe({ type: 'resource', buffered: true });
        const of = (type) => performance.getEntriesByType(type);
        const show = (e) => [e.name, e.initiatorType, e.responseStatus, e.decodedBodySize, e.nextHopProtocol, e.requestStart > 0, e.responseEnd >= e.startTime].join(' ');
        </script><script src=/a.js></script><script src=http://b.test/closed.js></script><script src=http://b.test/open.js></script>";
    let w = world(move |r| match r.url.as_str() {
        "http://a.test/" => html("", page),
        "http://b.test/open.js" => (200, "content-type: text/javascript\ntiming-allow-origin: http://a.test".into(), "1".into()),
        _ => (200, "content-type: text/javascript".into(), "1".into()),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        let want = "http://a.test/a.js script 200 1 http/1.1 true true, http://b.test/closed.js script 0 0  false true, http://b.test/open.js script 200 1 http/1.1 true true";
        assert_eq!(p.eval("of('resource').map(show).sort().join(', ')"), want);
        assert_eq!(p.eval("all.length"), "3");
        assert_eq!(
            p.eval("(([n]) => [of('navigation').length, n.name, n.responseStatus, n.startTime, n.responseStart > 0, n.loadEventEnd > n.responseStart].join())(of('navigation'))"),
            "1,http://a.test/,200,0,true,true"
        );
        assert_eq!(p.eval("of('paint').map(e => e.name).join()"), "first-paint,first-contentful-paint");
        assert_eq!(p.eval("performance.timing.responseStart >= performance.timing.navigationStart"), "true");
    });
}

/// `<meta http-equiv=refresh>` leads a document elsewhere without a script:
/// where any other navigation of it may lead, and not out of a sandbox that has
/// no scripts.
#[test]
fn pages_that_lead_elsewhere_by_themselves() {
    let to = |url: &str| format!("<meta http-equiv=Refresh content=\"0; url='{url}'\">");
    let w = world(move |r| match r.url.as_str() {
        "http://a.test/" => html("", &to("/next")),
        "http://a.test/boxed" => html("content-security-policy: sandbox", &to("/next")),
        "http://a.test/script" => html("", &to("javascript:alert(1)")),
        "http://a.test/file" => html("", &to("file:///etc/hosts")),
        "http://a.test/data" => html("", &to("data:text/html,x")),
        "http://a.test/hidden" => html("", &format!("<noscript>{}</noscript>", to("/next"))),
        "http://a.test/self" => html("", "<meta http-equiv=refresh content=0>"),
        _ => html("", "there"),
    });
    let leads = |url: &str| {
        visit(&w.client, &Navigation::to(url), |p| {
            p.linger();
            p.updates.iter().find_map(|u| match u {
                Update::Navigate { to, new_tab, replace } => {
                    assert!(*replace && !*new_tab && to.touched.is_none() && to.initiator.is_some());
                    Some(to.url.to_string())
                }
                _ => None,
            })
        })
    };
    assert_eq!(leads("http://a.test/").as_deref(), Some("http://a.test/next"));
    for refused in ["boxed", "script", "file", "data", "hidden"] {
        assert_eq!(leads(&format!("http://a.test/{refused}")), None, "{refused}");
    }
    // Not at once, or it would never stop.
    assert_eq!(leads("http://a.test/self"), None);
}

#[test]
fn frames_that_lead_elsewhere_by_themselves() {
    let policy = "content-security-policy: frame-src http://a.test http://b.test";
    let body = "<iframe src=http://b.test/go></iframe><iframe sandbox src=http://b.test/boxed></iframe>
        <iframe sandbox=allow-scripts src=http://b.test/scripts></iframe><iframe src=http://b.test/out></iframe>";
    let w = framing(policy, body, |r| {
        let lead = |to: &str| html("", &format!("<meta http-equiv=refresh content='0;url={to}'>"));
        match r.url.as_str() {
            "http://b.test/go" => lead("/one"),
            "http://b.test/boxed" => lead("/two"),
            "http://b.test/scripts" => lead("/three"),
            "http://b.test/out" => lead("http://c.test/four"),
            _ => html("", "there"),
        }
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.linger();
        let seen = w.outside.urls();
        let asked = |url: &str| seen.iter().any(|u| u.strip_prefix("GET ") == Some(url));
        assert!(asked("http://b.test/one") && asked("http://b.test/three"), "{seen:?}");
        assert!(!asked("http://b.test/two") && !asked("http://c.test/four"), "{seen:?}");
        assert!(p.leaves().is_none(), "the page itself stays");
    });
}

/// Pictures behind a script wait for it, but their hosts are connected to:
/// if the policies allow them, and to none with a private address.
#[test]
fn hosts_of_pictures_behind_a_script() {
    for (policy, own) in [("", true), ("content-security-policy: img-src https://other.example.com", false)] {
        let w = world(move |r| match r.url.ends_with("/") {
            true => html(policy, "<script src=/slow.js></script><img src=https://cdn.example.com/i.png><img src=https://intra.example.com/i.png><img src=https://other.example.com/i.png>"),
            false => open_to_all("text/javascript", "document.querySelectorAll('img').forEach(i => i.remove())"),
        });
        let ((cdn, reached), (intra, private), (other, allowed)) = (silent(), silent(), silent());
        let page = w.outside.addr;
        let public = |a| (a, AddressSpace::Public);
        let client = Arc::new(Client::new(ClientConfig {
            cache_budget_bytes: 0,
            connect_timeout: Some(Duration::from_secs(1)),
            test_address_spaces: vec![public(page), public(cdn), public(other)],
            test_resolver: Some(Arc::new(move |host, _| {
                Some(vec![match host {
                    "cdn.example.com" => cdn,
                    "intra.example.com" => intra,
                    "other.example.com" => other,
                    _ => page,
                }])
            })),
            ..ClientConfig::default()
        }));
        visit(&client, &Navigation::to("http://a.test/"), |_| ());
        let end = Instant::now() + Duration::from_secs(5);
        while *allowed.lock().unwrap() == 0 {
            assert!(Instant::now() < end, "the public host is connected to");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!((*reached.lock().unwrap() > 0, *private.lock().unwrap()), (own, 0), "{policy}");
    }
}

/// No server has sent a `data:` document, so it has the policies of the document
/// around it. A frame cannot lead itself there.
#[test]
fn data_frames_have_the_policies_of_the_page() {
    let probe = |name: &str| format!("data:text/html,<body onload=\"parent.postMessage('{name} ran', '*')\"><script>parent.postMessage('{name} ran', '*')</script><img src=http://c.test/{name}.png>");
    let strict = "content-security-policy: script-src 'nonce-n'; img-src 'none'; frame-src data: b.test";
    let page = format!("<script nonce=n>const heard = []; onmessage = (e) => heard.push(e.data);</script><iframe id=f src=\"{}\"></iframe>", probe("own").replace('"', "&quot;"));
    let plain = format!("<script>const heard = []; onmessage = (e) => heard.push(e.data);</script><iframe id=f src=\"{}\"></iframe>", probe("free").replace('"', "&quot;"));
    let w = world(move |r| match r.url.rsplit('/').next() {
        Some("strict") => html(strict, &page),
        Some("plain") => html("", &plain),
        _ => (200, "content-type: image/png".into(), String::new()),
    });
    for (at, name, runs) in [("strict", "own", false), ("plain", "free", true)] {
        visit(&w.client, &Navigation::to(format!("http://a.test/{at}")), |p| {
            for _ in 0..30 {
                std::thread::sleep(Duration::from_millis(20));
                p.settle();
            }
            let want = if runs { format!("{name} ran,{name} ran") } else { String::new() };
            assert_eq!(p.eval("heard.join()"), want, "{at}");
            let png = w.outside.urls().iter().any(|u| u.contains(&format!("{name}.png")));
            assert_eq!(png, runs, "{at}");
        });
    }
}

/// Writes down `securitypolicyviolation`.
const VIOLATIONS: &str = "<script nonce=n>const heard = []; document.addEventListener('securitypolicyviolation', (e) =>
    heard.push([e.effectiveDirective, e.blockedURI, e.disposition, e.sample].join(' ').trim()));
    const add = (tag, attrs, text = '') => { const e = document.createElement(tag); Object.assign(e, attrs); e.append(text); document.body.append(e); return e };</script>";

#[test]
fn pages_hear_of_violations() {
    let policy = "content-security-policy: script-src 'nonce-n' 'report-sample'; style-src 'none'; img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-src 'none'; worker-src 'none'; font-src 'none'";
    let body = format!("{VIOLATIONS}<body><p id=p onclick=\"early()\">p</p><style>p {{ color: red }}</style><form id=f action=http://me:pw@b.test/pay#x><button id=b>b</button></form>");
    let w = world(move |r| match r.url.rsplit('/').next() {
        Some("") => html(policy, &body),
        Some("go") => (302, "location: http://c.test/secret?token=1".into(), String::new()),
        _ => open_to_all("text/plain", ""),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        let heard = |p: &mut Page, js: &str| {
            p.eval(&format!("{js}; 0"));
            for _ in 0..5 {
                std::thread::sleep(Duration::from_millis(10));
                p.settle();
            }
            p.eval("heard.splice(0).sort().join('; ')")
        };
        assert_eq!(heard(p, "0"), "script-src-attr inline enforce early(); style-src-elem inline enforce");
        assert_eq!(heard(p, "add('script', {}, 'x'.repeat(50))"), format!("script-src-elem inline enforce {}", "x".repeat(40)));
        assert_eq!(heard(p, "add('script', { src: 'http://b.test/s.js#frag' })"), "script-src-elem http://b.test/s.js enforce");
        assert_eq!(heard(p, "p.setAttribute('style', 'color: red')"), "style-src-attr inline enforce");
        assert_eq!(heard(p, "add('img', { src: 'data:image/png,secret' })"), "img-src data enforce");
        assert_eq!(heard(p, "add('iframe', { src: 'http://b.test/f' })"), "frame-src http://b.test/f enforce");
        assert_eq!(heard(p, "try { new Worker('/w.js').onerror = () => 0 } catch {}"), "worker-src http://a.test/w.js enforce");
        assert_eq!(heard(p, "fetch('http://b.test/x').catch(() => 0)"), "connect-src http://b.test/x enforce");
        // The address that it was led to is not told, and neither that there is one.
        assert_eq!(heard(p, "fetch('/go').catch(() => 0)"), "connect-src http://a.test/go enforce");
        assert_eq!(heard(p, "add('img', { src: '/go' })"), "img-src http://a.test/go enforce");
        assert_eq!(heard(p, "try { (0, window.eval)('1 + 1') } catch {}"), "script-src eval enforce 1 + 1");
        assert_eq!(heard(p, "document.head.append(Object.assign(document.createElement('base'), { href: 'http://b.test/' }))"), "base-uri inline enforce");
        p.click("b");
        assert_eq!(heard(p, "0"), "form-action http://b.test/pay? enforce");
        assert_eq!(p.eval("new Promise((r) => { document.onsecuritypolicyviolation = 0; document.addEventListener('securitypolicyviolation', (e) => window.last = [e.documentURI, e.statusCode, e.bubbles, e.target === document, e.originalPolicy.startsWith('script-src'), e.sourceFile, e.lineNumber].join()); r() }); 0"), "0");
        heard(p, "add('img', { src: 'http://b.test/last' })");
        assert_eq!(p.eval("last"), "http://a.test/,200,true,true,true,,0");
    });
}

/// Each policy is told on its own, and a page that causes more of them while it
/// hears of one does not stop the browser.
#[test]
fn violations_of_several_policies() {
    let policies = "content-security-policy: img-src 'none', img-src b.test\ncontent-security-policy-report-only: img-src 'none'; connect-src 'none'";
    let w = world(move |r| match r.url.rsplit('/').next() {
        Some("") => html(policies, &format!("{VIOLATIONS}<body>")),
        _ => open_to_all("text/plain", "ok"),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.eval("add('img', { src: '/i' }); fetch('/x').then(() => heard.push('fetched')); 0");
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(10));
            p.settle();
        }
        assert_eq!(
            p.eval("heard.sort().join('; ')"),
            "connect-src http://a.test/x report; fetched; img-src http://a.test/i enforce; img-src http://a.test/i enforce; img-src http://a.test/i report"
        );
        p.eval("let n = 0; document.addEventListener('securitypolicyviolation', () => add('img', { src: '/i' + n++ })); add('img', { src: '/first' }); 0");
        let end = Instant::now() + Duration::from_millis(500);
        while Instant::now() < end {
            p.s.run(Instant::now());
        }
        assert_eq!(p.eval("1 + 1"), "2");
    });
}

/// The policies of a frame are its own business.
#[test]
fn violations_stay_in_their_document() {
    let inner = "<img src=http://c.test/i.png>";
    let w = world(move |r| match r.url.as_str() {
        "http://a.test/" => html("", &format!("{VIOLATIONS}<body><iframe id=f src=http://b.test/></iframe>")),
        "http://b.test/" => html("content-security-policy: img-src 'none'", inner),
        _ => open_to_all("text/plain", ""),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(10));
            p.settle();
        }
        assert_eq!(p.eval("heard.length"), "0");
    });
}

/// `import()` of what the page has itself needs the permission of `script-src`,
/// by the URL or by the nonce of the script that imports.
#[test]
fn imports_of_data_and_blobs() {
    let all = "const got = [];
        const all = () => {
          const code = 'export default 1; globalThis.ran = (globalThis.ran ?? 0) + 1';
          import('data:text/javascript,' + encodeURIComponent(code)).then(() => got.push('data ran'), () => got.push('data refused'));
          import(URL.createObjectURL(new Blob([code + ' '], { type: 'text/javascript' }))).then(() => got.push('blob ran'), () => got.push('blob refused'));
        }; setTimeout(all)";
    for (policy, nonce, want) in [
        ("content-security-policy: script-src 'self'", "", "blob refused,data refused undefined"),
        ("content-security-policy: script-src 'self' data:", "", "blob refused,data ran 1"),
        ("content-security-policy: script-src 'self' blob:", "", "blob ran,data refused 1"),
        ("content-security-policy: script-src 'nonce-n'", "nonce=n", "blob ran,data ran 2"),
        // Without one, it does not get that of another script.
        ("content-security-policy: script-src 'nonce-n' 'self'", "", "blob refused,data refused undefined"),
        ("", "", "blob ran,data ran 2"),
    ] {
        let w = world(move |r| match r.url.rsplit('/').next() {
            Some("all.js") => open_to_all("text/javascript", all),
            _ => html(policy, &format!("<body><script nonce=n>1</script><script {nonce} src=/all.js></script>")),
        });
        visit(&w.client, &Navigation::to("http://a.test/"), |p| {
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(10));
                p.settle();
            }
            assert_eq!(p.eval("got.sort().join() + ' ' + globalThis.ran"), want, "{policy} {nonce}");
        });
    }
}

/// A `blob:` URL is only a module if its type says so, and never one of another
/// document.
#[test]
fn blobs_that_are_no_modules() {
    let w = world(move |r| match r.url.as_str() {
        "http://b.test/" => html("", "<script>parent.postMessage(URL.createObjectURL(new Blob(['parent.got'], { type: 'text/javascript' })), '*')</script>"),
        _ => html("", "<body><script>const got = [];
            const test = (name, url) => import(url).then(() => got.push(name + ' ran'), () => got.push(name + ' refused'));
            const make = (type) => URL.createObjectURL(new Blob(['1'], { type }));
            test('plain', make('text/plain')); test('none', make('')); test('good', make('Text/JavaScript; charset=utf-8'));
            const gone = make('text/javascript'); URL.revokeObjectURL(gone); test('gone', gone);
            onmessage = (e) => test('foreign', e.data);</script><iframe src=http://b.test/></iframe><iframe sandbox=allow-scripts srcdoc=\"<script>parent.postMessage(URL.createObjectURL(new Blob(['1'], { type: 'text/javascript' })), '*')</script>\"></iframe>"),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(10));
            p.settle();
        }
        assert_eq!(p.eval("got.sort().join()"), "foreign refused,foreign refused,gone refused,good ran,none refused,plain refused");
    });
}

/// The page around a frame hears of what its own policies refuse, but not where
/// a frame of others wanted to go.
#[test]
fn where_others_lead_a_frame_is_not_told() {
    let around = |sandbox: &str| format!("{VIOLATIONS}<body><iframe id=f {sandbox} src=http://b.test/f></iframe>");
    let itself = around("");
    let boxed = around("sandbox=allow-scripts").replace("http://b.test/f", "/leads");
    let own = around("").replace("http://b.test/f", "/leads");
    let w = world(move |r| {
        let policy = "content-security-policy: script-src 'nonce-n' 'unsafe-inline'; frame-src 'self' http://b.test/f";
        let leads = "<script>location = 'http://c.test/secret?token'</script>";
        match r.url.as_str() {
            "http://a.test/foreign" => html(policy, &itself),
            "http://a.test/boxed" => html(policy, &boxed),
            "http://a.test/own" => html(policy, &own),
            "http://b.test/f" | "http://a.test/leads" => html("", leads),
            _ => html("", "secret"),
        }
    });
    for (page, want) in [("foreign", ""), ("boxed", ""), ("own", "frame-src http://c.test/secret?token enforce")] {
        visit(&w.client, &Navigation::to(&format!("http://a.test/{page}")), |p| {
            for _ in 0..30 {
                std::thread::sleep(Duration::from_millis(10));
                p.settle();
            }
            assert_eq!(p.eval("heard.join()"), want, "{page}");
        });
    }
}

/// A document of others in a frame writes its URL itself. The history of the frame
/// leads there again, and the page around it does not hear of that; of a URL that a
/// document of its own has written it does.
#[test]
fn urls_that_others_have_written_are_not_told() {
    for (frame, sandbox, want) in [
        ("http://b.test/f", "", ""),
        ("http://a.test/f", "sandbox=allow-scripts", ""),
        ("http://a.test/f", "", "frame-src http://a.test/secret?token enforce"),
    ] {
        let page = format!("{VIOLATIONS}<body><iframe id=f {sandbox} src={frame}></iframe>");
        let policy = format!("content-security-policy: script-src 'nonce-n' 'unsafe-inline'; frame-src {frame} http://a.test/empty");
        let w = world(move |r| match r.url.as_str() {
            "http://a.test/" => html(&policy, &page),
            url if url.ends_with("/f") => html("", "<script>try { history.replaceState(1, '', '/secret?token') } catch { location.hash = 'secret' }</script>"),
            _ => html("", "<script>onmessage = () => history.back()</script>"),
        });
        visit(&w.client, &Navigation::to("http://a.test/"), |p| {
            let wait = |p: &mut Page| {
                for _ in 0..20 {
                    std::thread::sleep(Duration::from_millis(10));
                    p.settle();
                }
            };
            wait(p);
            p.eval("f.src = '/empty'; 1");
            wait(p);
            p.eval("f.contentWindow.postMessage(1, '*'); 1");
            wait(p);
            assert_eq!(p.eval("heard.join()"), want, "{frame} {sandbox}");
        });
    }
}

/// What a style sheet asks for may be secret; what an element asks for is not.
#[test]
fn urls_in_style_sheets_are_told_by_origin() {
    let w = world(move |r| match r.url.as_str() {
        "http://a.test/" => html(
            "content-security-policy: script-src 'nonce-n'; img-src 'none'; font-src 'none'; style-src http://b.test/x.css",
            &format!("{VIOLATIONS}<link rel=stylesheet href=http://b.test/x.css><body><p>x</p><img src=http://c.test/mine?x>"),
        ),
        "http://b.test/x.css" => open_to_all("text/css", "@import 'http://b.test/secret.css'; @font-face { font-family: s; src: url(http://c.test/secret) } p { font-family: s; background: url(http://b.test/secret?user=7) }"),
        _ => html("", ""),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(10));
            p.settle();
        }
        let got = p.eval("heard.sort().join()");
        assert!(!got.contains("secret") && got.contains("http://c.test/mine?x"), "{got}");
        assert!(got.contains("img-src http://b.test enforce"), "{got}");
    });
}

/// All are told, however long the policy is, but not all at once.
#[test]
fn many_violations_come_a_few_at_a_time() {
    let policy = format!("content-security-policy: script-src 'nonce-n'; connect-src 'none'; x {}", "y".repeat(5_000));
    let w = world(move |_| html(&policy, "<body><script nonce=n>let n = 0; document.addEventListener('securitypolicyviolation', () => n++)</script>"));
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.eval("for (let i = 0; i < 300; i++) fetch('/' + i).catch(() => 0); 1");
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while p.eval("n") != "300" {
            assert!(std::time::Instant::now() < end, "{}", p.eval("n"));
            p.settle();
        }
    });
}

/// Where a passage is found says something about the text, so only the user, a click
/// and the page's own origin lead to one, and never in a frame. Script does not see
/// what was looked for.
#[test]
fn who_leads_to_a_passage() {
    let text = "<style>p { margin: 0 0 2000px }</style><p>first</p><p>a secret</p><p id=t>word</p><details><summary>s</summary><p>closed</p></details>";
    let seen = "[location.hash, location.href, document.URL, document.baseURI, performance.getEntriesByType('navigation')[0]?.name].join()";
    let w = world(move |r| match r.url.as_str() {
        "http://a.test/around" => html("", "<body><iframe id=f src='http://a.test/#:~:text=secret'></iframe><iframe id=g sandbox=allow-scripts src='http://a.test/#:~:text=secret'></iframe><iframe id=h src='http://b.test/#:~:text=secret'></iframe><script>const got = []; onmessage = (e) => got.push(e.data)</script>"),
        "http://a.test/other" | "http://b.test/other" => html("", "<script>1</script>"),
        _ => html("", &format!("{text}<script>if (parent !== self) setTimeout(() => parent.postMessage(scrollY + location.hash, '*'), 300)</script>")),
    });
    let goes = |p: &mut Page| p.updates.iter().rev().find_map(|u| if let Update::ScrollTo(_, y) = u { Some(*y) } else { None });
    let initiator = |url: &str| visit(&w.client, &Navigation::to(url), |p| {
        p.updates.clear();
        p.eval("location = 'http://a.test/x'; 1");
        p.updates.iter().find_map(|u| if let Update::Navigate { to, .. } = u { to.initiator.clone() } else { None })
    });
    let (own, foreign) = (initiator("http://a.test/other"), initiator("http://b.test/other"));
    assert!(own.is_some() && foreign.is_some());
    let now = Some(Instant::now());
    let long_ago = Instant::now().checked_sub(Duration::from_secs(60));
    for (initiator, touched, may) in [(None, None, true), (own, None, true), (foreign.clone(), None, false), (foreign.clone(), long_ago, false), (foreign, now, true)] {
        let to = Navigation { initiator, touched, ..Navigation::to("http://a.test/#:~:text=secret") };
        visit(&w.client, &to, |p| {
            assert_eq!(goes(p).is_some_and(|y| y > 1000.0), may, "{to:?}");
            assert_eq!(!p.s.overlay().found_now.is_empty(), may);
            let got = p.eval(seen);
            assert!(!got.contains("text=") && !got.contains(":~:"), "{got}");
        });
    }
    // As the window does it after a redirect without one.
    let mut arrived = Arrived::fetch(&w.client, &Navigation::to("http://a.test/"), SessionOptions::default()).unwrap();
    let s = PageSession::open(&mut arrived, Some("x:~:text=secret"), None, true, &Cancel::default()).unwrap();
    let mut p = Page { s, now: Instant::now(), updates: Vec::new() };
    p.settle();
    assert!(goes(&mut p).is_some_and(|y| y > 1000.0));
    let got = p.eval(seen);
    assert!(!got.contains(":~:"), "{got}");
    p.s.close();
    // With an ordinary fragment, for what is closed, and without a match.
    visit(&w.client, &Navigation::to("http://a.test/#t:~:text=nothing"), |p| {
        assert!(p.eval("location.hash") == "#t" && p.s.anchor().is_some_and(|y| y > 3000.0));
        assert!(p.s.overlay().found_now.is_empty());
        p.updates.clear();
        p.s.command(Command::Fragment("t:~:text=closed".into()), Instant::now());
        p.settle();
        assert_eq!(p.eval("document.querySelector('details').open + location.hash"), "true#t");
        assert!(goes(p).is_some_and(|y| y > 5000.0));
    });
    visit(&w.client, &Navigation::to("http://a.test/around"), |p| {
        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(10));
            p.settle();
        }
        assert_eq!(p.eval("got.join()"), "0,0,0");
    });
}

// ----- `javascript:` URLs -----

/// Says where it runs, to the page at the top.
const CODE: &str = "javascript:void(top.postMessage(`ran in ${location.pathname}#`, '*'))";

/// Goes to [`CODE`] in each way that a document has, with a `target`.
fn ways(target: &str) -> String {
    format!("<a id=link target={target} href=\"{CODE}\">link</a>
        <form target={target} action=\"{CODE}\"><input name=q value=1><button id=form>f</button></form>
        <form target={target} method=post action=\"{CODE}\"><button id=post>f</button></form>
        <form action=/no><button id=button formtarget={target} formaction=\" {CODE}\">f</button></form>")
}

const WAYS: [&str; 4] = ["link", "form", "post", "button"];

impl Page<'_> {
    /// Whether the code runs, by a click of the user and by one of script. It never
    /// is a place to go to.
    fn runs(&mut self, w: &World, want: Option<&str>, about: &str) {
        self.linger();
        w.outside.take();
        self.updates.clear();
        for id in WAYS {
            for user in [true, false] {
                self.eval("heard.length = 0");
                if user { self.click(id) } else { drop(self.eval(&format!("document.getElementById('{id}').click(); 0"))) }
                match want {
                    Some(want) => self.hears(&format!("http://a.test ran in {want}#")),
                    None => {
                        self.linger();
                        assert_eq!(self.eval("heard.join()"), "", "{about}: {id}, by the user: {user}");
                    }
                }
            }
        }
        assert!(self.leaves().is_none(), "{about}");
        assert_eq!(w.outside.urls(), Vec::<String>::new(), "{about}");
        assert_eq!(self.eval("location.href"), "http://a.test/", "{about}");
    }
}

#[test]
fn code_in_addresses_runs_in_its_document() {
    for (policy, want) in [
        ("", Some("/")),
        ("content-security-policy: script-src 'nonce-n' 'unsafe-inline'", None),
        ("content-security-policy: script-src 'unsafe-inline'", Some("/")),
        ("content-security-policy: script-src 'none'", None),
    ] {
        let hear = HEAR.replace("<script>", "<script nonce=n>");
        let w = world(move |_| html(policy, &format!("{hear}{}", ways("_self"))));
        visit(&w.client, &Navigation::to("http://a.test/"), |p| {
            if policy.contains("'none'") {
                p.eval("var heard = []; onmessage = e => heard.push(e.data); 0");
            }
            p.runs(&w, want, policy);
        });
    }
    // Where a form may go is asked too.
    let w = framing("content-security-policy: form-action 'self'", &ways("_self"), |_| html("", ""));
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.click("form");
        p.click("post");
        p.click("button");
        p.linger();
        assert_eq!(p.eval("heard.join()"), "");
        p.click("link");
        p.hears("http://a.test ran in /#");
    });
}

/// A page has no other script than that.
#[test]
fn code_in_an_address_alone() {
    let w = world(|_| html("", "<title>before</title><a id=y href=\" JavaScript:void(document.title='after')\">y</a>"));
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.click("y");
        p.until("document.title", "after");
    });
}

/// It runs in another document only if both would let it run, and are of one origin.
#[test]
fn code_in_addresses_for_a_frame() {
    const STRICT: &str = "content-security-policy: script-src 'nonce-n'";
    for (page, inner, attrs, want) in [
        ("", "", "src=/in", Some("/in")),
        (STRICT, "", "src=/in", None),
        ("", STRICT, "src=/in", None),
        ("", "", "src=http://b.test/in", None),
        ("", "", "src=/in sandbox='allow-scripts allow-same-origin'", Some("/in")),
        ("", "", "src=/in sandbox=allow-scripts", None),
        ("", "", "src=/in sandbox=allow-same-origin", None),
        // The empty document has the policy of the page.
        ("", "", "", Some("blank")),
        (STRICT, "", "", None),
        ("", "", "sandbox=allow-same-origin", None),
        ("", "", "sandbox='allow-scripts allow-same-origin'", Some("blank")),
    ] {
        let hear = HEAR.replace("<script>", "<script nonce=n>");
        let body = format!("{hear}{}<iframe name=in {attrs}></iframe>", ways("in"));
        let w = world(move |r| match r.url.as_str() {
            "http://a.test/" => html(page, &body),
            _ => html(inner, "<p>in"),
        });
        visit(&w.client, &Navigation::to("http://a.test/"), |p| p.runs(&w, want, &format!("{page:?} {inner:?} {attrs}")));
    }
}

/// A new tab has nothing that it could run in, and no rights are lent to it.
#[test]
fn code_in_addresses_opens_no_tab() {
    // That is so for a name that nobody has, too.
    for target in ["_blank", "nobody"] {
        let w = framing("", &ways(target), |_| html("", ""));
        visit(&w.client, &Navigation::to("http://a.test/"), |p| p.runs(&w, None, target));
    }
}

/// What is to be stored does not run.
#[test]
fn code_in_addresses_is_no_download() {
    let w = framing("", &format!("<a id=y download href=\"{CODE}\">y</a>"), |_| html("", ""));
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.click("y");
        p.eval("y.click(); 0");
        p.linger();
        assert_eq!(p.eval("heard.join()"), "");
    });
}

/// Addresses lose only the white space of ASCII. With other one before it, it is
/// a relative address, as script sees it.
#[test]
fn code_in_addresses_after_other_white_space() {
    let places = [
        "<a id=x href=\"JS\">l</a>",
        "<form action=\"JS\"><button id=x>l</button></form>",
        "<form><button formaction=\"JS\" id=x>l</button></form>",
        "<map name=m><area id=x href=\"JS\" coords=0,0,9,9></map><img usemap=#m>",
        "<iframe id=x src=\"JS\"></iframe>",
    ];
    for (space, code) in [
        (" ", true), ("\t\r\n ", true), ("\u{b}", true), ("\u{1}", true), ("\u{1f}\u{c}", true),
        ("\u{85}", false), ("\u{a0}", false), ("\u{1680}", false), ("\u{2003}", false), ("\u{2028}", false),
        ("\u{202f}", false), ("\u{3000}", false), ("\u{feff}", false),
    ] {
        for place in places {
            let to = format!("{space}java{}script:void(top.postMessage(`ran`, '*'))", if code { "\n" } else { "" });
            let w = framing("", &format!("<meta charset=utf-8>{}", place.replace("JS", &to)), |_| html("", ""));
            visit(&w.client, &Navigation::to("http://a.test/"), |p| {
                p.linger();
                p.eval("if (x.localName !== 'iframe') x.click(); 0");
                if code { p.hears("http://a.test ran") } else { p.linger() }
                assert_eq!(p.eval("heard.join()").contains("ran"), code, "{space:?} {place}");
            });
        }
    }
}

/// What a frame does to the documents around it.
#[test]
fn code_in_addresses_of_a_frame() {
    let click = tells("for (const id of ['link', 'form', 'post', 'button']) document.getElementById(id).click(); tell('clicked')");
    let nest = "<iframe src=http://a.test/deep></iframe>";
    for (attrs, target, want) in [
        ("src=/in", "_top", true),
        ("src=/in", "_parent", true),
        ("src=/in", "_self", true),
        ("src=http://b.test/in", "_top", false),
        ("src=http://b.test/in", "_parent", false),
        // Its engine knows the page only by a stand-in.
        ("src=http://b.test/nest", "_top", false),
        ("src=/in sandbox='allow-scripts allow-same-origin allow-forms allow-top-navigation'", "_top", true),
        ("src=/in sandbox='allow-scripts allow-same-origin allow-forms'", "_top", false),
        ("src=/in sandbox='allow-scripts allow-forms allow-top-navigation'", "_top", false),
    ] {
        let inner = format!("{}{click}", ways(target));
        let w = framing("", &format!("<iframe {attrs}></iframe>"), move |r| match r.url.as_str() {
            "http://b.test/nest" => html("", nest),
            _ => html("", &inner),
        });
        visit(&w.client, &Navigation::to("http://a.test/"), |p| {
            p.until("heard.filter(h => h.endsWith('clicked')).length", "1");
            p.linger();
            let ran = p.eval("heard.filter(h => h.includes('ran in')).join()");
            let place = if target == "_self" { "/in" } else { "/" };
            let all = vec![format!("http://a.test ran in {place}#"); 4].join(",");
            assert_eq!(ran, if want { all } else { String::new() }, "{attrs} {target}");
            assert!(p.leaves().is_none());
        });
    }
}

/// The document that has the element is the one that navigates.
#[test]
fn code_as_the_source_of_a_frame() {
    const STRICT: &str = "content-security-policy: script-src 'nonce-n'";
    for (page, attrs, want) in [
        ("", "", "http://a.test ran in blank#"),
        (STRICT, "", ""),
        ("", "sandbox='allow-scripts allow-same-origin'", "http://a.test ran in blank#"),
        ("", "sandbox=allow-scripts", ""),
        ("", "sandbox=allow-same-origin", ""),
        ("", "srcdoc='<p>x'", ""),
    ] {
        let hear = HEAR.replace("<script>", "<script nonce=n>");
        let frame = format!("<iframe {attrs} src=\"{CODE}\"></iframe>");
        // From the parser, and from a script later on.
        for body in [frame.clone(), String::new()] {
            let page_text = format!("{hear}<div id=d></div>{body}");
            let w = world(move |_| html(page, &page_text));
            visit(&w.client, &Navigation::to("http://a.test/"), |p| {
                if body.is_empty() {
                    p.eval(&format!("d.innerHTML = {frame:?}; 0"));
                }
                if want.is_empty() { p.linger() } else { p.hears(want) }
                assert_eq!(p.eval("heard.join()"), want, "{page:?} {attrs}");
            });
        }
    }
    // In what is there already, which stays.
    let w = framing("", "<iframe id=one src=/in></iframe><iframe id=two src=http://b.test/in></iframe>", |_| html("", &tells("tell('here')")));
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.hears("http://a.test here; http://b.test here");
        p.linger();
        w.outside.take();
        p.eval(&format!("heard.length = 0; var was = one.contentDocument; one.src = two.src = \"{CODE}\"; 0"));
        p.hears("http://a.test ran in /in#");
        p.linger();
        assert_eq!(p.eval("heard.length + ' ' + (was === one.contentDocument)"), "1 true");
        assert_eq!(w.outside.urls(), Vec::<String>::new());
    });
}

/// Nothing else that leads somewhere takes it: not what the user has typed or a
/// page has asked the browser for.
#[test]
fn code_is_no_place_to_go_to() {
    let w = framing("", "<meta http-equiv=refresh content=\"0; url=javascript:heard.push('refresh')\">", |r| match r.url.as_str() {
        "http://a.test/away" => (302, "location: javascript:heard.push('redirect')".into(), String::new()),
        _ => html("", ""),
    });
    for to in ["javascript:1", "http://a.test/away"] {
        let gone = Arrived::fetch(&w.client, &Navigation::to(to), SessionOptions::default());
        assert!(gone.is_err(), "{to}");
    }
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.eval("try { open('javascript:heard.push(1)') } catch {} 0");
        p.linger();
        assert_eq!(p.eval("heard.join()"), "");
        assert!(p.leaves().is_none());
    });
}

/// Pictures that script makes follow the rules for those in the markup, and an
/// `error` says no more than that there is no picture.
#[test]
fn pictures_of_scripts_follow_the_rules() {
    const ASK: &str = "const ask = (name, src, set = {}) => new Promise((done) => { const i = Object.assign(new Image, set);
        i.onload = () => done(name + i.naturalWidth); i.onerror = () => done(name + '!' + i.naturalWidth); i.src = src; });";
    let all = |asks: &str| format!("{ASK} Promise.all([{asks}]).then((all) => tell(all.join()));");
    let page = all(
        "ask('own', '/own.svg'), ask('other', 'http://b.test/o.svg'), ask('quiet', 'http://b.test/q.svg', { referrerPolicy: 'no-referrer' }),
         ask('closed', 'http://b.test/closed.svg', { crossOrigin: '' }), ask('led', '/led.svg'), ask('policy', 'http://c.test/p.svg'),
         ask('inside', 'http://inside.test/i.svg'), ask('file', 'file:///etc/hosts'), ask('code', 'javascript:0')",
    );
    let own = "ask('own', '/own.svg'), ask('mine', 'http://a.test/x.svg', { crossOrigin: '' })";
    let (boxed, none, foreign) = (tells(&all(own)), tells(&all("ask('none', '/n.svg'), ask('data', 'data:image/svg+xml,<svg/>')")), tells(&all("ask('inside', 'http://inside.test/f.svg')")));
    let body = format!(
        "<script>const tell = (what) => heard.push('page ' + what); {page}</script><iframe sandbox=allow-scripts src=/boxed></iframe><iframe src=http://b.test/none></iframe>
         <iframe src=http://b.test/foreign></iframe><iframe sandbox src=/silent></iframe>"
    );
    let w = framing("content-security-policy: img-src a.test b.test inside.test", &body, move |r| match r.url.as_str() {
        "http://a.test/boxed" => html("", &boxed),
        "http://b.test/none" => html("content-security-policy: img-src 'none'", &none),
        "http://b.test/foreign" => html("", &foreign),
        "http://a.test/silent" => html("", "<img src=/silent.svg onload=\"new Image().src = '/loud.svg'\">"),
        "http://a.test/led.svg" => (302, "location: http://c.test/led.svg".into(), String::new()),
        _ => (200, "content-type: image/svg+xml".into(), "<svg xmlns='http://www.w3.org/2000/svg' width='6' height='6'/>".into()),
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.hears(
            "http://b.test inside!0; http://b.test none!0,data!0; null own6,mine!0; \
             page own6,other6,quiet6,closed!0,led!0,policy!0,inside!0,file!0,code!0",
        );
        p.linger();
    });
    assert_eq!(w.inside.urls(), [] as [String; 0]);
    let seen = w.outside.take();
    let of = |url: &str| seen.iter().find(|r| r.url == url).unwrap_or_else(|| panic!("{url}"));
    assert_eq!((of("http://b.test/o.svg").header("referer"), of("http://b.test/q.svg").header("referer")), ("http://a.test/", "-"));
    assert_eq!((of("http://b.test/closed.svg").header("origin"), of("http://a.test/x.svg").header("origin")), ("http://a.test", "null"));
    of("http://a.test/silent.svg");
    assert!(!seen.iter().any(|r| r.url.contains("c.test") || r.url.ends_with("/n.svg") || r.url.ends_with("/loud.svg")), "{seen:?}");
}

// ----- while a frame is led elsewhere -----

/// A document that answers `ping`, tells when it ends, and does what it is told.
const LIVELY: &str = "tell('here ' + location.pathname); onpagehide = () => navigator.sendBeacon('/bye?hide'); onunload = () => navigator.sendBeacon('/bye?unload');
    onmessage = (e) => { if (e.data === 'ping') tell('pong ' + location.pathname); else eval(e.data) }";

/// Answers that wait until they are let go.
#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<bool>, std::sync::Condvar)>);

impl Gate {
    fn open(&self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }

    fn pass(&self) {
        let shut = self.0.0.lock().unwrap();
        drop(self.0.1.wait_timeout_while(shut, Duration::from_secs(20), |open| !*open).unwrap());
    }
}

/// What a frame can be led to.
fn places(gate: Gate) -> impl Fn(&Seen) -> Reply + Send + Sync {
    move |r| match r.url.rsplit('/').next().unwrap() {
        "none" => (204, String::new(), String::new()),
        "file" => (200, "content-type: application/zip\ncontent-disposition: attachment; filename=f.zip".into(), "zip".into()),
        "slow" => {
            gate.pass();
            html("", &tells(LIVELY))
        }
        "refuses" => html("x-frame-options: deny", ""),
        "part" => open_to_all("text/plain", "part"),
        _ => html("referrer-policy: origin\ncontent-security-policy: connect-src a.test b.test", &tells(LIVELY)),
    }
}

impl World {
    /// The document in a frame has just ended, and nothing else has asked.
    fn ended(&self, p: &mut Page) {
        let end = Instant::now() + Duration::from_secs(5);
        let mut byes = Vec::new();
        while byes.len() < 2 {
            assert!(Instant::now() < end, "{byes:?}");
            p.linger();
            byes.extend(self.outside.urls().into_iter().filter_map(|u| Some(u.split_once("/bye?")?.1.to_owned())));
        }
        byes.sort();
        assert_eq!(byes, ["hide", "unload"]);
    }

    /// Waits until the server was asked for something, and forgets the others.
    fn asked(&self, p: &mut Page, url: &str) -> Seen {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(r) = self.outside.take().into_iter().find(|r| r.url == url) {
                return r;
            }
            assert!(Instant::now() < end, "nobody asks for {url}");
            p.settle();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// A guest of the page, a frame of its own and one in a sandbox.
const STAYING: [(&str, &str); 3] = [("a.test", ""), ("b.test", ""), ("a.test", "sandbox='allow-scripts'")];

#[test]
fn a_frame_keeps_its_document_until_the_answer() {
    for (host, attrs) in STAYING {
        let gate = Gate::default();
        let w = framing("", &format!("<script>let loads = 0</script><iframe {attrs} id=f onload=loads++ src=http://{host}/old></iframe>"), places(gate.clone()));
        let what = format!("{host} {attrs}");
        visit(&w.client, &Navigation::to("http://a.test/"), |p| {
            let origin = if attrs.is_empty() { format!("http://{host}") } else { "null".to_owned() };
            p.until("heard.splice(0).join(';')", &format!("{origin} here /old"));
            p.until("loads", "1");
            let says = |p: &mut Page, js: &str, want: &str| {
                p.eval(&format!("f.contentWindow.postMessage(`{js}`, '*'); 0"));
                p.until("heard.join(';')", &format!("{origin} {want}"));
                p.eval("heard.length = 0");
            };
            // Nothing to be shown: everything stays as it is.
            for place in ["none", "file"] {
                p.eval(&format!("f.src = 'http://{host}/{place}'; 0"));
                w.asked(p, &format!("http://{host}/{place}"));
                p.linger();
                says(p, "ping", "pong /old");
                let saves = p.updates.iter().filter(|u| matches!(u, Update::Save(_))).count();
                assert_eq!(saves, usize::from(place == "file" && attrs.is_empty()), "{what} {place}");
                p.updates.clear();
            }
            assert_eq!(p.eval("loads"), "1", "{what}");
            // As long as the answer is on its way, the old one asks and hears,
            // by its own rules.
            p.eval(&format!("f.src = 'http://{host}/slow'; 0"));
            w.asked(p, &format!("http://{host}/slow"));
            if attrs.is_empty() {
                says(p, "fetch('/part').then(r => r.text()).then(tell)", "part");
                let part = w.asked(p, &format!("http://{host}/part"));
                assert_eq!(part.header("referer"), format!("http://{host}/"), "{what}");
            }
            says(p, "fetch('http://c.test/part').catch(() => tell('refused'))", "refused");
            p.linger();
            says(p, "ping", "pong /old");
            assert!(w.outside.urls().iter().all(|u| !u.contains("c.test") && !u.contains("bye")));
            assert_eq!(p.eval("loads"), "1", "{what}");
            gate.open();
            p.until("heard.join(';')", &format!("{origin} here /slow"));
            w.ended(p);
            p.until("loads", "2");
            // What came to nothing is not in the history.
            p.eval("heard.length = 0; f.contentWindow.postMessage('history.back()', '*'); 0");
            p.until("heard.join(';')", &format!("{origin} here /old"));
            w.ended(p);
            // Something that may not be shown is an answer too.
            p.eval(&format!("heard.length = 0; f.src = 'http://{host}/refuses'; 0"));
            p.until("loads", "4");
            w.ended(p);
            p.eval("f.contentWindow.postMessage('ping', '*'); 0");
            p.linger();
            assert_eq!(p.eval("heard.join(';')"), "", "{what}");
        });
    }
}

#[test]
fn a_frame_without_an_answer_holds_nobody() {
    for (host, attrs) in STAYING {
        let gate = Gate::default();
        let body = format!("<script>let loads = 0</script><iframe id=e onload=loads++ src=http://{host}/none></iframe><iframe {attrs} id=f src=http://{host}/old></iframe>");
        let w = framing("", &body, places(gate.clone()));
        let began = Instant::now();
        visit(&w.client, &Navigation::to("http://a.test/"), |p| {
            // The first one has no document, and is no reason to wait.
            p.until("document.readyState + loads", "complete0");
            p.eval(&format!("f.src = 'http://{host}/slow'; 0"));
            w.asked(p, &format!("http://{host}/slow"));
            // What is asked for later counts, whoever asks, and only the last.
            p.eval("for (let i = 0; i < 10000; i++) f.contentWindow.location = '/late?' + i; f.contentWindow.location = 'http://b.test/other'; 0");
            p.until("heard.at(-1)", if attrs.is_empty() { "http://b.test here /other" } else { "null here /other" });
            p.linger();
            let asked = w.outside.urls();
            assert!(asked.len() < 20, "{asked:?}");
            // The document that is still there leads itself elsewhere, then the
            // page has the last word.
            p.eval("heard.length = 0; f.contentWindow.postMessage(`location = 'http://b.test/slow'`, '*'); 0");
            w.asked(p, "http://b.test/slow");
            p.eval(&format!("f.src = 'http://{host}/last'; 0"));
            p.until("String(heard.at(-1)).slice(-10)", "here /last");
            p.eval(&format!("f.src = 'http://{host}/slow'; 0"));
            w.asked(p, &format!("http://{host}/slow"));
        });
        assert!(began.elapsed() < Duration::from_secs(8), "{host} {attrs}: {:?}", began.elapsed());
        gate.open();
    }
}

/// The document that is still there may change the history. What it has taken
/// out of it does not come back.
#[test]
fn a_place_that_is_no_longer_in_the_history() {
    let (gate, visits) = (Gate::default(), std::sync::atomic::AtomicUsize::new(0));
    let held = gate.clone();
    let w = framing("", "<iframe id=f src=http://b.test/old></iframe>", move |r| {
        if r.url.ends_with("/next") && visits.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 0 {
            held.pass();
        }
        html("cache-control: no-store", &tells(LIVELY))
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        let says = |p: &mut Page, js: &str, want: &str| {
            p.eval(&format!("heard.length = 0; f.contentWindow.postMessage(`{js}`, '*'); 0"));
            p.until("heard.join(';')", &format!("http://b.test {want}"));
        };
        p.until("heard.join(';')", "http://b.test here /old");
        says(p, "location = '/next'", "here /next");
        says(p, "history.back()", "here /old");
        w.outside.take();
        p.eval("f.contentWindow.postMessage('history.forward()', '*'); 0");
        w.asked(p, "http://b.test/next");
        says(p, "history.pushState(0, '', '/pushed'); tell('pushed')", "pushed");
        gate.open();
        p.linger();
        says(p, "ping", "pong /pushed");
        says(p, "onpopstate = () => tell('at ' + location.pathname); history.back()", "at /old");
    });
}

/// A new request ends the old one, but not a file or a document whose body is
/// still coming.
#[test]
fn a_document_that_stays_loads_to_its_end() {
    let gate = Gate::default();
    let held = gate.clone();
    let w = framing("", "<script>let loads = 0</script><iframe id=f onload=loads++ src=http://b.test/first></iframe>", move |r| match r.url.rsplit('/').next().unwrap() {
        "first" => html("", &tells(&format!("document.write('<p>x'); {LIVELY}; location = '/none'; </script><script src=/late.js></script><script>"))),
        "none" => (204, String::new(), String::new()),
        _ => {
            held.pass();
            open_to_all("text/javascript", "tell('ran')")
        }
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        w.asked(p, "http://b.test/none");
        p.linger();
        assert_eq!(p.eval("document.readyState + loads"), "interactive0");
        gate.open();
        p.until("heard.join(';')", "http://b.test here /first;http://b.test ran");
        p.until("document.readyState + loads", "complete1");
    });
}

/// A policy that script adds is for all that is asked for afterwards, by
/// whatever way; what was here before stays. Without it, all of that comes.
#[test]
fn a_later_policy_blocks_every_way_to_a_picture() {
    const WAYS: [&str; 9] = ["attribute", "changed", "markup", "new", "off", "picture", "set", "source", "written"];
    let page = "<div id=d><img id=first src=/first.svg><img id=changed src=/first.svg><img id=set><picture><source id=source><img id=inner src=/first.svg></picture></div><script>
        const heard = [];
        const hear = (name, i) => { i.onload = () => heard.push(name + ' loaded'); i.onerror = () => heard.push(name + ' failed'); return i };
        const all = () => {
          hear('changed', changed).src = '/changed.svg';
          hear('set', set).srcset = '/set.svg 1x';
          hear('source', inner); source.srcset = '/source.svg';
          hear('new', new Image).src = '/new.svg';
          hear('attribute', document.createElement('img')).setAttribute('src', '/attribute.svg');
          const off = document.createElement('div');
          off.innerHTML = '<img src=/off.svg>'; hear('off', off.firstChild);
          d.insertAdjacentHTML('beforeend', '<img src=/markup.svg><picture><source srcset=/picture.svg><img src=/first.svg></picture>');
          hear('markup', d.children[4]); hear('picture', d.lastChild.lastChild);
          const written = hear('written', new Image); written.srcset = '/written.svg 2x, /written.svg 1x';
        };
        const forbid = () => { const m = document.createElement('meta'); m.httpEquiv = 'content-security-policy'; m.content = \"img-src 'none'\"; document.head.append(m) };
        </script>";
    let w = world(move |r| match r.url.as_str() {
        "http://a.test/" => html("", page),
        _ => (200, "content-type: image/svg+xml".into(), "<svg xmlns='http://www.w3.org/2000/svg' width='6' height='6'/>".into()),
    });
    for (forbid, what) in [(false, "loaded"), (true, "failed")] {
        visit(&w.client, &Navigation::to("http://a.test/"), |p| {
            p.until("first.naturalWidth", "6");
            w.outside.take();
            p.eval(if forbid { "forbid(); all(); 0" } else { "all(); 0" });
            p.until("heard.sort().join()", &WAYS.map(|n| format!("{n} {what}")).join(","));
            let mut asked = w.outside.urls();
            asked.dedup();
            let want = if forbid { Vec::new() } else { WAYS.map(|n| format!("GET http://a.test/{n}.svg")).to_vec() };
            assert_eq!(asked, want);
            assert_eq!(p.eval("first.naturalWidth + ' ' + first.complete"), "6 true");
        });
    }
}

/// Another document in a frame has its size at once, and nobody waits for it.
#[test]
fn a_frame_of_another_origin_is_not_slow_to_change() {
    let w = framing("", "<iframe id=f width=210 height=110 src=http://b.test/0></iframe>", |_| html("", &tells("tell(location.pathname + ' ' + innerWidth)")));
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.until("heard.at(-1)", "http://b.test /0 210");
        let began = Instant::now();
        for i in 1..=8 {
            p.eval(&format!("f.src = 'http://b.test/{i}'; 0"));
            p.until("heard.at(-1)", &format!("http://b.test /{i} 210"));
        }
        assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
    });
}

/// What a document posts to another origin while it ends arrives, with its
/// origin, and only where it was addressed to.
#[test]
fn last_words_to_another_origin() {
    let last = "const say = (w) => { top.postMessage(w + ' ' + location.pathname, 'http://a.test'); top.postMessage('stray', 'http://c.test') };
        onpagehide = () => say('hide'); onunload = () => say('unload')";
    let page = "<iframe id=f src=http://b.test/0></iframe><iframe id=s sandbox=allow-scripts src=http://b.test/s></iframe>
        <script>let from = []; addEventListener('message', (e) => from.push([e.data, e.origin, e.source === f.contentWindow ? 'f' : e.source === s.contentWindow ? 's' : '-'].join(' ')))</script>";
    let w = framing("", page, move |_| html("", &tells(&format!("tell('here ' + location.pathname); {last}"))));
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.until("from.sort().join('; ')", "here /0 http://b.test f; here /s null s");
        p.eval("from = []; f.src = 'http://b.test/1'; 0");
        p.until("from.join('; ')", "hide /0 http://b.test f; unload /0 http://b.test f; here /1 http://b.test f");
        p.eval("from = []; s.src = 'http://b.test/2'; 0");
        p.until("from.join('; ')", "hide /s null s; unload /s null s; here /2 null s");
    });
}

/// Nor does a document that never stops talking hold up the one after it.
#[test]
fn last_words_end() {
    let flood = "onpagehide = () => { const big = 'x'.repeat(1e5); for (;;) top.postMessage(big, '*') }";
    let w = framing("", "<iframe id=f src=http://b.test/0></iframe>", move |r| {
        html("", &tells(&format!("tell('here ' + location.pathname); {}", if r.url.ends_with("/0") { flood } else { "" })))
    });
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.until("heard.at(-1)", "http://b.test here /0");
        let began = Instant::now();
        p.eval("f.src = 'http://b.test/1'; 0");
        p.until("heard.includes('http://b.test here /1')", "true");
        assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
    });
}

/// While the last words of a document go out, it does not go on itself: not in
/// the engine of the page around it, nor in one of its own.
#[test]
fn nothing_goes_on_among_last_words() {
    let last = "onpagehide = () => { setTimeout(() => tell('timer after'), 0); tell('hide'); const end = performance.now() + 20; while (performance.now() < end); };
        setTimeout(() => tell('timer'), 60000)";
    for host in ["a.test", "b.test"] {
        let page = format!("<iframe id=f src=http://{host}/0></iframe>");
        let w = framing("", &page, move |_| html("", &tells(&format!("tell('here ' + location.pathname); {last}"))));
        visit(&w.client, &Navigation::to("http://a.test/"), |p| {
            p.until("heard.length", "1");
            p.eval("heard.length = 0; f.src = f.src.replace('/0', '/1'); 0");
            p.until("heard.at(-1)", &format!("http://{host} here /1"));
            p.eval("heard.push('-'); 0");
            for _ in 0..20 {
                p.eval("0");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(p.eval("heard.join('; ')"), format!("http://{host} hide; http://{host} here /1; -"));
        });
    }
}

#[test]
fn link_prefetch_obeys_the_client_budget_and_csp() {
    let w = world(|r| match r.url.ends_with("/future") {
        true => html("Cache-Control: max-age=60", "next"),
        false => html(if r.url.ends_with("/blocked") { "Content-Security-Policy: connect-src 'none'" } else { "" },
            "<link rel=prefetch href=/future><link rel=prefetch href=/future>"),
    });
    let server = w.outside.addr;
    for (limit, path, expected) in [(0, "/", 0), (2, "/blocked", 0), (2, "/", 1)] {
        let client = Arc::new(Client::new(ClientConfig {
            max_preconnect_origins: limit,
            test_resolver: Some(Arc::new(move |_, _| Some(vec![server]))),
            ..ClientConfig::default()
        }));
        visit(&client, &Navigation::to(&format!("http://a.test{path}")), |_| ());
        assert_eq!(w.outside.take().iter().filter(|r| r.url.ends_with("/future")).count(), expected);
    }
}

fn popup_referers(features: &'static str, redirect_headers: &'static str) -> Vec<String> {
    let w = world(move |r| match r.url.as_str() {
        "http://a.test/shop" if features == "link" => html("", r#"<a id=popup rel=noreferrer target=_blank href="http://b.test/go">open</a><script>0</script>"#),
        "http://a.test/shop" => html("", &format!(
            r#"<button id=popup onclick="window.open('http://b.test/go', '_blank', '{features}')">open</button>"#
        )),
        "http://b.test/go" => (302, format!("location: /end\n{redirect_headers}"), String::new()),
        _ => html("", "done"),
    });
    let to = visit(&w.client, &Navigation::to("http://a.test/shop"), |p| {
        p.click("popup");
        p.leaves().unwrap()
    });
    w.outside.take();
    visit(&w.client, &to, |_| ());
    let requests = w.outside.take();
    assert_eq!(requests.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(), ["http://b.test/go", "http://b.test/end"]);
    requests.iter().map(|r| r.header("referer").to_owned()).collect()
}

#[test]
fn popup_noreferrer() {
    let cases = [
        "noreferrer", "width=200, NoReFeRrEr = YES", "noopener noreferrer=1", "noreferrer=true",
        "noreferrer=0,noreferrer", "noreferrer=-2", "noreferrer=,width=90", "noreferrer=001tail",
    ];
    let results = cases.map(|features| popup_referers(features, ""));
    assert_eq!(results, [["-", "-"]; 8]);
}

#[test]
fn popup_link_control() {
    assert_eq!(popup_referers("link", ""), ["-", "-"]);
}

#[test]
fn popup_link_redirect_policy() {
    assert_eq!(popup_referers("link", "referrer-policy: unsafe-url"), ["-", "-"]);
}

#[test]
fn popup_noreferrer_survives_redirect_policy() {
    assert_eq!(popup_referers("noreferrer", "referrer-policy: unsafe-url"), ["-", "-"]);
}

#[test]
fn popup_regular_referrer() {
    for features in ["", "noopener", "noreferrer=false", "noreferrer=0", "noreferrer,noreferrer=no", "other=noreferrer", "noreferrer=off", "noreferrer=00"] {
        assert_eq!(popup_referers(features, ""), ["http://a.test/"; 2], "{features}");
    }
}
