//! The security rules, against local servers. Names ending in `.test` lead to
//! one of two servers on 127.0.0.1: an "inside" one, which counts as what it
//! is, and an "outside" one, which plays the public internet.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lean_dom::atoms;
use lean_net::{AddressSpace, Client, ClientConfig, CookieContext, CookieJar, MemoryCookieJar, OwnHosts, OwnLends, OwnReach};
use lean_shell::security::{
    fetch_subresource, Credentials, Destination, Initiator, PageSecurity, RequestMode,
    SubresourceRequest, SubresourceResponse, Tainting,
};
use lean_shell::{LoadOptions, LoadedPage, PageLoader};
use lean_style::Url;

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    /// `http://host:port/path`.
    url: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

/// Status, header lines, body.
type Reply = (u16, String, Vec<u8>);

fn reply(headers: &str, body: &str) -> Reply {
    (200, headers.to_owned(), body.as_bytes().to_vec())
}

struct Server {
    addr: SocketAddr,
    log: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    fn start(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let (handler, seen) = (Arc::new(handler), log.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (handler, seen) = (handler.clone(), seen.clone());
                std::thread::spawn(move || answer(stream, &*handler, &seen));
            }
        });
        Server { addr, log }
    }

    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut self.log.lock().unwrap())
    }

    /// Method and URL of the requests so far.
    fn urls(&self) -> Vec<String> {
        self.take().iter().map(|r| format!("{} {}", r.method, r.url)).collect()
    }
}

