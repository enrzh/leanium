//! Documents that arrive slowly, and scripts that hold up the parser.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions, Update};
use lean_shell::{LoadOptions, LoadedPage, PageLoader, Viewport};

/// A path, headers, and the pieces of the body with the time before each.
struct Route(&'static str, &'static str, Vec<(u64, Vec<u8>)>);

fn at_once(path: &'static str, mime: &'static str, body: &str) -> Route {
    after(path, mime, 0, body)
}

fn after(path: &'static str, mime: &'static str, ms: u64, body: &str) -> Route {
    Route(path, mime, vec![(ms, body.into())])
}

/// The page, in pieces with this time between them.
fn slow(ms: u64, pieces: &[&str]) -> Route {
    Route("/", "text/html; charset=utf-8", pieces.iter().enumerate().map(|(i, p)| (if i > 0 { ms } else { 0 }, p.as_bytes().to_vec())).collect())
}

struct Server {
    base: String,
    log: Arc<Mutex<Vec<(String, Instant)>>>,
}

impl Server {
    fn start(routes: Vec<Route>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (log, routes) = (Arc::new(Mutex::new(Vec::new())), Arc::new(routes));
        let to = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (to, routes) = (to.clone(), routes.clone());
                std::thread::spawn(move || serve(stream, &to, &routes));
            }
        });
        Server { base, log }
    }
    /// When a path was asked for first.
    fn at(&self, path: &str) -> Option<Instant> {
        self.log.lock().unwrap().iter().find(|l| l.0 == path).map(|l| l.1)
    }
    fn times(&self, path: &str) -> usize {
        self.log.lock().unwrap().iter().filter(|l| l.0 == path).count()
    }
    fn load(&self) -> LoadedPage {
        PageLoader::new().load(&format!("{}/", self.base), &load_options()).unwrap()
    }
}

fn serve(mut stream: TcpStream, log: &Mutex<Vec<(String, Instant)>>, routes: &[Route]) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
    log.lock().unwrap().push((path.clone(), Instant::now()));
    let Some(Route(_, mime, pieces)) = routes.iter().find(|r| r.0 == path) else {
        let _ = write!(stream, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    };
    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nConnection: close\r\n\r\n");
    for (wait, piece) in pieces {
        std::thread::sleep(Duration::from_millis(*wait));
        if stream.write_all(piece).is_err() {
            return;
        }
    }
}

fn load_options() -> LoadOptions {
    LoadOptions { viewport: Viewport { width: 600.0, height: 400.0, device_pixel_ratio: 1.0 }, ..LoadOptions::default() }
}

fn title(page: &LoadedPage) -> String {
    let doc = &page.document;
    let title = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(lean_dom::atoms::TITLE));
    title.map(|t| doc.text_content(t)).unwrap_or_default()
}

struct Live<'a> {
    s: PageSession<'a>,
    layouts: usize,
}

