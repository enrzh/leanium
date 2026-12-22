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
    let extra: String = extra.trim().lines().map(|l| format!("{}\r\n", l.trim())).collect();
    let _ = write!(stream, "HTTP/1.1 {status} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

struct World {
    outside: Server,
    inside: Server,
    client: Arc<Client>,
}

fn world(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> World {
    let handler: Handler = Arc::new(handler);
    let (outside, inside) = (Server::start(handler.clone(), None), Server::start(handler, None));
    let (out, within) = (outside.addr, inside.addr);
    let client = Arc::new(Client::new(ClientConfig {
        cache_budget_bytes: 0,
        cookie_jar: Some(Arc::new(MemoryCookieJar::new())),
        test_address_spaces: vec![(out, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |host, _| {
            host.ends_with(".test").then(|| vec![if host.contains("inside") { within } else { out }])
        })),
        ..ClientConfig::default()
    }));
    World { outside, inside, client }
}

struct Page<'a> {
    s: PageSession<'a>,
    now: Instant,
    updates: Vec<Update>,
}

/// Opens a page and hands it over. What `f` returns is passed on.
fn visit<R>(client: &Arc<Client>, to: &Navigation, f: impl FnOnce(&mut Page) -> R) -> R {
    let mut options = SessionOptions::default();
    options.load.viewport = Viewport { width: 600.0, height: 400.0, device_pixel_ratio: 1.0 };
    let mut arrived = Arrived::fetch(client, to, options).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut page = Page { s, now: Instant::now(), updates: Vec::new() };
    page.settle();
    f(&mut page)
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

/// `lean_js` runs classic inline scripts itself, without asking the shell.
#[test]
#[ignore = "needs a hook in lean_js"]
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
        ("a", "again", "POST", "-", a, "http://a.test"),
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
        let last = w.outside.take().pop().unwrap();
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
        assert_eq!(p.eval("document.title"), "");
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
        };
        p.onclick = () => setTimeout(all, 10);</script>";
    let handler: Handler = Arc::new(move |r: &Seen| match r.url.rsplit('/').next() {
        Some("") => html("", page),
        _ => open_to_all("text/javascript", "ran.push('ran')"),
    });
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
        test_root_certs: vec![cert.to_vec()],
        test_resolver: Some(Arc::new(move |host, _| Some(vec![if host == "a.test" { s } else { p }]))),
        ..ClientConfig::default()
    }));
    visit(&client, &Navigation::to("https://a.test/"), |p| {
        p.click("p");
        p.settle();
        assert_eq!(p.eval("ran.sort().join()"), "ran,refused");
        assert!(p.warned("mixed content"));
        assert!(p.warned("i.png: fetched over https"), "{:?}", p.s.security().warnings());
    });
    assert!(plain.take().is_empty(), "nothing went out in the clear");
    assert_eq!(secure.urls(), ["GET https://a.test/", "GET https://a.test/own.js"]);
}