fn answer(mut stream: impl Read + Write, handler: &dyn Fn(&Seen) -> Reply, log: &Mutex<Vec<Seen>>) {
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 2048]);
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if buf[0] == 0x16 {
            return; // TLS, which this server does not speak.
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or("").split(' ');
    let (method, path) = (first.next().unwrap_or("").to_owned(), first.next().unwrap_or("").to_owned());
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let mut seen = Seen { method, url: String::new(), headers, body: String::new() };
    seen.url = format!("http://{}{path}", seen.header("host").unwrap_or(""));
    let length: usize = seen.header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    while buf.len() < end + length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    seen.body = String::from_utf8_lossy(&buf[end..]).into_owned();
    log.lock().unwrap().push(seen.clone());
    let (status, extra, body) = handler(&seen);
    let extra = extra.trim().lines().map(|l| format!("{}\r\n", l.trim())).collect::<String>();
    let head = format!("HTTP/1.1 {status} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&body));
}

/// Two servers and the configuration that makes names lead there.
struct World {
    outside: Server,
    inside: Server,
    /// What names were looked up, with ports.
    lookups: Arc<Mutex<Vec<(String, u16)>>>,
}

fn world(handler: impl Fn(&Seen) -> Reply + Clone + Send + Sync + 'static) -> World {
    World {
        outside: Server::start(handler.clone()),
        inside: Server::start(handler),
        lookups: Arc::default(),
    }
}

impl World {
    fn config(&self) -> ClientConfig {
        let (outside, inside, lookups) = (self.outside.addr, self.inside.addr, self.lookups.clone());
        ClientConfig {
            cache_budget_bytes: 0,
            test_address_spaces: vec![(outside, AddressSpace::Public)],
            test_resolver: Some(Arc::new(move |host, port| {
                lookups.lock().unwrap().push((host.to_owned(), port));
                host.ends_with(".test").then(|| vec![if host.contains("inside") { inside } else { outside }])
            })),
            ..ClientConfig::default()
        }
    }

    fn client(&self) -> Client {
        Client::new(self.config())
    }

    fn load(&self, url: &str) -> LoadedPage {
        PageLoader::with_config(self.config()).load(url, &LoadOptions::default()).unwrap()
    }
}

fn u(s: &str) -> Url {
    Url::parse(s).unwrap()
}

fn page(url: &str, headers: &[(&str, &str)]) -> PageSecurity {
    let headers: Vec<_> = headers.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    PageSecurity::new(&u(url), &headers, Some(AddressSpace::Public))
}

fn get(client: &Client, page: &PageSecurity, request: &SubresourceRequest) -> Result<SubresourceResponse, String> {
    fetch_subresource(client, page, request, Duration::from_secs(5), 1 << 20)
}

fn title(p: &LoadedPage) -> String {
    p.title().unwrap_or_default()
}

fn by_id(p: &LoadedPage, id: &str) -> String {
    let doc = &p.document;
    let node = doc.descendants(doc.root()).find(|&n| doc.attr(n, atoms::ID) == Some(id));
    node.map(|n| doc.text_content(n)).unwrap_or_default()
}

#[test]
fn cors_table() {
    let w = world(|r| {
        // The reply is spelled out in the query, with ';' between header lines.
        let query = r.url.split_once('?').map_or("", |q| q.1).replace("%20", " ");
        let (preflight, main) = query.split_once('!').unwrap_or((&query, &query));
        reply(&if r.method == "OPTIONS" { preflight } else { main }.replace(';', "\n"), "secret")
    });
    let client = w.client();
    const ME: &str = "access-control-allow-origin:http://a.test";
    let me_creds = format!("{ME};access-control-allow-credentials:true");
    let ok = |extra: &str| format!("{ME};{extra}!{ME}");
    use Credentials::{Include, SameOrigin};
    // server's headers (preflight!response), method, header, credentials, allowed, methods seen
    let cases: Vec<(String, &str, &str, Credentials, bool, &str)> = vec![
        (String::new(), "GET", "", SameOrigin, false, "GET"),
        ("access-control-allow-origin:*".into(), "GET", "", SameOrigin, true, "GET"),
        ("access-control-allow-origin:*".into(), "GET", "", Include, false, "GET"),
        (ME.into(), "GET", "", SameOrigin, true, "GET"),
        (ME.into(), "GET", "", Include, false, "GET"),
        (me_creds.clone(), "GET", "", Include, true, "GET"),
        (format!("{ME};access-control-allow-credentials:TRUE"), "GET", "", Include, false, "GET"),
        ("access-control-allow-origin:http://b.test".into(), "GET", "", SameOrigin, false, "GET"),
        ("access-control-allow-origin:null".into(), "GET", "", SameOrigin, false, "GET"),
        (format!("{ME};{ME}"), "GET", "", SameOrigin, false, "GET"),
        (String::new(), "POST", "content-type:text/plain", SameOrigin, false, "POST"),
        // These have to be announced; without consent the request itself is never sent.
        (String::new(), "POST", "content-type:application/json", SameOrigin, false, "OPTIONS"),
        (String::new(), "DELETE", "", SameOrigin, false, "OPTIONS"),
        (ME.into(), "DELETE", "", SameOrigin, false, "OPTIONS"),
        (ME.into(), "GET", "x-own:1", SameOrigin, false, "OPTIONS"),
        (ok("access-control-allow-methods:PUT,%20DELETE"), "DELETE", "", SameOrigin, true, "OPTIONS DELETE"),
        (ok("access-control-allow-methods:PUT"), "DELETE", "", SameOrigin, false, "OPTIONS"),
        (ok("access-control-allow-methods:*"), "DELETE", "", SameOrigin, true, "OPTIONS DELETE"),
        (ok("access-control-allow-headers:X-Own"), "GET", "x-own:1", SameOrigin, true, "OPTIONS GET"),
        (ok("access-control-allow-headers:*"), "GET", "x-own:1", SameOrigin, true, "OPTIONS GET"),
        (ok("access-control-allow-headers:*"), "GET", "authorization:x", SameOrigin, false, "OPTIONS"),
        (format!("{me_creds};access-control-allow-headers:*"), "GET", "x-own:1", Include, false, "OPTIONS"),
        (format!("{me_creds};access-control-allow-headers:x-own"), "GET", "x-own:1", Include, true, "OPTIONS GET"),
        // Allowed in advance, but the response itself says nothing.
        (format!("{ME};access-control-allow-headers:x-own!"), "GET", "x-own:1", SameOrigin, false, "OPTIONS GET"),
    ];
    for (i, (server, method, header, credentials, allowed, methods)) in cases.into_iter().enumerate() {
        let me = page("http://a.test/dir/page?q", &[]);
        let mut r = SubresourceRequest::new(u(&format!("http://b.test/{i}?{server}")), Destination::Connect);
        r.method = method.into();
        r.credentials = credentials;
        r.headers.extend(header.split_once(':').map(|(k, v)| (k.to_owned(), v.to_owned())));
        let got = get(&client, &me, &r);
        assert_eq!(got.is_ok(), allowed, "{i}: {server} {method} {header}: {got:?}");
        assert_eq!(got.is_err(), !me.warnings().is_empty(), "{i}");
        let seen = w.outside.take();
        assert_eq!(seen.iter().map(|s| s.method.as_str()).collect::<Vec<_>>().join(" "), methods, "{i}: {server}");
        for s in &seen {
            assert_eq!(s.header("origin"), Some("http://a.test"), "{i}");
            assert_eq!(s.header("referer"), Some("http://a.test/"), "{i}");
        }
        if methods.starts_with("OPTIONS") {
            assert_eq!(seen[0].header("access-control-request-method"), Some(method));
            assert_eq!(seen[0].header("access-control-request-headers"), header.split_once(':').map(|h| h.0));
            assert_eq!(seen[0].header("x-own").or(seen[0].header("authorization")), None);
        }
    }
    // Same origin: no consent needed, whatever the method.
    let mut r = SubresourceRequest::new(u("http://a.test/x"), Destination::Connect);
    r.method = "DELETE".into();
    let got = get(&client, &page("http://a.test/", &[]), &r).unwrap();
    assert_eq!((got.tainting, w.outside.urls()), (Tainting::Basic, vec!["DELETE http://a.test/x".to_owned()]));
    r.url = u("http://b.test/x");
    r.mode = RequestMode::SameOrigin;
    assert!(get(&client, &page("http://a.test/", &[]), &r).is_err() && w.outside.take().is_empty());
}

#[test]
fn preflights_are_remembered() {
    let w = world(|r| {
        let age = if r.url.ends_with("long") { "access-control-max-age: 60" } else { "access-control-max-age: 0" };
        reply(&format!("access-control-allow-origin: *\naccess-control-allow-methods: PUT\n{age}"), "")
    });
    let (client, me) = (w.client(), page("http://a.test/", &[]));
    let count = |path: &str, method: &str| {
        let mut r = SubresourceRequest::new(u(&format!("http://b.test/{path}")), Destination::Connect);
        r.method = method.into();
        let _ = get(&client, &me, &r);
        w.outside.take().iter().map(|s| s.method.clone()).collect::<Vec<_>>().join(" ")
    };
    assert_eq!(count("long", "PUT"), "OPTIONS PUT");
    assert_eq!(count("long", "PUT"), "PUT");
    assert_eq!(count("long", "DELETE"), "OPTIONS", "the answer covers PUT only");
    assert_eq!(count("none", "PUT"), "OPTIONS PUT");
    assert_eq!(count("none", "PUT"), "OPTIONS PUT");
}

#[test]
fn what_script_sees_of_a_response() {
    let w = world(|r| {
        let expose = if r.url.ends_with("star") { "*" } else { "X-Shown" };
        reply(
            &format!(
                "access-control-allow-origin: http://a.test\naccess-control-allow-credentials: true\n\
                 access-control-expose-headers: {expose}\ncontent-type: text/plain\nx-shown: 1\nx-hidden: 2\nset-cookie: s=1"
            ),
            "body",
        )
    });
    let (client, me) = (w.client(), page("http://a.test/", &[]));
    let see = |url: &str, mode, credentials| {
        let mut r = SubresourceRequest::new(u(url), Destination::Connect);
        (r.mode, r.credentials) = (mode, credentials);
        let got = get(&client, &me, &r).unwrap();
        let tainting = got.tainting;
        let r = got.filtered();
        let mut names: Vec<_> = r.headers.iter().map(|h| h.0.to_ascii_lowercase()).filter(|n| n.starts_with("x-") || n.contains("cookie") || n == "content-type").collect();
        names.sort();
        (tainting, r.status, r.body.len(), r.final_url.len(), names.join(" "))
    };
    use {Credentials::*, RequestMode::{Cors, NoCors}};
    assert_eq!(see("http://a.test/", Cors, SameOrigin), (Tainting::Basic, 200, 4, 14, "content-type x-hidden x-shown".into()));
    assert_eq!(see("http://b.test/", Cors, SameOrigin), (Tainting::Cors, 200, 4, 14, "content-type x-shown".into()));
    assert_eq!(see("http://b.test/star", Cors, Omit), (Tainting::Cors, 200, 4, 18, "content-type x-hidden x-shown".into()));
    assert_eq!(see("http://b.test/star", Cors, Include), (Tainting::Cors, 200, 4, 18, "content-type".into()));
    assert_eq!(see("http://b.test/", NoCors, Include), (Tainting::Opaque, 0, 0, 0, String::new()));
}

#[test]
fn redirects() {
    // Hops are spelled out in the path: /b.test/c.test/end
    let w = world(|r| {
        let rest = r.url.splitn(4, '/').nth(3).unwrap_or("");
        let cors = format!("access-control-allow-origin: {}", r.header("origin").unwrap_or("*"));
        match rest.split_once('/') {
            Some((to, rest)) => {
                let to = if to == "file" { "file:///etc/hosts".into() } else { format!("http://{to}/{rest}") };
                (302, format!("location: {to}\n{cors}"), vec![])
            }
            None if rest == "loop" => (302, format!("location: /loop\n{cors}"), vec![]),
            None if rest == "mute" => reply("", "x"),
            None => reply(&cors, "x"),
        }
    });
    let client = w.client();
    // Where the page asks, allowed, `Origin` sent on each hop
    let cases = [
        ("http://a.test/a.test/end", true, "- -"),
        ("http://a.test/b.test/end", true, "- http://a.test"),
        ("http://b.test/b.test/end", true, "http://a.test http://a.test"),
        // The second origin did not choose the third: nobody is named.
        ("http://b.test/c.test/end", true, "http://a.test null"),
        ("http://b.test/a.test/end", true, "http://a.test null"),
        ("http://a.test/b.test/mute", false, "- http://a.test"),
        ("http://a.test/u:p@b.test/end", false, "-"),
        ("http://a.test/file/x", false, "-"),
    ];
    for (url, allowed, origins) in cases {
        let me = page("http://a.test/", &[]);
        let mut r = SubresourceRequest::new(u(url), Destination::Connect);
        r.headers.push(("Authorization".into(), "t".into()));
        r.headers.retain(|_| url.starts_with("http://a.test"));
        let got = get(&client, &me, &r);
        assert_eq!(got.is_ok(), allowed, "{url}: {got:?}");
        assert!(got.is_err() || got.unwrap().redirected);
        let seen = w.outside.take();
        let sent: Vec<_> = seen.iter().map(|s| s.header("origin").unwrap_or("-")).collect();
        assert_eq!(sent.join(" "), origins, "{url}");
        for s in &seen {
            assert!(s.header("authorization").is_none() || s.url.starts_with("http://a.test/"), "{s:?}");
        }
    }
    let r = SubresourceRequest::new(u("http://b.test/loop"), Destination::Connect);
    assert!(get(&client, &page("http://a.test/", &[]), &r).is_err());
    assert_eq!(w.outside.take().len(), 21);
    // A form post turns into a GET on 302.
    let mut r = SubresourceRequest::new(u("http://a.test/a.test/end"), Destination::Connect);
    (r.method, r.body) = ("POST".into(), b"data".to_vec());
    get(&client, &page("http://a.test/", &[]), &r).unwrap();
    let seen = w.outside.take();
    assert_eq!((seen[0].body.as_str(), seen[1].method.as_str(), seen[1].body.as_str()), ("data", "GET", ""));
}

#[test]
fn the_private_network() {
    let w = world(|r| {
        if r.url.ends_with("/go") {
            return (302, "location: http://inside.test/x\naccess-control-allow-origin: *".into(), vec![]);
        }
        reply("access-control-allow-origin: *\ncontent-type: text/javascript", "1")
    });
    let client = w.client();
    let loopback = format!("http://127.0.0.1:{}/x", w.inside.addr.port());
    let named = format!("http://localhost:{}/x", w.inside.addr.port());
    let all = [Destination::Script, Destination::Module, Destination::Style, Destination::Image, Destination::Connect];
    for url in ["http://inside.test/x", "http://a.test/go", &loopback, &named] {
        for destination in all {
            let me = page("http://a.test/", &[]);
            let got = get(&client, &me, &SubresourceRequest::new(u(url), destination));
            assert!(got.is_err() && me.warnings().len() == 1, "{url} {destination:?}: {got:?}");
        }
    }
    assert!(w.inside.take().is_empty(), "nothing may arrive, not even a preflight");
    // The same from a page that is itself inside.
    let local = PageSecurity::new(&u("http://inside.test/"), &[], Some(AddressSpace::Loopback));
    for url in ["http://inside.test/x", "http://a.test/go", &loopback] {
        assert!(get(&client, &local, &SubresourceRequest::new(u(url), Destination::Connect)).is_ok(), "{url}");
    }
    // Unknown origin of the document (a proxy): the strict case.
    let unknown = PageSecurity::new(&u("http://a.test/"), &[], None);
    assert!(get(&client, &unknown, &SubresourceRequest::new(u(&loopback), Destination::Connect)).is_err());
}

#[test]
fn navigations_into_the_private_network() {
    let w = world(|r| match r.url.ends_with("/go") {
        true => (302, "location: http://inside.test/x".into(), vec![]),
        false => reply("content-type: text/html", "<title>here</title>"),
    });
    let loader = PageLoader::with_config(w.config());
    let load = |from: Option<Initiator>, url: &str| {
        let got = loader.load(url, &LoadOptions { initiator: from, ..LoadOptions::default() });
        got.map(|p| title(&p)).map_err(|e| e.to_string())
    };
    let outside = page("http://a.test/", &[]);
    let inside = PageSecurity::new(&u("http://inside.test/"), &[], Some(AddressSpace::Loopback));
    let literal = format!("http://127.0.0.1:{}/x", w.inside.addr.port());
    for url in ["http://inside.test/x", "http://a.test/go", &literal] {
        for from in [outside.as_initiator(), outside.as_form_initiator(), Initiator::again(u(url), AddressSpace::Public)] {
            let got = load(Some(from), url);
            assert!(got.as_ref().is_err_and(|e| e.contains("more private network")), "{url}: {got:?}");
        }
        assert!(w.inside.take().is_empty(), "{url}: nothing may arrive");
        // Typed by the user, or from a page that is inside too.
        for from in [None, Some(inside.as_initiator()), Some(Initiator::again(u(url), AddressSpace::Loopback))] {
            assert_eq!(load(from, url).as_deref(), Ok("here"), "{url}");
        }
        w.inside.take();
    }
    assert_eq!(load(Some(outside.as_initiator()), "http://b.test/").as_deref(), Ok("here"));
    assert_eq!(load(Some(inside.as_initiator()), "http://b.test/").as_deref(), Ok("here"));
}

#[test]
fn where_forms_may_go() {
    let w = world(|r| match r.url.split_once("?to=") {
        Some((_, to)) => (302, format!("location: {to}"), vec![]),
        None => reply("content-type: text/html", ""),
    });
    let loader = PageLoader::with_config(w.config());
    const CSP: &str = "Content-Security-Policy";
    // Policy, where the form goes, whether that is allowed.
    let cases = [
        ("form-action 'self'", "http://a.test/x", true),
        ("form-action 'self'", "http://b.test/x", false),
        ("form-action 'self'", "http://a.test/?to=http://b.test/x", false),
        ("form-action 'self' b.test/pay", "http://a.test/?to=http://b.test/x", true),
        ("form-action 'none'", "http://a.test/x", false),
        ("default-src 'none'", "http://b.test/x", true),
        ("form-action b.test, form-action a.test", "http://b.test/x", false),
    ];
    for (policy, url, want) in cases {
        for name in [CSP, "Content-Security-Policy-Report-Only"] {
            let me = page("http://a.test/", &[(name, policy)]);
            let load = |from| loader.load(url, &LoadOptions { initiator: Some(from), ..LoadOptions::default() });
            let got = load(me.as_form_initiator());
            assert_eq!(got.is_ok(), want || name != CSP, "{name} {policy} {url}");
            let refused = w.outside.take();
            assert!(want || name != CSP || refused.iter().all(|r| r.url.starts_with("http://a.test/?")), "{refused:?}");
            assert!(load(me.as_initiator()).is_ok(), "links are not forms: {policy} {url}");
            w.outside.take();
        }
    }
}

#[test]
fn dns_rebinding() {
    let html = r#"<title>-</title><script src="/first.js"></script>
        <script>setTimeout(() => fetch('/data').then(r => r.text()).then(t => { document.title = 'read ' + t },
          e => { document.title = e.name + ': ' + e.message }), 50)</script>"#;
    let handler = move |r: &Seen| match r.url.rsplit('/').next() {
        Some("") => reply("content-type: text/html", html),
        Some("first.js") => reply("content-type: text/javascript", ""),
        _ => reply("content-type: text/plain", "secret"),
    };
    let w = world(handler);
    // The page is from the outside server. Once it is there, its name points inside.
    let (outside, inside) = (w.outside.addr, w.inside.addr);
    let seen = w.outside.log.clone();
    let config = ClientConfig {
        test_resolver: Some(Arc::new(move |_, _| {
            let loaded = seen.lock().unwrap().iter().any(|r| r.url.ends_with("first.js"));
            Some(vec![if loaded { inside } else { outside }])
        })),
        ..w.config()
    };
    let p = PageLoader::with_config(config).load("http://rebind.test/", &LoadOptions::default()).unwrap();
    assert_eq!(title(&p), "TypeError: Failed to fetch: network error");
    assert!(w.inside.take().is_empty());
    assert!(p.security.warnings().iter().any(|m| m.contains("private network")), "{:?}", p.security.warnings());
}

#[test]
fn scripts_of_a_page() {
    let html = r#"<title>-</title><p id=log></p><script>
        const note = (name) => [r => { log.textContent += name + ' ok;' }, e => { log.textContent += name + ' ' + e.message + ';' }];
        const all = [
          fetch('/own').then(...note('own')),
          fetch('http://b.test/closed').then(...note('closed')),
          fetch('http://b.test/open').then(...note('open')),
          fetch('http://b.test/closed', { method: 'PUT' }).then(...note('put')),
          fetch('http://inside.test/open').then(...note('inside')),
          import('http://b.test/closed').then(...note('import')),
          import('http://b.test/open').then(...note('import-open')),
          new Promise(done => { const x = new XMLHttpRequest(); x.onload = () => done(note('xhr')[0]()); x.onerror = () => { log.textContent += 'xhr error;'; done() };
            x.open('GET', 'http://b.test/closed'); x.send(); }),
        ];
        Promise.all(all).then(() => { document.title = 'done' });</script>"#;
    let w = world(move |r| {
        if r.url == "http://a.test/" {
            return reply("content-type: text/html", html);
        }
        let open = if r.url.ends_with("open") { "access-control-allow-origin: *" } else { "x: y" };
        reply(&format!("content-type: text/javascript\n{open}"), "1")
    });
    let p = w.load("http://a.test/");
    let log = by_id(&p, "log");
    assert_eq!(title(&p), "done", "{log}");
    for part in ["own ok", "open ok", "import-open ok", "xhr error", "closed Failed to fetch: network error", "put Failed to fetch: network error", "inside Failed to fetch: network error"] {
        assert!(log.contains(&format!("{part};")), "{part}: {log}");
    }
    assert!(!log.contains(";import ok") && !log.starts_with("import ok"), "{log}");
    let sent = w.outside.urls();
    assert!(sent.contains(&"GET http://b.test/closed".into()) && sent.contains(&"OPTIONS http://b.test/closed".into()));
    assert!(!sent.contains(&"PUT http://b.test/closed".into()));
    assert!(w.inside.take().is_empty());
    assert!(p.security.warnings().len() >= 3);
}

/// Notes in which context cookies were asked for and offered.
#[derive(Default)]
struct Contexts(Mutex<Vec<(String, &'static str, CookieContext)>>);

impl CookieJar for Contexts {
    fn cookies_for(&self, _: &Url) -> Option<String> {
        None
    }
    fn store(&self, _: &Url, _: &[String]) {}
    fn cookies_in(&self, url: &Url, ctx: CookieContext) -> Option<String> {
        self.0.lock().unwrap().push((url.host_str().unwrap().into(), "send", ctx));
        Some("k=v".into())
    }
    fn store_in(&self, url: &Url, _: &[String], ctx: CookieContext) {
        self.0.lock().unwrap().push((url.host_str().unwrap().into(), "store", ctx));
    }
}

#[test]
fn cookie_contexts() {
    use {CookieContext::*, Credentials::*, RequestMode::{Cors, NoCors}};
    let w = world(|r| {
        let cors = format!("access-control-allow-origin: {}\naccess-control-allow-credentials: true", r.header("origin").unwrap_or("*"));
        reply(&format!("{cors}\nset-cookie: x=1"), "")
    });
    // target, mode, credentials, context
    let cases = [
        ("http://a.test/", NoCors, Include, Some(SameSite)),
        ("http://img.a.test/", NoCors, Include, Some(SameSite)),
        ("http://b.test/", NoCors, Include, Some(CrossSiteSubresource)),
        ("http://a.test/", Cors, SameOrigin, Some(SameSite)),
        ("http://img.a.test/", Cors, SameOrigin, None),
        ("http://img.a.test/", Cors, Include, Some(SameSite)),
        ("http://b.test/", Cors, SameOrigin, None),
        ("http://b.test/", Cors, Include, Some(CrossSiteSubresource)),
        ("http://a.test/", Cors, Omit, None),
    ];
    for (url, mode, credentials, want) in cases {
        let jar = Arc::new(Contexts::default());
        let client = Client::new(ClientConfig { cookie_jar: Some(jar.clone()), ..w.config() });
        let mut r = SubresourceRequest::new(u(url), Destination::Image);
        (r.mode, r.credentials) = (mode, credentials);
        get(&client, &page("http://a.test/", &[]), &r).unwrap();
        let host = u(url).host_str().unwrap().to_owned();
        let calls = jar.0.lock().unwrap().clone();
        let expected: Vec<_> = want.into_iter().flat_map(|c| [(host.clone(), "send", c), (host.clone(), "store", c)]).collect();
        assert_eq!(calls, expected, "{url} {mode:?} {credentials:?}");
        assert_eq!(w.outside.take()[0].header("cookie").is_some(), want.is_some());
    }
}

#[test]
fn cookies_of_documents_and_subresources() {
    let html = r#"<title>-</title><link rel=stylesheet href="/s.css"><img src="http://b.test/i.png">
        <script>document.title = 'cookies: ' + document.cookie; fetch('/api')</script>"#;
    let w = world(move |r| {
        if r.url.ends_with("/set") {
            return reply("set-cookie: strict=1; SameSite=Strict\nset-cookie: plain=1\nset-cookie: h=1; HttpOnly\ncontent-type: text/html", "");
        }
        let mime = if r.url.ends_with(".css") { "text/css" } else { "text/html" };
        reply(&format!("content-type: {mime}"), html)
    });
    let jar = Arc::new(MemoryCookieJar::new());
    let loader = PageLoader::with_config(ClientConfig { cookie_jar: Some(jar.clone()), ..w.config() })
        .with_script_cookies(jar);
    let mut opts = LoadOptions::default();
    loader.load("http://a.test/set", &opts).unwrap();
    loader.load("http://b.test/set", &opts).unwrap();
    w.outside.take();
    let cookies = |w: &World| -> Vec<(String, String)> {
        let mut all: Vec<_> = w.outside.take().iter().map(|r| (r.url.clone(), r.header("cookie").unwrap_or("-").to_owned())).collect();
        all.sort();
        all
    };
    let everything = "strict=1; plain=1; h=1".to_owned();
    let p = loader.load("http://a.test/", &opts).unwrap();
    assert_eq!(title(&p), "cookies: strict=1; plain=1", "all but the HttpOnly one");
    assert_eq!(cookies(&w), [
        ("http://a.test/".to_owned(), everything.clone()),
        ("http://a.test/api".into(), everything.clone()),
        ("http://a.test/s.css".into(), everything.clone()),
        ("http://b.test/i.png".into(), "-".into()),
    ]);
    // Through a link: Strict cookies stay behind only if the link is on another site.
    opts.scripts.enabled = false;
    opts.load_images = false;
    for (from, want, referer) in [("http://b.test/x?q", "plain=1; h=1", "http://b.test/"), ("http://www.a.test/x", &everything, "http://www.a.test/")] {
        opts.initiator = Some(page(from, &[]).as_initiator());
        loader.load("http://a.test/", &opts).unwrap();
        let first = w.outside.take().remove(0);
        assert_eq!((first.header("cookie"), first.header("referer")), (Some(want), Some(referer)), "{from}");
    }
    // Nor may the web open files.
    assert!(loader.load("file:///etc/hosts", &opts).is_err());
    assert!(loader.load("data:text/html,x", &opts).is_err());
}

#[test]
fn mixed_content() {
    let w = world(|_| reply("content-type: text/css\naccess-control-allow-origin: *", ""));
    let upgrade = [("Content-Security-Policy", "upgrade-insecure-requests")];
    // page headers, destination, target, port looked up (None: refused before that)
    use Destination::*;
    let cases = [
        (&[][..], Script, "http://b.test/", None),
        (&[], Module, "http://b.test/", None),
        (&[], Style, "http://b.test/", None),
        (&[], Connect, "http://b.test/", None),
        (&[], Image, "http://b.test/", Some(443)),
        (&[], Image, "http://1.2.3.4/", None),
        (&[], Script, "https://b.test/", Some(443)),
        (&upgrade, Script, "http://b.test/", Some(443)),
        (&upgrade, Connect, "http://b.test:8000/", Some(8000)),
    ];
    for (headers, destination, url, port) in cases {
        let (me, client) = (page("https://a.test/", headers), w.client());
        // The server speaks no TLS, so even upgraded requests fail; what counts is what was tried.
        assert!(get(&client, &me, &SubresourceRequest::new(u(url), destination)).is_err());
        let tried: Vec<u16> = w.lookups.lock().unwrap().drain(..).map(|l| l.1).collect();
        assert_eq!(tried.first().copied(), port, "{destination:?} {url}");
        assert_eq!(me.warnings().is_empty(), url.starts_with("https"), "{destination:?} {url}: {:?}", me.warnings());
    }
    assert!(w.outside.take().is_empty(), "nothing went out in the clear");
    // Not mixed: the page itself is not secure.
    assert!(get(&w.client(), &page("http://a.test/", &[]), &SubresourceRequest::new(u("http://b.test/"), Style)).is_ok());
}

#[test]
fn integrity_types_and_resource_policy() {
    const HASH: &str = "sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0="; // of "abc"
    let w = world(|r| {
        let query = r.url.split_once('?').map_or("", |q| q.1);
        reply(&query.replace(';', "\n"), "abc")
    });
    let client = w.client();
    use {Destination::*, RequestMode::{Cors, NoCors}};
    let wrong = HASH.replace("ung", "xxx");
    const OPEN: &str = "access-control-allow-origin:*";
    const NOSNIFF: &str = "x-content-type-options:nosniff";
    // host, headers of the server, destination, mode, integrity, allowed
    let cases = [
        ("a.test", "", Script, NoCors, HASH, true),
        ("a.test", "", Script, NoCors, wrong.as_str(), false),
        ("a.test", "", Style, NoCors, wrong.as_str(), false),
        ("b.test", OPEN, Script, Cors, HASH, true),
        ("b.test", OPEN, Script, Cors, wrong.as_str(), false),
        // Without CORS a match would tell the page what the content is.
        ("b.test", OPEN, Script, NoCors, HASH, false),
        ("b.test", OPEN, Script, NoCors, "", true),
        ("a.test", "content-type:text/plain", Script, NoCors, "", true),
        ("a.test", &format!("content-type:text/plain;{NOSNIFF}"), Script, NoCors, "", false),
        ("a.test", &format!("content-type:text/plain;{NOSNIFF}"), Style, NoCors, "", false),
        ("a.test", "content-type:image/png", Script, NoCors, "", false),
        ("b.test", "cross-origin-resource-policy:same-origin", Image, NoCors, "", false),
        ("a.test", "cross-origin-resource-policy:same-origin", Image, NoCors, "", true),
        ("img.a.test", "cross-origin-resource-policy:same-origin", Image, NoCors, "", false),
        ("img.a.test", "cross-origin-resource-policy:same-site", Image, NoCors, "", true),
        ("b.test", "cross-origin-resource-policy:same-site", Image, NoCors, "", false),
        ("b.test", "cross-origin-resource-policy:cross-origin", Image, NoCors, "", true),
        ("b.test", &format!("{OPEN};cross-origin-resource-policy:same-origin"), Image, Cors, "", true),
    ];
    for (host, headers, destination, mode, integrity, want) in cases {
        let mut r = SubresourceRequest::new(u(&format!("http://{host}/?{headers}")), destination);
        r.mode = mode;
        if mode == Cors {
            r.credentials = Credentials::SameOrigin; // as with crossorigin="anonymous"
        }
        r.integrity.push(integrity.to_owned());
        let got = get(&client, &page("http://a.test/", &[]), &r);
        assert_eq!(got.is_ok(), want, "{host} {headers} {destination:?} {mode:?} {integrity}: {got:?}");
    }
}

#[test]
fn pages_with_a_policy() {
    // Policy, then what of the page works: scripts and handlers by letter, then the resources fetched.
    let html = r#"<title></title><link rel=stylesheet href="http://b.test/s.css"><base href="http://c.test/">
        <img src="http://b.test/i.png"><p id=p>.</p>
        <script>p.textContent += 'i'</script><script nonce=n>p.textContent += 'n'</script>
        <script src="http://b.test/x.js"></script>
        <script nonce=n>
          try { if (eval('1') + new Function('return 1')() + (async () => {}).constructor('')) p.textContent += 'e' } catch (e) { p.title = e.name }
          fetch('http://b.test/f').then(() => { p.textContent += 'f' }, () => {});
          const s = document.createElement('script'); s.src = 'http://b.test/late.js'; document.head.append(s);
        </script>
        <body onload="p.textContent += 'h'">"#;
    let run = |policy: &'static str| {
        let w = world(move |r| match r.url.rsplit('/').next() {
            Some("") => reply(&format!("content-type: text/html\ncontent-security-policy: {policy}"), html),
            Some("x.js") => reply("content-type: text/javascript", "p.textContent += 'x'"),
            Some("late.js") => reply("content-type: text/javascript", "p.textContent += 'l'"),
            Some("s.css") => reply("content-type: text/css", ""),
            _ => reply("access-control-allow-origin: *", ""),
        });
        let p = w.load("http://a.test/");
        let title = p.document.descendants(p.document.root()).find_map(|n| p.document.attr(n, atoms::TITLE)).map(str::to_owned);
        let mut letters: Vec<char> = by_id(&p, "p").chars().skip(1).collect();
        letters.sort_unstable();
        let mut files: Vec<_> = w.outside.take().iter().skip(1).map(|r| r.url.rsplit('/').next().unwrap().to_owned()).collect();
        files.sort();
        let base = if p.base_url.host_str() == Some("c.test") { "+base" } else { "" };
        (letters.into_iter().collect::<String>(), files.join(" ") + base, p.security.warnings().len(), title)
    };
    let all = "f i.png late.js s.css x.js+base";
    // policy, what ran, what was fetched
    let cases = [
        ("frame-ancestors 'none'", "efhilnx", all),
        ("script-src 'unsafe-inline' 'unsafe-eval' b.test", "efhilnx", all),
        ("script-src 'unsafe-inline' b.test", "fhilnx", all),
        ("script-src 'nonce-n'", "fn", "f i.png s.css+base"),
        ("script-src 'nonce-n' 'strict-dynamic' b.test", "fln", "f i.png late.js s.css+base"),
        ("script-src 'nonce-n' b.test/x.js", "fnx", "f i.png s.css x.js+base"),
        ("script-src 'self'", "", "i.png s.css+base"),
        ("connect-src 'none'", "ehilnx", "i.png late.js s.css x.js+base"),
        ("img-src 'self'; style-src b.test", "efhilnx", "f late.js s.css x.js+base"),
        ("style-src 'none'", "efhilnx", "f i.png late.js x.js+base"),
        ("base-uri 'self'", "efhilnx", "f i.png late.js s.css x.js"),
        ("default-src 'none'", "", "+base"),
        ("sandbox", "", "i.png s.css+base"),
    ];
    for (policy, ran, fetched) in cases {
        let (letters, files, warnings, title) = run(policy);
        assert!(title.is_none_or(|t| t == "EvalError"), "{policy}");
        assert_eq!((letters.as_str(), files.as_str()), (ran, fetched), "{policy}");
        // A refused `eval` is an exception in the page, not a warning.
        assert_eq!(warnings == 0, ran.len() >= 6 && fetched == all || policy == "sandbox", "{policy}");
    }
}

#[test]
fn the_compiler_is_out_of_reach() {
    // Each entry is a way to turn a string into code.
    let html = r#"<title></title><p id=p></p><script nonce=n>
        const out = [], attempt = (name, f) => { try { f(); out.push(name) } catch (e) { out.push(e.name) } };
        attempt('eval', () => eval('1')); attempt('indirect', () => (0, eval)('1'));
        attempt('Function', () => Function('1')); attempt('new', () => new Function('1'));
        attempt('constructor', () => (() => {}).constructor('1'));
        attempt('async', () => (async () => {}).constructor('1'));
        attempt('generator', () => (function* () {}).constructor('1'));
        attempt('parent', () => Object.getPrototypeOf((async () => {}).constructor)('1'));
        attempt('construct', () => Reflect.construct(Function, ['1']));
        attempt('timer', () => setTimeout('1'));
        out.push(eval(7), (() => {}) instanceof Function, typeof Function.prototype.call);
        p.innerHTML = '<b onclick="hit = 1">x</b>'; window.hit = 0; p.firstChild.click(); out.push(hit);
        setTimeout((x) => { out.push(x); document.title = out.join(' ') }, 1, 'arg');</script>"#;
    let run = |policy: &'static str| {
        let w = world(move |_| reply(&format!("content-type: text/html\ncontent-security-policy: {policy}"), html));
        title(&w.load("http://a.test/"))
    };
    let free = "eval indirect Function new constructor async generator parent construct timer 7 true function";
    let refused = "EvalError EvalError EvalError EvalError EvalError EvalError EvalError EvalError EvalError EvalError 7 true function";
    assert_eq!(run("img-src *"), format!("{free} 1 arg"));
    assert_eq!(run("script-src 'unsafe-inline'"), format!("{refused} 1 arg"));
    assert_eq!(run("script-src 'nonce-n'"), format!("{refused} 0 arg"));
    assert_eq!(run("script-src 'nonce-n' 'unsafe-eval'"), format!("{free} 0 arg"));
}

#[test]
fn local_files() {
    let w = world(|_| reply("access-control-allow-origin: *", ""));
    let dir = std::env::temp_dir().join(format!("leanium-security-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let html = format!(
        r#"<title></title><p id=p></p><script src="x.js"></script><script>
        const base = location.href.slice(0, location.href.lastIndexOf('/') + 1);
        fetch(base + 'other.txt', {{ mode: 'no-cors' }}).then(async (r) => {{ p.textContent += 'no-cors ' + r.type + await r.text() }}, () => {{ p.textContent += 'no;' }});
        for (const url of ['other.txt', 'http://a.test/', 'http://127.0.0.1:{}/', 'data:,ok'])
          fetch(url).then(() => {{ p.textContent += 'read ' + url + ';' }}, () => {{ p.textContent += 'no;' }})</script>"#,
        w.inside.addr.port()
    );
    std::fs::write(dir.join("p.html"), html).unwrap();
    std::fs::write(dir.join("x.js"), "document.title = 'ran'").unwrap();
    std::fs::write(dir.join("other.txt"), "secret").unwrap();
    let p = w.load(dir.join("p.html").to_str().unwrap());
    let local = PageSecurity::new(&Url::from_file_path(dir.join("p.html")).unwrap(), &[], None);
    let media = SubresourceRequest::new(
        Url::from_file_path(dir.join("other.txt")).unwrap(),
        Destination::Media,
    );
    let answer = get(&w.client(), &local, &media).unwrap();
    assert_eq!(answer.tainting, Tainting::Opaque);
    assert!(answer.clone().filtered().body.is_empty());
    assert_eq!(answer.into_internal().body, b"secret");
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(title(&p), "ran");
    let text = by_id(&p, "p");
    assert_eq!((text.matches("no;").count(), text.contains("read data:,ok;")), (4, true), "{text}");
    assert!(w.outside.take().is_empty() && w.inside.take().is_empty());
    // And a page from the web cannot use files at all.
    let me = page("http://a.test/", &[]);
    for destination in [Destination::Image, Destination::Script, Destination::Connect, Destination::Media] {
        assert!(get(&w.client(), &me, &SubresourceRequest::new(u("file:///etc/hosts"), destination)).is_err());
    }
}

#[test]
fn malformed_headers_do_no_harm() {
    let w = world(|r| {
        let junk = r.url.split_once('?').map_or("", |q| q.1);
        let names = ["access-control-allow-origin", "access-control-allow-methods", "access-control-allow-headers", "access-control-max-age", "cross-origin-resource-policy", "content-type", "x-content-type-options", "referrer-policy", "content-security-policy", "set-cookie"];
        reply(&names.map(|n| format!("{n}: {junk}")).join("\n"), "<title>t</title><p style=x onclick=y>")
    });
    let client = w.client();
    for junk in ["", ",", ";;;", "\"", "'nonce-", "'sha256-'", "*:*://*/*", "99999999999999999999999", "-1", "=", "[::", "a,,b", "%F0%9F%92%A9"] {
        let url = format!("http://b.test/?{junk}");
        for destination in [Destination::Style, Destination::Module, Destination::Connect] {
            let mut r = SubresourceRequest::new(u(&url), destination);
            (r.method, r.integrity) = ("PUT".into(), vec![junk.to_owned()]);
            let _ = get(&client, &page("http://a.test/", &[("content-security-policy", junk)]), &r);
        }
        w.load(&url);
    }
}

/// Loads a page whose script puts words into `out`; gives them back.
fn script(w: &World, headers: &'static str, body: &str) -> (Vec<String>, LoadedPage) {
    let config = w.config();
    let page = PageLoader::with_config(config).load(&page_url(headers, body), &LoadOptions::default()).unwrap();
    (title(&page).split('|').map(|x| x.trim().to_owned()).collect(), page)
}

/// The test servers send this page back: headers and body travel in the URL.
fn page_url(headers: &str, body: &str) -> String {
    let mut url = u("http://a.test/page");
    url.query_pairs_mut().append_pair("h", headers).append_pair("b", body);
    url.to_string()
}

/// A server for `script`; other paths go to `rest`.
fn echo(rest: impl Fn(&Seen) -> Reply + Clone + Send + Sync + 'static) -> World {
    world(move |r| {
        let url = u(&r.url);
        if url.path() != "/page" {
            return rest(r);
        }
        let get = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned()).unwrap_or_default();
        reply(&format!("content-type: text/html\n{}", get("h")), &get("b"))
    })
}

const OUT: &str = "<title></title><body><script nonce=n>const out = [], put = (...x) => { out.push(x.join(' ')); document.title = out.join('|') };</script>";

#[test]
fn request_options_of_scripts_are_kept() {
    let w = echo(|r| {
        let path = u(&r.url).path().to_owned();
        match path.as_str() {
            "/go" => (302, "location: /end\naccess-control-allow-origin: *".into(), Vec::new()),
            "/cred" => reply("access-control-allow-origin: http://a.test\naccess-control-allow-credentials: true\nx-hidden: 1\nx-shown: 2\naccess-control-expose-headers: x-shown", "cred"),
            "/closed" => reply("x-secret: 1", "secret"),
            _ => reply("access-control-allow-origin: *", "text"),
        }
    });
    let body = format!(
        "{OUT}<script>
        const show = async (name, url, init) => {{
          try {{
            const r = await fetch(url, init);
            put(name, r.type, r.status, r.url || '-', r.redirected, [...r.headers.keys()].filter((k) => k[0] === 'x').join() || '-', await r.text());
          }} catch (e) {{ put(name, e.name) }}
        }};
        (async () => {{
          await show('plain', '/end');
          await show('cors', 'http://www.a.test/cred');
          await show('include', 'http://www.a.test/cred', {{ credentials: 'include' }});
          await show('omit', '/end?omit', {{ credentials: 'omit' }});
          await show('closed', 'http://b.test/closed');
          await show('opaque', 'http://b.test/closed', {{ mode: 'no-cors', headers: {{ 'x-a': 'b' }} }});
          await show('same', 'http://b.test/end', {{ mode: 'same-origin' }});
          await show('follow', '/go');
          await show('error', '/go', {{ redirect: 'error' }});
          await show('manual', '/go', {{ redirect: 'manual' }});
          await show('integrity', '/end?i', {{ integrity: 'sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=' }});
          await show('none', '/end?none', {{ referrer: '' }});
          await show('other', '/end?other', {{ referrer: '/elsewhere?x' }});
          await show('policy', '/end?policy', {{ referrerPolicy: 'origin' }});
          await show('fresh', '/end?fresh', {{ cache: 'no-store' }});
          await show('cached', '/end?cached', {{ cache: 'only-if-cached', mode: 'same-origin' }});
          await show('bytes', '/end?bytes', {{ method: 'POST', body: new Uint8Array([104, 105]) }});
          const x = new XMLHttpRequest(); x.open('GET', 'http://www.a.test/cred?xhr'); x.withCredentials = true;
          x.onloadend = () => put('xhr', x.status, x.responseText); x.send();
        }})()</script>"
    );
    let jar = Arc::new(MemoryCookieJar::new());
    jar.store(&u("http://a.test/"), &["c=1; Domain=a.test".into()]);
    let loader = PageLoader::with_config(ClientConfig { cookie_jar: Some(jar), ..w.config() });
    let page = loader.load(&page_url("", &body), &LoadOptions::default()).unwrap();
    let title = title(&page);
    let out: Vec<_> = title.split('|').map(str::trim).collect();
    assert_eq!(
        out,
        [
            "plain basic 200 http://a.test/end false - text",
            "cors cors 200 http://www.a.test/cred false x-shown cred",
            "include cors 200 http://www.a.test/cred false x-shown cred",
            "omit basic 200 http://a.test/end?omit false - text",
            "closed TypeError",
            "opaque opaque 0 - false -",
            "same TypeError",
            "follow basic 200 http://a.test/end true - text",
            "error TypeError",
            "manual opaqueredirect 0 http://a.test/go false -",
            "integrity TypeError",
            "none basic 200 http://a.test/end?none false - text",
            "other basic 200 http://a.test/end?other false - text",
            "policy basic 200 http://a.test/end?policy false - text",
            "fresh basic 200 http://a.test/end?fresh false - text",
            "cached TypeError",
            "bytes basic 200 http://a.test/end?bytes false - text",
            "xhr 200 cred",
        ]
    );
    let seen = w.outside.take();
    let sent = |url: &str| -> Vec<&Seen> { seen.iter().filter(|r| r.url == url).collect() };
    let header = |url: &str, name: &str| sent(url)[0].header(name).unwrap_or("-").to_owned();
    let cookies: Vec<_> = sent("http://www.a.test/cred").iter().map(|r| r.header("cookie")).collect();
    assert_eq!(cookies, [None, Some("c=1")]);
    assert_eq!(header("http://www.a.test/cred?xhr", "cookie"), "c=1");
    assert_eq!(header("http://a.test/end?omit", "cookie"), "-");
    assert_eq!(header("http://a.test/end?none", "referer"), "-");
    assert_eq!(header("http://a.test/end?other", "referer"), "http://a.test/elsewhere?x");
    assert_eq!(header("http://a.test/end?policy", "referer"), "http://a.test/");
    assert_eq!(header("http://a.test/end?fresh", "cache-control"), "no-cache");
    assert_eq!(sent("http://a.test/end?bytes")[0].body, "hi");
    let opaque = sent("http://b.test/closed")[1];
    assert_eq!((opaque.header("origin"), opaque.header("x-a")), (None, None));
    assert!(sent("http://b.test/end").is_empty());
    assert!(seen.iter().all(|r| r.headers.iter().all(|(k, _)| !k.contains("leanium"))));
}

#[test]
fn cookies_of_scripts_are_sent() {
    let w = echo(|r| reply("content-type: text/plain", r.header("cookie").unwrap_or("-")));
    let body = format!(
        "{OUT}<script>
        document.cookie = 'a=1'; document.cookie = 'b=2; Path=/api'; document.cookie = 'h=3; HttpOnly';
        document.cookie = 's=4; Secure'; document.cookie = 'd=5; Domain=test'; document.cookie = 'e=6; Domain=b.test';
        document.cookie = 'gone=7'; document.cookie = 'gone=; Max-Age=0'; document.cookie = 'wide=8; Domain=a.test';
        document.cookie = 'big=' + 'x'.repeat(5000); document.cookie = 'inject=1\\r\\nx: y';
        put(document.cookie);
        for (let i = 0; i < 200; i++) document.cookie = `n${{i}}=1; Path=/many`;
        fetch('/api').then((r) => r.text()).then(put)</script>"
    );
    let jar = Arc::new(MemoryCookieJar::new());
    let loader = PageLoader::with_config(ClientConfig { cookie_jar: Some(jar.clone()), ..w.config() })
        .with_script_cookies(jar.clone());
    let page = loader.load(&page_url("", &body), &LoadOptions::default()).unwrap();
    let title = title(&page);
    let lines: Vec<_> = title.split('|').map(str::trim).collect();
    assert_eq!(lines[0], "a=1; wide=8");
    assert!(jar.len() <= 100, "{}", jar.len());
    // Another page of the site, in a new load, sees what is there for it.
    let sent = w.outside.take().iter().find(|r| r.url.ends_with("/api")).and_then(|r| r.header("cookie").map(str::to_owned));
    assert_eq!(sent.as_deref(), Some(lines[1]));
    // A sandboxed page has none.
    let (out, _) = script(&w, "content-security-policy: sandbox allow-scripts", &format!("{OUT}<script>document.cookie = 'a=1'; put('[' + document.cookie + ']')</script>"));
    assert_eq!(out, ["[]"]);
}

#[test]
fn what_scripts_insert_is_checked() {
    let w = echo(|r| {
        let path = u(&r.url).path().to_owned();
        let headers = "content-type: text/javascript\naccess-control-allow-origin: *";
        reply(headers, &format!("put('{path}')"))
    });
    let body = |rest: &str| format!("{OUT}<script nonce=n>
        const add = (props, text = '') => {{ const s = document.createElement('script'); Object.assign(s, props); s.textContent = text; document.body.append(s); return s }};
        const style = (el) => getComputedStyle(el).width;
        const d = document.createElement('div'); document.body.append(d);
        {rest}</script>");
    let strict = "content-security-policy: script-src 'nonce-n' 'strict-dynamic'; style-src 'nonce-n'";
    let (out, page) = script(&w, strict, &body(
        "add({}, 'put(\"inline\")'); add({ nonce: 'n' }, 'put(\"nonce\")'); put(document.querySelector('script').getAttribute('nonce') === '');
         add({ src: '/dynamic.js' });
         document.write('<script src=/written.js></' + 'script><script src=/written-nonce.js nonce=n></' + 'script>');
         d.setAttribute('style', 'width: 10px'); put(d.hasAttribute('style'));
         d.style.width = '20px'; put(style(d));
         const s = document.createElement('style'); s.textContent = 'div { width: 30px !important }'; document.head.append(s); put(style(d));
         const t = document.createElement('style'); t.nonce = 'n'; t.textContent = 'div { width: 40px !important }'; document.head.append(t); put(style(d));
         d.innerHTML = '<i onclick=\"put(1)\">'; d.firstChild.click(); location.href = 'javascript:put(2)'; put('end')"));
    let (now, mut later) = (out[..7].to_vec(), out[7..].to_vec());
    later.sort();
    assert_eq!(now, ["nonce", "true", "false", "20px", "20px", "40px", "end"]);
    assert_eq!(later, ["/dynamic.js", "/written-nonce.js"]);
    let warnings = page.security.warnings().join("\n");
    for what in ["an inline script", "/written.js", "'style' attribute", "an inline style sheet", "event handler", "javascript: URL"] {
        assert!(warnings.contains(what), "{what} in {warnings}");
    }
    // The nonce still counts after scripts: the final style sheets have it.
    let nonce = "<link rel=stylesheet nonce=n href=/s.css>";
    let (_, page) = script(&w, "content-security-policy: script-src 'nonce-n'; style-src 'nonce-n'",
        &format!("{nonce}{}", body("const l = document.createElement('link'); l.rel = 'stylesheet'; l.nonce = 'n'; l.href = '/t.css'; document.head.append(l)")));
    assert!(!page.security.warnings().iter().any(|w| w.contains(".css")), "{:?}", page.security.warnings());
    let urls = w.outside.urls().join(" ");
    assert!(urls.contains("/s.css") && urls.contains("/t.css") && !urls.contains("/written.js"), "{urls}");

    // Hashes: for handlers they need 'unsafe-hashes'.
    // sha256 of `put(1)`.
    let hash = sha256("put(1)");
    for (policy, want) in [
        (format!("'nonce-n' 'sha256-{hash}'"), "no"),
        (format!("'nonce-n' 'unsafe-hashes' 'sha256-{hash}'"), "1 no"),
    ] {
        let headers: &'static str = Box::leak(format!("content-security-policy: script-src {policy}").into_boxed_str());
        let (out, _) = script(&w, headers, &body("d.innerHTML = '<i onclick=\"put(1)\">'; d.firstChild.click(); d.firstChild.setAttribute('onclick', 'put(3)'); d.firstChild.click(); put('no')"));
        assert_eq!(out.join(" "), want, "{policy}");
    }
}

/// Base64 of the SHA-256 of a text, from what the script engine's own policy
/// check would accept.
fn sha256(text: &str) -> &'static str {
    assert_eq!(text, "put(1)");
    "qPQkqIkhHYSYvrZwPPm/aFJx73iEoztPQIUVCrZtK8c="
}

#[test]
fn modules_pass_on_what_the_script_had() {
    let w = echo(|r| {
        let path = u(&r.url).path().to_owned();
        let source = match path.as_str() {
            "/main.js" => "import '/dep.js'; import('/late.js').catch((e) => put('late refused'))".to_owned(),
            _ => format!("put('{path}')"),
        };
        reply("content-type: text/javascript\naccess-control-allow-origin: *", &source)
    });
    // Neither URL is listed: only the nonce lets them in.
    let policy = "content-security-policy: script-src 'nonce-n'";
    let (mut out, _) = script(&w, policy, &format!("{OUT}<script type=module nonce=n src=/main.js></script>"));
    out.sort();
    assert_eq!(out, ["/dep.js", "/late.js"]);
    // A script without one, allowed by its URL, cannot use that of another.
    let policy = "content-security-policy: script-src 'nonce-n' http://a.test/main.js";
    let (out, page) = script(&w, policy, &format!("{OUT}<script type=module src=/main.js></script>"));
    assert_eq!(out, [""], "an import fails, so nothing runs");
    assert!(page.security.warnings().iter().any(|w| w.contains("/dep.js")));
    // Integrity from the import map.
    let map = r#"<script type=importmap>{"integrity":{"/dep.js":"sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="}}</script>"#;
    let (out, _) = script(&w, "", &format!("{OUT}{map}<script type=module>import '/ok.js'</script><script type=module>import '/dep.js'; put('ran')</script>"));
    assert_eq!(out, ["/ok.js"]);
    // An inline module that a script inserts may use its nonce.
    let (out, _) = script(&w, "content-security-policy: script-src 'nonce-n'", &format!("{OUT}<script nonce=n>
        for (const nonce of ['n', 'x']) {{ const s = document.createElement('script'); s.type = 'module'; s.nonce = nonce; s.textContent = `put('module ${{nonce}}')`; document.body.append(s) }}</script>"));
    assert_eq!(out, ["module n"]);
}

/// Modules that are data: they need no permission to run script, but that for
/// what they are, and the server has to say that they are that.
#[test]
fn modules_that_are_no_scripts() {
    let w = echo(|r| {
        let kind = match u(&r.url).path() {
            "/a.json" => "application/json",
            "/a.css" => "text/css",
            _ => "text/javascript",
        };
        let text = if kind == "text/css" { "p { color: red }" } else { "{ \"a\": 1 }" };
        reply(&format!("content-type: {kind}\naccess-control-allow-origin: *"), text)
    });
    let run = |policy: &'static str| {
        let (mut out, _) = script(&w, policy, &format!("{OUT}<script nonce=n>
            const get = (name, url, type) => import(url, {{ with: {{ type }} }}).then((m) => put(name, type === 'css' ? m.default.cssRules[0].cssText : m.default.a), (e) => put(name, e.name));
            get('json', '/a.json', 'json'); get('css', '/a.css', 'css'); get('script', '/a.js', 'json');
            get('blob', URL.createObjectURL(new Blob(['{{\"a\":2}}'], {{ type: 'text/json' }})), 'json');
            get('other', '/a.json', 'css');</script>"));
        out.sort();
        out.join("|")
    };
    assert_eq!(run(""), "blob 2|css p { color: red; }|json 1|other TypeError|script TypeError");
    // No URL is allowed as a script here.
    let nonce = "content-security-policy: script-src 'nonce-n'";
    assert_eq!(run(nonce), run(""));
    let none = "content-security-policy: connect-src 'none'; style-src 'none'";
    assert_eq!(run(none), "blob TypeError|css TypeError|json TypeError|other TypeError|script TypeError");
}

/// A module made of text is asked about by its URL, like any other: neither
/// `data:` nor `blob:` come in by themselves.
#[test]
fn modules_made_of_text() {
    let w = echo(|_| reply("content-type: text/javascript", ""));
    let run = |sources: &str| {
        let headers: &'static str = Box::leak(format!("content-security-policy: script-src {sources}").into_boxed_str());
        let (out, page) = script(&w, headers, &format!("{OUT}<script>
            window.put = put;
            const urls = ['data:text/javascript,put(`ran`)', URL.createObjectURL(new Blob(['put(`ran`)'], {{ type: 'text/javascript' }}))];
            for (const url of urls) import(url).catch((e) => put(url.slice(0, 5) + e.name));
            const s = document.createElement('script'); s.type = 'module'; s.src = urls[0]; s.onerror = () => put('no element'); document.body.append(s);
            </script>"));
        let mut out = out;
        out.sort();
        (out.join("|"), page.security.warnings().len())
    };
    // Neither `self` nor `*` stands for them, only their schemes do, or the
    // nonce of the script that imports.
    for sources in ["'unsafe-inline' 'self'", "'unsafe-inline' http://a.test *"] {
        let (out, warnings) = run(sources);
        assert!(!out.contains("ran") && out.contains("data:TypeError") && out.contains("blob:TypeError"), "{sources}: {out}");
        assert!(warnings > 0, "{sources}");
    }
    assert!(run("'unsafe-inline' data:").0.contains("ran"));
}

#[test]
fn errors_of_foreign_scripts_are_muted() {
    let w = echo(|_| reply("content-type: text/javascript\naccess-control-allow-origin: *", "\n\nthrow new Error('secret')"));
    let listen = "<script>onerror = (m, url, line, column, e) => { put(m, url || '-', line, e); return true }</script>";
    let load = |tag: &str| script(&w, "", &format!("{OUT}{listen}{tag}")).0;
    assert_eq!(load("<script src=http://b.test/x.js></script>"), ["Script error. - 0"]);
    assert_eq!(load("<script crossorigin src=http://b.test/x.js></script>"), ["Uncaught Error: secret http://b.test/x.js 3 Error: secret"]);
    assert_eq!(load("<script src=/x.js></script>"), ["Uncaught Error: secret http://a.test/x.js 3 Error: secret"]);
}

#[test]
fn webassembly_needs_a_source() {
    let w = echo(|_| reply("", ""));
    let run = |policy: &str| {
        let headers: &'static str = Box::leak(format!("content-security-policy: script-src 'nonce-n' {policy}").into_boxed_str());
        script(&w, headers, &format!("{OUT}<script nonce=n>
            try {{ new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0])); put('ok') }} catch (e) {{ put(e.name) }}</script>")).0.join("")
    };
    assert_eq!((run("").as_str(), run("'wasm-unsafe-eval'").as_str(), run("'unsafe-eval'").as_str()), ("CompileError", "ok", "ok"));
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
        seen.push(performance.getEntriesByType?.('resource').length ?? 0);
        document.title += ' ' + seen.join(' ') };
    </script>";
const ADD_POLICY: &str = "document.head.append(Object.assign(document.createElement('meta'), { httpEquiv: 'content-security-policy',
    content: \"script-src 'nonce-n'; style-src 'none'\" }));
    const early = Object.assign(document.createElement('link'), { rel: 'stylesheet', href: '/a.css' });
    early.onload = () => document.title += 'loaded'; early.onerror = () => document.title += 'refused'; document.head.append(early);";
const GUESSED_RESULT: &str = "-refused false refused false refused TypeError 0";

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

fn guessed_elsewhere(url: &str) -> Reply {
    let file = url.rsplit('/').next().unwrap_or("");
    let set = "content-type: text/html\nset-cookie: strict=1; SameSite=Strict; Domain=DOMAIN\nset-cookie: plain=1; Domain=DOMAIN";
    match file {
        "set" => reply(&set.replace("DOMAIN", if url.contains("a.test") { "a.test" } else { "b.test" }), ""),
        "" => reply("content-type: text/html", GUESSED_ELSEWHERE),
        "slow.js" => {
            std::thread::sleep(Duration::from_millis(300));
            reply("content-type: text/javascript", "document.title = [...document.scripts].length")
        }
        "into.js" | "into.css" => (302, format!("location: http://inside.test/{file}"), Vec::new()),
        _ if file.ends_with("css") => reply("content-type: text/css\naccess-control-allow-origin: *", ""),
        _ => reply("content-type: text/javascript\naccess-control-allow-origin: *", ""),
    }
}

#[test]
fn what_was_guessed_and_then_forbidden_is_not_used() {
    let w = world(|r| {
        let (kind, body) = guessed(&r.url);
        reply(&format!("content-type: {kind}"), body)
    });
    let page = w.load("http://a.test/");
    assert_eq!(title(&page), GUESSED_RESULT);
    let urls = w.outside.urls();
    for file in ["a.css", "t.js", "m.js"] {
        assert_eq!(urls.iter().filter(|u| u.ends_with(file)).count(), 1, "{file} was sent for, once: {urls:?}");
    }
}

#[test]
fn guesses_have_no_more_rights_than_elements() {
    let w = world(|r| guessed_elsewhere(&r.url));
    let jar = Arc::new(MemoryCookieJar::new());
    let loader = PageLoader::with_config(ClientConfig { cookie_jar: Some(jar), ..w.config() });
    for url in ["http://a.test/set", "http://b.test/set"] {
        loader.load(url, &LoadOptions::default()).unwrap();
    }
    w.outside.take();
    let page = loader.load("http://a.test/", &LoadOptions::default()).unwrap();
    assert_eq!(title(&page), "1");
    let seen = w.outside.take();
    let all = with_cookies(seen.iter().filter(|r| !r.url.ends_with("slow.js")).map(|r| (&*r.url, r.header("cookie").unwrap_or("-"))));
    assert_eq!(all, GUESSED_COOKIES);
    assert!(seen.iter().all(|r| r.header("authorization").is_none()) && w.inside.take().is_empty());
}

/// A script that asks for a guessed sheet, allowed or not, does not take it away
/// from the element that the guess was for.
#[test]
fn a_guess_stays_for_its_element() {
    for (policy, inserted) in [("", "loaded"), ("content-security-policy: style-src 'nonce-s'", "refused")] {
        let w = world(move |r| match r.url.rsplit('/').next() {
            Some("") => reply(
                &format!("content-type: text/html\n{policy}"),
                "<title>-</title><script src=/slow.js></script><link rel=stylesheet nonce=s href=/a.css><p id=p>x</p>
                 <script>document.title += getComputedStyle(p).width; onload = () => document.title += getComputedStyle(p).width</script>",
            ),
            Some("slow.js") => {
                std::thread::sleep(Duration::from_millis(200));
                reply("content-type: text/javascript", "const l = Object.assign(document.createElement('link'), { rel: 'stylesheet', href: '/a.css' });
                    l.onload = () => document.title += 'loaded '; l.onerror = () => document.title += 'refused '; document.head.append(l)")
            }
            _ => reply("content-type: text/css", "p { width: 7px }"),
        });
        let title = title(&w.load("http://a.test/"));
        assert!(title.contains(inserted) && title.matches("7px").count() == 2, "{policy}: {title}");
    }
}

/// Pages of an extension read what the user has let it read, without asking the server.
#[test]
fn an_extension_reads_only_what_it_may() {
    let w = world(|r| match r.url.split('/').next_back() {
        Some("on") => (302, "location: http://free.test/there".into(), Vec::new()),
        Some("away") => (302, "location: http://other.test/there".into(), Vec::new()),
        _ => reply("set-cookie: own=1", "secret"),
    });
    let own = format!("https://{}.extension.invalid", "a".repeat(32));
    let mine = own.clone();
    let reach = OwnReach(Arc::new(move |origin, url| origin == mine && (url.starts_with("http://free.test/") || url.starts_with("http://inside.test/"))));
    let client = Client::new(ClientConfig { own_reach: Some(reach), ..w.config() });
    let ask = |page: &PageSecurity, url: &str, mode: RequestMode| {
        let mut request = SubresourceRequest::new(u(url), Destination::Connect);
        (request.mode, request.method, request.headers) = (mode, "PUT".into(), vec![("x-own".into(), "1".into())]);
        get(&client, page, &request)
    };
    let extension = page(&format!("{own}/_background"), &[]);
    // Also over http, and in the network at home.
    for url in ["http://free.test/x", "http://inside.test/x", "http://free.test/on"] {
        let got = ask(&extension, url, RequestMode::Cors).unwrap();
        assert_eq!(got.tainting, Tainting::Basic, "{url}");
        let got = got.filtered();
        assert_eq!(got.body, b"secret");
        assert!(got.header("set-cookie").is_none());
    }
    let seen = w.outside.take();
    assert!(seen.iter().all(|r| r.method == "PUT" && r.header("referer").is_none()), "{seen:?}");
    // A site that was not allowed, also after a redirect; other pages; another extension; and one
    // of its pages in a sandbox.
    for url in ["http://other.test/x", "https://other.test/x", "http://free.test/away"] {
        assert!(ask(&extension, url, RequestMode::Cors).is_err(), "{url}");
    }
    assert!(w.outside.urls().iter().all(|r| !r.contains("other.test")));
    let other = format!("https://{}.extension.invalid/x", "b".repeat(32));
    let boxed = format!("{own}/x");
    let cases: [(&str, &[(&str, &str)]); 3] = [("https://a.test/", &[]), (&other, &[]), (&boxed, &[("content-security-policy", "sandbox allow-scripts")])];
    for (url, headers) in cases {
        assert!(ask(&page(url, headers), "http://free.test/x", RequestMode::Cors).is_err(), "{url}");
    }
    assert!(ask(&extension, "http://free.test/x", RequestMode::SameOrigin).is_err());
}

/// Files of an extension are for the pages that it names, whatever their policies say.
#[test]
fn an_extension_lends_only_what_it_names() {
    let w = world(|_| (302, format!("location: https://{}.extension.invalid/lent.js", "a".repeat(32)), Vec::new()));
    let own = format!("https://{}.extension.invalid", "a".repeat(32));
    let hosts = OwnHosts(Arc::new(|url| url.contains(".extension.invalid/").then(|| Some(("text/javascript".into(), b"1".to_vec(), None)))));
    let lends = OwnLends(Arc::new(|origin, url| origin == "https://a.test" && url.ends_with("/lent.js")));
    let client = Client::new(ClientConfig { own_hosts: Some(hosts), own_lends: Some(lends), ..w.config() });
    let ask = |page: &PageSecurity, url: &str, destination: Destination, mode: RequestMode| {
        let mut request = SubresourceRequest::new(u(url), destination);
        request.mode = mode;
        get(&client, page, &request)
    };
    let strict = page("https://a.test/", &[("content-security-policy", "default-src 'none'")]);
    let (lent, kept) = (format!("{own}/lent.js"), format!("{own}/kept.js"));
    for (destination, mode) in [(Destination::Script, RequestMode::NoCors), (Destination::Connect, RequestMode::Cors)] {
        assert_eq!(ask(&strict, &lent, destination, mode).unwrap().tainting, Tainting::Basic);
        assert!(ask(&strict, &kept, destination, mode).is_err());
        assert!(ask(&page("https://b.test/", &[]), &lent, destination, mode).is_err());
        // No server leads there.
        assert!(ask(&page("https://a.test/", &[]), "https://a.test/on", destination, mode).is_err());
        // Its own pages have all of it, also those in a sandbox.
        assert!(ask(&page(&format!("{own}/x"), &[]), &kept, destination, mode).is_ok());
        assert!(ask(&page(&format!("{own}/x"), &[("content-security-policy", "sandbox allow-scripts")]), &kept, destination, mode).is_ok());
    }
}

#[test]
fn top_level_post_stores_same_site_cookies_but_frames_and_images_do_not() {
    use lean_shell::session::{Arrived, FormBody, Navigation, SessionOptions};
    let w = world(|r| {
        let set = "Set-Cookie: d=1\nSet-Cookie: l=1; SameSite=Lax\nSet-Cookie: s=1; SameSite=Strict";
        if r.url.ends_with("/post") {
            (302, format!("Location: /done\n{set}"), vec![])
        } else if r.url.ends_with("/outer") {
            reply("Content-Type: text/html", "<iframe src=http://b.test/frame></iframe><img src=http://b.test/img>")
        } else if r.url.ends_with("/done") {
            reply("Content-Type: text/html", "done")
        } else {
            reply(&format!("Content-Type: text/html\n{set}"), "nested")
        }
    });
    let jar = Arc::new(MemoryCookieJar::new());
    let config = || ClientConfig { cookie_jar: Some(jar.clone()), ..w.config() };
    PageLoader::with_config(config()).load("http://a.test/outer", &LoadOptions::default()).unwrap();
    let nested = w.outside.urls();
    for path in ["frame", "img"] {
        assert!(nested.contains(&format!("GET http://b.test/{path}")), "{nested:?}");
    }
    assert_eq!(jar.len(), 0);
    let mut to = Navigation::to("http://b.test/post");
    to.initiator = Some(page("http://a.test/", &[]).as_form_initiator());
    to.post = Some(FormBody { kind: "text/plain".into(), bytes: b"x".to_vec(), files: vec![] });
    jar.store_in(&u(&to.url), &["old=1".into()], CookieContext::SameSite);
    Arrived::fetch(&Arc::new(Client::new(config())), &to, SessionOptions::default()).unwrap();
    let log = w.outside.take();
    assert_eq!(log.len(), 2);
    assert_eq!((log[0].method.as_str(), log[0].header("cookie")), ("POST", None));
    assert_eq!((log[1].method.as_str(), log[1].header("cookie")), ("GET", Some("old=1; d=1; l=1")));
    assert_eq!(jar.cookie_header(&u(&to.url), CookieContext::SameSite).as_deref(), Some("old=1; d=1; l=1; s=1"));
    assert!(jar.snapshot().iter().all(|c| c.partition.is_none()));
}

fn metadata(r: &Seen, site: &str, mode: &str, dest: &str, activated: bool) {
    for (name, value) in [("sec-fetch-site", Some(site)), ("sec-fetch-mode", Some(mode)),
        ("sec-fetch-dest", Some(dest)), ("sec-fetch-user", activated.then_some("?1"))] {
        let actual: Vec<_> = r.headers.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect();
        assert_eq!(actual, value.into_iter().collect::<Vec<_>>(), "{name} on {r:?}");
    }
}

#[test]
fn fetch_metadata_on_document_frame_fetch_and_xhr() {
    let server = Server::start(|r| {
        if r.url.ends_with("/main") {
            reply("Content-Type: text/html", r#"<iframe src="/child"></iframe><script>
                fetch('/api', {headers:{'Sec-Fetch-User':'?1', 'SEC-FETCH-SITE':'none'}});
                let x = new XMLHttpRequest(); x.open('GET','/xhr'); x.send();
            </script>"#)
        } else {
            reply("Content-Type: text/html", "ok")
        }
    });
    PageLoader::with_config(ClientConfig::default()).load(&format!("http://{}/main", server.addr), &LoadOptions::default()).unwrap();
    let log = server.take();
    let at = |path: &str| log.iter().find(|r| r.url.ends_with(path)).unwrap_or_else(|| panic!("{path} in {log:?}"));
    metadata(at("/main"), "none", "navigate", "document", false);
    metadata(at("/child"), "same-origin", "navigate", "iframe", false);
    for path in ["/api", "/xhr"] {
        metadata(at(path), "same-origin", "cors", "empty", false);
    }
}

#[test]
fn fetch_metadata_keeps_cross_site_redirect_taint() {
    use lean_shell::session::{Arrived, Navigation, SessionOptions};
    let server = Server::start(|r| {
        let port = u(&r.url).port().unwrap();
        if r.url.ends_with("/a") {
            (302, format!("Location: http://localhost:{port}/b"), vec![])
        } else if r.url.ends_with("/b") {
            (302, format!("Location: http://127.0.0.1:{port}/c"), vec![])
        } else {
            reply("Content-Type: text/html", "done")
        }
    });
    let url = format!("http://{}/a", server.addr);
    let mut me = page(&url, &[]).as_initiator();
    me.space = AddressSpace::Loopback;
    let client = Arc::new(Client::new(ClientConfig::default()));
    let mut to = Navigation::to(&url);
    to.initiator = Some(me);
    to.touched = Some(std::time::Instant::now());
    Arrived::fetch(&client, &to, SessionOptions::default()).unwrap();
    let doc = PageSecurity::new(&u(&url), &[], Some(AddressSpace::Loopback));
    get(&client, &doc, &SubresourceRequest::new(u(&url), Destination::Image)).unwrap();
    let log = server.take();
    assert_eq!(log.len(), 6);
    for (i, r) in log.iter().enumerate() {
        let site = if i % 3 == 0 { "same-origin" } else { "cross-site" };
        if i < 3 {
            metadata(r, site, "navigate", "document", true);
        } else {
            metadata(r, site, "no-cors", "image", false);
        }
    }
}

#[test]
fn metadata_is_network_only_and_varies_in_the_cache() {
    let w = world(|_| reply("", ""));
    let mut req = SubresourceRequest::new(u("http://a.test/"), Destination::Connect);
    req.headers.push(("Sec-Fetch-Dest".into(), "document".into()));
    get(&w.client(), &page("http://a.test/", &[]), &req).unwrap();
    assert!(!w.outside.take()[0].headers.iter().any(|(k, _)| k.starts_with("sec-fetch-")));

    let server = Server::start(|_| reply("Cache-Control: max-age=600\nVary: Sec-Fetch-Dest", "ok"));
    let url = u(&format!("http://{}/", server.addr));
    let doc = PageSecurity::new(&url, &[], Some(AddressSpace::Loopback));
    let client = Client::new(ClientConfig::default());
    for dest in [Destination::Image, Destination::Image, Destination::Connect] {
        let mut req = SubresourceRequest::new(url.clone(), dest);
        req.mode = RequestMode::SameOrigin;
        get(&client, &doc, &req).unwrap();
    }
    let log = server.take();
    assert_eq!(log.len(), 2, "{log:?}");
    metadata(&log[0], "same-origin", "same-origin", "image", false);
    metadata(&log[1], "same-origin", "same-origin", "empty", false);
}

#[test]
fn metadata_does_not_change_preflight_or_accept_script_values() {
    let server = Server::start(|_| reply("Access-Control-Allow-Origin: *\nAccess-Control-Allow-Headers: x-test", "ok"));
    let me = PageSecurity::new(&u("http://127.0.0.1:1/"), &[], Some(AddressSpace::Loopback));
    let mut req = SubresourceRequest::new(u(&format!("http://{}/", server.addr)), Destination::Connect);
    req.headers = vec![("X-Test".into(), "1".into()), ("sEc-Fetch-Mode".into(), "navigate".into())];
    get(&Client::new(ClientConfig::default()), &me, &req).unwrap();
    let log = server.take();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].method, "OPTIONS");
    assert_eq!(log[0].header("access-control-request-headers"), Some("x-test"));
    assert!(!log[0].headers.iter().any(|(k, _)| k.starts_with("sec-fetch-")));
    metadata(&log[1], "same-site", "cors", "empty", false);
}

#[test]
fn metadata_for_worker_and_its_requests() {
    let server = Server::start(|r| {
        if r.url.ends_with("/main") {
            reply("Content-Type: text/html", "<script>const worker = new Worker('/worker.js'); worker.onmessage = e => document.title = e.data</script>")
        } else if r.url.ends_with("/worker.js") {
            reply("Content-Type: text/javascript", "importScripts('/lib.js'); fetch('/data').then(r => r.text()).then(t => postMessage(t))")
        } else if r.url.ends_with("/lib.js") {
            reply("Content-Type: text/javascript", "void 0")
        } else {
            reply("Content-Type: text/plain", "done")
        }
    });
    let p = PageLoader::with_config(ClientConfig::default()).load(&format!("http://{}/main", server.addr), &LoadOptions::default()).unwrap();
    let log = server.take();
    assert_eq!(title(&p), "done", "{log:?}");
    for (path, mode, dest) in [("/worker.js", "same-origin", "worker"), ("/lib.js", "no-cors", "script"), ("/data", "cors", "empty")] {
        metadata(log.iter().find(|r| r.url.ends_with(path)).unwrap(), "same-origin", mode, dest, false);
    }
}

#[test]
fn metadata_uses_the_actual_origin_and_omits_unknown_destination() {
    use lean_shell::session::{Arrived, Navigation, SessionOptions};
    let server = Server::start(|_| reply("Content-Type: text/html", "ok"));
    let url = u(&format!("http://{}/", server.addr));
    let client = Arc::new(Client::new(ClientConfig::default()));
    let doc = PageSecurity::new(&url, &[], Some(AddressSpace::Loopback));
    let mut by = doc.as_initiator();
    by.origin = lean_shell::security::Origin::opaque();
    let mut to = Navigation::to(url.as_str());
    to.initiator = Some(by);
    to.touched = Some(std::time::Instant::now() - Duration::from_secs(60));
    Arrived::fetch(&client, &to, SessionOptions::default()).unwrap();
    metadata(&server.take()[0], "cross-site", "navigate", "document", false);
    get(&client, &doc, &SubresourceRequest::new(url, Destination::Media)).unwrap();
    let r = &server.take()[0];
    assert_eq!(r.header("sec-fetch-site"), Some("same-origin"));
    assert_eq!(r.header("sec-fetch-mode"), Some("no-cors"));
    assert_eq!(r.header("sec-fetch-dest"), None);
    assert_eq!(r.header("sec-fetch-user"), None);
}

#[test]
fn an_untrustworthy_hop_gets_no_metadata_but_counts_for_site() {
    let w = world(|r| {
        if r.url.ends_with("/start") {
            (302, format!("Location: http://b.test/middle?{}", u(&r.url).port().unwrap()), vec![])
        } else if let Some((_, port)) = r.url.split_once("/middle?") {
            (302, format!("Location: http://127.0.0.1:{port}/end"), vec![])
        } else {
            reply("Content-Type: text/html", "done")
        }
    });
    let url = format!("http://{}/start", w.inside.addr);
    let doc = PageSecurity::new(&u(&url), &[], Some(AddressSpace::Loopback));
    let opts = LoadOptions { initiator: Some(doc.as_initiator()), ..LoadOptions::default() };
    PageLoader::with_config(w.config()).load(&url, &opts).unwrap();
    let trusted = w.inside.take();
    assert_eq!(trusted.len(), 2);
    metadata(&trusted[0], "same-origin", "navigate", "document", false);
    metadata(&trusted[1], "cross-site", "navigate", "document", false);
    let middle = w.outside.take();
    assert_eq!(middle.len(), 1);
    assert!(!middle[0].headers.iter().any(|(k, _)| k.starts_with("sec-fetch-")));
}

#[test]
fn object_and_embed_have_distinct_picture_keys_in_either_order() {
    for reverse in [false, true] {
        let server = Server::start(move |r| {
            if r.url.ends_with("/shared.svg") {
                return reply("Content-Type: image/svg+xml\nVary: Sec-Fetch-Dest", "<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'/>");
            }
            let object = "<object data='/shared.svg' type='image/svg+xml'></object>";
            let embed = "<embed src='/shared.svg' type='image/svg+xml'>";
            let body = if reverse { format!("{embed}{object}") } else { format!("{object}{embed}") };
            reply("Content-Type: text/html", &body)
        });
        PageLoader::with_config(ClientConfig::default()).load(&format!("http://{}/", server.addr), &LoadOptions::default()).unwrap();
        let log = server.take();
        let mut dest: Vec<_> = log.iter().filter(|r| r.url.ends_with("/shared.svg")).map(|r| r.header("sec-fetch-dest")).collect();
        dest.sort();
        assert_eq!(dest, [Some("embed"), Some("object")], "reverse={reverse}");
    }
}

#[test]
fn broker_socket_metadata_uses_http_equivalent_and_actual_origin() {
    use lean_shell::session::{Arrived, Navigation, SessionOptions};
    let server = Server::start(|_| reply("Content-Type: text/html", "ok"));
    let client = Arc::new(Client::new(ClientConfig::default()));
    let to = Navigation::to(format!("http://{}/", server.addr));
    let judge = Arrived::fetch(&client, &to, SessionOptions::default()).unwrap().judge();
    server.take();
    let other = Server::start(|_| reply("", ""));
    for (target, host, site) in [(&server, "127.0.0.1", "same-origin"), (&other, "127.0.0.1", "same-site"), (&other, "localhost", "cross-site")] {
        let url = format!("ws://{host}:{}/ws", target.addr.port());
        let socket = judge.socket(&url, vec![], Default::default(), Arc::new(|| ())).unwrap();
        socket.recv_timeout(Duration::from_secs(5));
        let log = target.take();
        assert_eq!(log.len(), 1);
        metadata(&log[0], site, "websocket", "empty", false);
    }
}

#[test]
fn page_websocket_only_sends_metadata_to_trustworthy_targets() {
    let w = world(|_| reply("Content-Type: text/html", "<script>new WebSocket('ws://a.test/ws')</script>"));
    w.load("http://a.test/");
    let log = w.outside.take();
    let ws = log.iter().find(|r| r.url.ends_with("/ws")).unwrap();
    assert!(!ws.headers.iter().any(|(k, _)| k.starts_with("sec-fetch-")));
    let server = Server::start(|_| reply("Content-Type: text/html", "<script>new WebSocket('ws://' + location.host + '/ws')</script>"));
    PageLoader::with_config(ClientConfig::default()).load(&format!("http://{}/", server.addr), &LoadOptions::default()).unwrap();
    let log = server.take();
    metadata(log.iter().find(|r| r.url.ends_with("/ws")).unwrap(), "same-origin", "websocket", "empty", false);
}

#[test]
fn broker_wss_compares_against_https_not_http() {
    use lean_shell::session::{Arrived, Navigation, SessionOptions};
    let key = rcgen::generate_simple_self_signed(vec!["socket.test".into()]).unwrap();
    let cert = key.cert.der().clone();
    let private = rustls::pki_types::PrivatePkcs8KeyDer::from(key.signing_key.serialize_der());
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions().unwrap().with_no_client_auth()
        .with_single_cert(vec![cert.clone()], private.into()).unwrap();
    let tls = Arc::new(tls);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let secure = listener.local_addr().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let conn = rustls::ServerConnection::new(tls.clone()).unwrap();
            let mut socket = rustls::StreamOwned::new(conn, stream);
            answer(&mut socket, &|_| reply("Content-Type: text/html", "ok"), &seen);
            let _ = socket.flush();
        }
    });
    let plain = Server::start(|_| reply("Content-Type: text/html", "ok")).addr;
    let client = Arc::new(Client::new(ClientConfig {
        test_root_certs: vec![cert.to_vec()],
        test_resolver: Some(Arc::new(move |_, port| Some(vec![if port == 443 { secure } else { plain }]))),
        ..ClientConfig::default()
    }));
    for (scheme, site) in [("https", "same-origin"), ("http", "cross-site")] {
        let to = Navigation::to(format!("{scheme}://socket.test/"));
        let judge = Arrived::fetch(&client, &to, SessionOptions::default()).unwrap().judge();
        log.lock().unwrap().clear();
        let ws = judge.socket("wss://socket.test/ws", vec![], Default::default(), Arc::new(|| ())).unwrap();
        ws.recv_timeout(Duration::from_secs(5));
        let requests = log.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].header("upgrade"), Some("websocket"));
        metadata(&requests[0], site, "websocket", "empty", false);
    }
}

fn redirect_ports() -> (Server, Server) {
    let home = Arc::new(std::sync::OnceLock::<SocketAddr>::new());
    let back = home.clone();
    let cors = "Access-Control-Allow-Origin: *";
    let b = Server::start(move |r| {
        if r.url.ends_with("/direct") {
            return reply("Content-Type: text/html", "done");
        }
        let a = back.get().unwrap();
        let policy = if r.url.ends_with("/private") { "\nReferrer-Policy: unsafe-url" } else { "" };
        (307, format!("Location: http://{a}/end\n{cors}{policy}"), vec![])
    });
    let other = b.addr;
    let a = Server::start(move |r| match u(&r.url).path() {
        "/same" => (307, "Location: /end".into(), vec![]),
        "/private" => (307, format!("Location: http://{other}/private\nReferrer-Policy: no-referrer"), vec![]),
        "/307" | "/308" => {
            let status = if r.url.ends_with("/307") { 307 } else { 308 };
            (status, format!("Location: http://{other}/middle"), vec![])
        }
        _ => reply(&format!("Content-Type: text/html\n{cors}"), "done"),
    });
    home.set(a.addr).unwrap();
    (a, b)
}

fn send_form(a: &Server, target: &str) {
    use lean_shell::session::{Arrived, FormBody, Navigation, SessionOptions};
    let source = u(&format!("http://{}/path?query", a.addr));
    let doc = PageSecurity::new(&source, &[], Some(AddressSpace::Loopback));
    let mut to = Navigation::to(target);
    to.initiator = Some(doc.as_form_initiator());
    to.post = Some(FormBody {
        kind: "application/x-www-form-urlencoded".into(), bytes: b"x=1".to_vec(), files: vec![],
    });
    Arrived::fetch(&Arc::new(Client::new(ClientConfig::default())), &to, SessionOptions::default()).unwrap();
}

#[test]
fn form_origin_changes_only_on_a_cross_origin_redirect() {
    let (a, b) = redirect_ports();
    let origin = format!("http://{}", a.addr);
    let check = |r: &Seen, want: &str| {
        assert_eq!((r.method.as_str(), r.body.as_str()), ("POST", "x=1"));
        assert_eq!(r.header("origin"), Some(want), "{}", r.url);
    };
    send_form(&a, &format!("http://{}/direct", b.addr));
    check(&b.take()[0], &origin);
    send_form(&a, &format!("{origin}/same"));
    let same = a.take();
    check(&same[0], &origin);
    check(&same[1], &origin);
    for code in [307, 308] {
        send_form(&a, &format!("{origin}/{code}"));
        let log = a.take();
        check(&log[0], &origin);
        check(&b.take()[0], "null");
        check(&log[1], "null");
    }
}

fn check_redirect_referrer(form: bool, path: &str, expected: Option<&str>) {
    let (a, b) = redirect_ports();
    let root = format!("http://{}/", a.addr);
    let full = format!("{root}path?query");
    let target = format!("{root}{path}");
    if form {
        send_form(&a, &target);
    } else {
        let doc = PageSecurity::new(&u(&full), &[], Some(AddressSpace::Loopback));
        let mut req = SubresourceRequest::new(u(&target), Destination::Connect);
        req.mode = RequestMode::Cors;
        req.credentials = Credentials::Omit;
        get(&Client::new(ClientConfig::default()), &doc, &req).unwrap();
    }
    let log = a.take();
    assert_eq!(log[0].header("referer"), Some(full.as_str()));
    let want = expected.map(|suffix| format!("{root}{suffix}"));
    if path != "same" {
        let middle = b.take();
        assert_eq!(middle[0].header("referer"), want.as_deref());
        if !form {
            assert_eq!(middle[0].header("origin"), Some(root.trim_end_matches('/')));
            assert_eq!(log[1].header("origin"), Some("null"));
        }
    }
    assert_eq!(log[1].url, format!("{root}end"));
    assert_eq!(log[1].header("referer"), want.as_deref());
}

#[test]
fn fetch_keeps_the_reduced_referrer_on_return() {
    check_redirect_referrer(false, "same", Some("path?query"));
    check_redirect_referrer(false, "307", Some(""));
}

#[test]
fn form_keeps_the_reduced_referrer_on_return() {
    check_redirect_referrer(true, "same", Some("path?query"));
    check_redirect_referrer(true, "307", Some(""));
}

#[test]
fn unsafe_url_cannot_recover_a_removed_fetch_referrer() {
    check_redirect_referrer(false, "private", None);
}

#[test]
fn unsafe_url_cannot_recover_a_removed_form_referrer() {
    check_redirect_referrer(true, "private", None);
}