impl Live<'_> {
    fn turn(&mut self) {
        self.s.run(Instant::now());
        if self.s.is_dirty() {
            self.s.refresh();
            self.layouts += 1;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    fn finish(&mut self) {
        let end = Instant::now() + Duration::from_secs(20);
        let soon = |s: &PageSession| s.wake_at(Instant::now()).is_some_and(|t| t < Instant::now() + Duration::from_millis(100));
        while self.s.is_fetching() || self.s.is_dirty() || soon(&self.s) {
            assert!(Instant::now() < end, "never done");
            self.turn();
        }
    }
    fn picture(&mut self) -> String {
        self.s.paint(|l, f, _| format!("{:?}", l.display_list(f, lean_paint::Rect::new(0.0, 0.0, 600.0, 4000.0)))).unwrap()
    }
    fn eval(&mut self, js: &str) -> String {
        self.s.command(Command::Eval(js.into()), Instant::now());
        let found = self.s.take_updates().into_iter().find_map(|u| match u {
            Update::Evaluated(v) => Some(v),
            _ => None,
        });
        found.unwrap().unwrap()
    }
}

fn open(server: &Server, f: impl FnOnce(&mut Live)) {
    let client = Arc::new(Client::new(Default::default()));
    let options = SessionOptions { load: load_options(), ..SessionOptions::default() };
    let mut arrived = Arrived::fetch(&client, &Navigation::to(format!("{}/", server.base)), options).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    f(&mut Live { s, layouts: 0 });
}

const HEAD: &str = "<!doctype html><link rel=stylesheet href=/a.css><p>first</p>";

#[test]
fn a_page_is_shown_and_grows_while_it_arrives() {
    let list: String = (0..40).map(|i| format!("<li class=c{}>item {i} <b>b</b>", i % 3)).collect();
    let mut pieces = vec![HEAD.to_owned(), "<ul>".into()];
    pieces.extend(list.as_bytes().chunks(20).map(|c| String::from_utf8(c.to_vec()).unwrap()));
    pieces.push("</ul><link rel=stylesheet href=/b.css><p>las".into());
    pieces.push("t</p>".into());
    for script in ["", "<script>var n = document.querySelectorAll('li').length; document.body.append('n' + n)</script>"] {
        pieces[1] = format!("{script}<ul>");
        let parts: Vec<&str> = pieces.iter().map(|p| p.as_str()).collect();
        let server = Server::start(vec![
            slow(25, &parts),
            at_once("/a.css", "text/css", "p{color:red} li:nth-child(2n){margin:3px} .c1+.c2{padding:2px}"),
            at_once("/b.css", "text/css", "li:last-child{color:blue} p{font-size:20px}"),
        ]);
        let started = Instant::now();
        open(&server, |p| {
            assert!(started.elapsed() < Duration::from_millis(700), "{:?}", started.elapsed());
            assert!(p.s.is_fetching() && !p.picture().is_empty());
            p.finish();
            let took = started.elapsed();
            assert!(took > Duration::from_millis(1500));
            assert!((2..=9).contains(&p.layouts), "{} layouts in {took:?} {script}", p.layouts);
            let grown = p.picture();
            assert!(p.s.has_scripts() != script.is_empty());
            // Another size and back is a full restyle.
            for w in [500.0, 600.0] {
                let size = Viewport { width: w, height: 400.0, device_pixel_ratio: 1.0 };
                p.s.command(Command::Resize(size), Instant::now());
                p.s.refresh();
            }
            assert_eq!(grown, p.picture());
        });
        assert_eq!((server.times("/"), server.times("/a.css"), server.times("/b.css")), (1, 1, 1));
        // The same as a page that is there at once.
        let whole = Server::start(vec![
            at_once("/", "text/html; charset=utf-8", &pieces.concat()),
            at_once("/a.css", "text/css", "p{color:red} li:nth-child(2n){margin:3px} .c1+.c2{padding:2px}"),
            at_once("/b.css", "text/css", "li:last-child{color:blue} p{font-size:20px}"),
        ]);
        let html = |p: &LoadedPage| lean_dom::serialize(&p.document, p.document.root());
        assert_eq!(html(&server.load()), html(&whole.load()));
    }
}

#[test]
fn files_are_sent_for_while_the_document_arrives() {
    let server = Server::start(vec![
        slow(300, &["<!doctype html><link rel=stylesheet href=/a.css><img src=/i.png><script src=/s.js></script><img src=/late.png><script src=/t.js></script>", "<p>end"]),
        at_once("/a.css", "text/css", ""),
        after("/s.js", "text/javascript", 150, ""),
        at_once("/t.js", "text/javascript", ""),
        at_once("/i.png", "image/png", ""),
        at_once("/late.png", "image/png", ""),
    ]);
    server.load();
    let start = server.at("/").unwrap();
    let ms = |path: &str| (server.at(path).unwrap() - start).as_millis();
    for path in ["/a.css", "/i.png", "/s.js", "/t.js"] {
        assert!(ms(path) < 140, "{path} {}", ms(path));
        assert_eq!(server.times(path), 1, "{path}");
    }
    // Only when the script in front of it has run.
    assert!(ms("/late.png") >= 150);
}

#[test]
fn a_policy_of_a_script_binds_what_was_sent_for_ahead() {
    let page = "<!doctype html><body><script src=/s.js></script><img src=/i.png><script src=/t.js></script><script src=/ok.js nonce=n></script><link rel=stylesheet href=/a.css><p id=p>x</p>";
    let policy = "const m = document.createElement('meta'); m.httpEquiv = 'content-security-policy'; m.content = \"script-src 'nonce-n'; style-src 'none'; img-src 'none'\"; document.head.append(m); document.title = 's'";
    let server = Server::start(vec![
        at_once("/", "text/html; charset=utf-8", page),
        after("/s.js", "text/javascript", 100, policy),
        at_once("/t.js", "text/javascript", "document.title += ' t'"),
        at_once("/ok.js", "text/javascript", "document.title += ' ok'"),
        at_once("/a.css", "text/css", "p{width:7px}"),
        at_once("/i.png", "image/png", ""),
    ]);
    let page = server.load();
    assert_eq!(title(&page), "s ok");
    assert_eq!(page.sheets.sheets().count(), 0);
    assert_eq!(server.times("/i.png"), 0);
    // Metas in the text behind the script count for what comes after them.
    let server = Server::start(vec![
        at_once("/", "text/html; charset=utf-8", "<script src=/s.js></script><meta http-equiv=content-security-policy content=\"script-src 'none'\"><script src=/t.js></script>"),
        after("/s.js", "text/javascript", 100, "document.title = 's'"),
        at_once("/t.js", "text/javascript", "document.title += ' t'"),
    ]);
    assert_eq!(title(&server.load()), "s");
    assert_eq!(server.times("/t.js"), 0);
}

#[test]
fn scripts_run_where_they_stand() {
    let page = "<!doctype html><title></title><script>const put = (x) => document.title += x + '-'; document.addEventListener('DOMContentLoaded', () => put('ready')); onload = () => put('load')</script>
        <link rel=stylesheet href=/slow.css><script defer src=/d.js></script><script type=module>put('module')</script>
        <i id=a></i><script>put(getComputedStyle(a).width); put(!!document.getElementById('b')); put(document.scripts.length); put(document.readyState)</script>
        <script src=/slow.js></script><i id=b></i><script>put(document.currentScript.previousSibling.id)</script>";
    let server = Server::start(vec![
        slow(30, &[&page[..500], &page[500..]]),
        after("/slow.css", "text/css", 120, "i{display:block;width:7px}"),
        after("/slow.js", "text/javascript", 100, "put('slow' + document.querySelectorAll('i').length)"),
        at_once("/d.js", "text/javascript", "put('defer')"),
    ]);
    assert_eq!(title(&server.load()), "7px-false-4-loading-slow1-b-defer-module-ready-load-");
    open(&server, |p| {
        p.finish();
        assert_eq!(p.eval("document.title"), "7px-false-4-loading-slow1-b-defer-module-ready-load-");
    });
}

#[test]
fn written_markup_goes_into_the_stream() {
    let cases = [
        // What was written is there at once, also in part.
        ("<p>a</p><script>document.write('<b id=x>w'); var x1 = x.textContent; document.write('v</b>'); document.write(x1 + x.textContent)</script><p>z</p>", "awvwwvz"),
        // An element that is left open takes the rest of the page.
        ("<script>document.write('<div id=d>')</script><p>in</p></div><script>document.write(d.textContent)</script>", "inin"),
        // Scripts write scripts.
        ("<script>document.write('1<script>document.write(2)<\\/script>3')</script>4", "1234"),
        // Those with a file hold up what is behind them.
        ("<script>document.write('1<script src=/w.js><\\/script>3'); document.write('4')</script>5", "1w345"),
        ("<script src=/ww.js></script>z", "[w]z"),
        // Afterwards it replaces the page, which stays open until `close`. What
        // was still to come for the old one does not run any more.
        ("a<script>onload = () => document.write('gone')</script>", "gone"),
        ("a<script>onload = () => { document.write('new<script src=/w.js><\\/script>'); document.write('er'); document.close() }</script>", "newwer"),
        ("a<script src=/late.js defer></script><script>document.addEventListener('readystatechange', () => { document.open(); document.write('one'); document.close() }, { once: true })</script>", "one"),
    ];
    for (body, want) in cases {
        let server = Server::start(vec![
            at_once("/", "text/html; charset=utf-8", &format!("<!doctype html><body>{body}")),
            after("/w.js", "text/javascript", 30, "document.write('w')"),
            after("/late.js", "text/javascript", 30, "document.body.append('late')"),
            at_once("/ww.js", "text/javascript", "document.write('[<script src=/w.js></scr' + 'ipt>]')"),
        ]);
        let page = server.load();
        let doc = &page.document;
        let text = |n| -> String {
            let inside = |n| doc.parent(n).is_none_or(|p| doc.tag(p) != Some(lean_dom::atoms::SCRIPT));
            doc.descendants(n).filter(|&n| inside(n)).filter_map(|n| doc.text(n)).collect()
        };
        assert_eq!(text(doc.root()), want, "{body}: {:?}", page.scripts.as_ref().map(|s| &s.errors));
        open(&server, |p| {
            p.finish();
            let shown = "[...document.querySelectorAll('script')].forEach((s) => s.remove()); document.body.textContent";
            assert_eq!(p.eval(shown), want, "{body}");
        });
    }
}

#[test]
fn a_document_that_breaks_off_is_an_error_and_limits_are_told() {
    let many: String = (0..3000).map(|i| format!(" a{i}=1")).collect();
    let server = Server::start(vec![at_once("/", "text/html; charset=utf-8", &format!("<!doctype html><p{many}>x"))]);
    let page = server.load();
    if page.document.parse_report().attributes_dropped {
        assert!(page.errors.iter().any(|e| e.message.contains("attributes")), "{:?}", page.errors);
    }
    // More was promised than comes.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.read(&mut [0; 4096]);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 9000\r\n\r\n<p>part of it");
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    let server = Server { base, log: Default::default() };
    assert!(PageLoader::new().load(&server.base, &load_options()).is_err());
    open(&server, |p| {
        p.finish();
        assert!(p.picture().contains("Text"));
    });
}
