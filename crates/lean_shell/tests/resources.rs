//! Fonts, pictures of every kind, inline SVG and requests sent ahead of time,
//! against a local HTTP server.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_paint::{encode_png, FontContext, Pixmap};
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions, Update};
use lean_shell::{capture, default_renderer, style, CaptureOptions, LoadOptions, LoadedPage as Page, PageLoader, Viewport};

type Hits = Arc<Mutex<HashMap<String, (usize, Instant, String)>>>;

struct Route {
    path: String,
    head: String,
    body: Vec<u8>,
    delay: Duration,
}

fn route(path: &str, mime: &str, body: impl Into<Vec<u8>>) -> Route {
    Route { path: path.into(), head: format!("Content-Type: {mime}\r\n"), body: body.into(), delay: Duration::ZERO }
}

impl Route {
    fn header(mut self, line: &str) -> Route {
        self.head += &format!("{line}\r\n");
        self
    }
    fn after(mut self, ms: u64) -> Route {
        self.delay = Duration::from_millis(ms);
        self
    }
}

struct Server {
    port: u16,
    hits: Hits,
}

impl Server {
    fn start(routes: Vec<Route>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (hits, routes) = (Hits::default(), Arc::new(routes));
        let log = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (log, routes) = (log.clone(), routes.clone());
                std::thread::spawn(move || serve(stream, &log, &routes));
            }
        });
        Server { port, hits }
    }
    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
    fn hits(&self, path: &str) -> usize {
        self.hits.lock().unwrap().get(path).map_or(0, |h| h.0)
    }
    fn at(&self, path: &str) -> Instant {
        self.hits.lock().unwrap()[path].1
    }
    fn head(&self, path: &str) -> String {
        self.hits.lock().unwrap()[path].2.to_ascii_lowercase()
    }
}

fn serve(mut stream: TcpStream, hits: &Hits, routes: &[Route]) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf).into_owned();
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
    {
        let mut hits = hits.lock().unwrap();
        hits.entry(path.clone()).or_insert((0, Instant::now(), head)).0 += 1;
    }
    let missing = route("", "text/plain", "nope");
    let (status, r) = match routes.iter().find(|r| r.path == path) {
        Some(r) => ("200 OK", r),
        None => ("404 Not Found", &missing),
    };
    std::thread::sleep(r.delay);
    let _ = write!(stream, "HTTP/1.1 {status}\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n", r.head, r.body.len());
    let _ = stream.write_all(&r.body);
}

fn png(w: u32, h: u32) -> Vec<u8> {
    encode_png(&Pixmap::new(w, h).unwrap())
}

/// Font files that every Mac has; tests do nothing without them.
fn fonts() -> Option<(Vec<u8>, Vec<u8>)> {
    let read = |name| std::fs::read(format!("/System/Library/Fonts/Supplemental/{name}.ttf")).ok();
    Some((read("Georgia")?, read("Impact")?))
}

fn viewport() -> Viewport {
    Viewport { width: 400.0, height: 300.0, device_pixel_ratio: 1.0 }
}

fn load(server: &Server, path: &str) -> Page {
    let opts = LoadOptions { viewport: viewport(), ..LoadOptions::default() };
    PageLoader::new().load(&server.url(path), &opts).unwrap()
}

/// The page as it is drawn: width, height, RGBA.
fn shot(page: &Page) -> Pixmap {
    let mut styles = style(page, viewport());
    let options = CaptureOptions { viewport: viewport(), full_page: false, background: lean_paint::Color::WHITE };
    let cap = capture(page, &mut styles, default_renderer(), &mut FontContext::new(), &options).unwrap();
    Pixmap::decode_png(&cap.png).unwrap()
}

fn pixel(p: &Pixmap, x: u32, y: u32) -> [u8; 3] {
    let at = ((y * p.width() + x) * 4) as usize;
    p.data()[at..at + 3].try_into().unwrap()
}

/// How far to the right anything is drawn.
fn ink_width(p: &Pixmap) -> u32 {
    let inked = |x: u32| (0..p.height()).any(|y| pixel(p, x, y) != [255, 255, 255]);
    (0..p.width()).rev().find(|&x| inked(x)).unwrap_or(0)
}

const TEXT: &str = "<!doctype html><style>body{margin:0}</style><link rel=stylesheet href=/f.css>";

#[test]
fn only_fonts_that_are_used_are_fetched() {
    let Some((georgia, impact)) = fonts() else { return };
    let css = "@font-face{font-family:Used;src:local(Nothing),url(gone.woff2) format('woff2'),url(x.eot) format('embedded-opentype'),url(used.ttf) format('truetype')}
        @font-face{font-family:Used;src:url(greek.ttf);unicode-range:U+370-3FF}
        @font-face{font-family:Unused;src:url(unused.ttf)}
        @font-face{font-family:Hidden;src:url(hidden.ttf)}
        p{font:40px Used,monospace} i{font-family:Unused2,Unused3} div{display:none;font-family:Hidden}";
    let server = Server::start(vec![
        route("/p.html", "text/html", format!("{TEXT}<p>Wide web text</p><div>x</div>")),
        route("/plain.html", "text/html", format!("{TEXT}<p style='font-family:monospace'>Wide web text</p>")),
        route("/f.css", "text/css", css),
        route("/used.ttf", "font/ttf", impact),
        route("/greek.ttf", "font/ttf", georgia),
    ]);
    let page = load(&server, "/p.html");
    assert_eq!((server.hits("/gone.woff2"), server.hits("/used.ttf")), (1, 1));
    for never in ["/x.eot", "/greek.ttf", "/unused.ttf", "/hidden.ttf"] {
        assert_eq!(server.hits(never), 0, "{never}");
    }
    let (with, without) = (ink_width(&shot(&page)), ink_width(&shot(&load(&server, "/plain.html"))));
    assert!(with + 20 < without, "{with} {without}");
}

#[test]
fn fonts_obey_the_rules_for_other_origins() {
    let Some((_, impact)) = fonts() else { return };
    let other = Server::start(vec![
        route("/closed.ttf", "font/ttf", impact.clone()),
        route("/open.ttf", "font/ttf", impact.clone()).header("Access-Control-Allow-Origin: *"),
    ]);
    let page = |file: &str| {
        let css = format!("@font-face{{font-family:F;src:url({})}} p{{font:40px F,monospace}}", other.url(file));
        format!("<!doctype html><style>body{{margin:0}}{css}</style><p>Wide web text</p>")
    };
    let server = Server::start(vec![
        route("/closed.html", "text/html", page("/closed.ttf")),
        route("/open.html", "text/html", page("/open.ttf")),
        route("/csp.html", "text/html", page("/open.ttf")).header("Content-Security-Policy: font-src 'self'"),
    ]);
    let [closed, open] = ["/closed.html", "/open.html"].map(|p| ink_width(&shot(&load(&server, p))));
    assert!(open + 20 < closed, "{open} {closed}");
    assert!(other.head("/closed.ttf").contains("origin: http://127.0.0.1"));
    let before = other.hits("/open.ttf");
    assert_eq!(ink_width(&shot(&load(&server, "/csp.html"))), closed);
    assert_eq!(other.hits("/open.ttf"), before);
}

#[test]
fn broken_fonts_leave_the_text_readable() {
    let Some((georgia, _)) = fonts() else { return };
    let mut cut = georgia.clone();
    cut.truncate(5000);
    let mut noise = georgia;
    noise.iter_mut().skip(12).step_by(37).for_each(|b| *b ^= 0x5a);
    let css = "@font-face{font-family:A;src:url(a)}@font-face{font-family:B;src:url(b)}@font-face{font-family:C;src:url(c)}@font-face{src:url()}@font-face{font-family:D}
        p{font:20px A} b{font-family:B} i{font-family:C} u{font-family:D}";
    let server = Server::start(vec![
        route("/p.html", "text/html", format!("{TEXT}<p>one <b>two</b> <i>three</i> <u>four</u></p>")),
        route("/f.css", "text/css", css),
        route("/a", "font/ttf", cut),
        route("/b", "font/ttf", noise),
        route("/c", "font/woff2", b"wOF2\0\0\0\0\xff\xff\xff\xff\xff\xff\xff\xff".to_vec()),
    ]);
    assert!(ink_width(&shot(&load(&server, "/p.html"))) > 30);
}

#[test]
fn pictures_of_every_kind() {
    let css = ".m{-webkit-mask-image:url(mask.png);mask-image:url(mask.png);width:9px;height:9px} li{list-style-image:url(list.png)}
        .c::before{content:url(content.png)} .s{background-image:image-set(url(s1.png) 1x,url(s2.png) 2x)} .no{display:none;background:url(no.png)}";
    let body = "<!doctype html><link rel=stylesheet href=/f.css><div class=m></div><ul><li>x</ul><p class=c>c</p><p class=s>s</p><p class=no>n</p>
        <video poster=poster.png></video><input type=image src=input.png><object data=object.png type=image/png></object><embed src=embed.png>
        <picture><source media='(min-width:5000px)' srcset=wide.png><source type=image/unheard srcset=odd.png><source srcset='p1.png 1x, p2.png 2x'><img src=fallback.png></picture>
        <img loading=lazy src=near.png><div style='height:9000px'></div><img loading=lazy src=far.png>";
    let wanted = ["mask", "list", "content", "s1", "poster", "input", "object", "embed", "p1", "near"];
    let mut routes = vec![route("/p.html", "text/html", body), route("/f.css", "text/css", css)];
    for name in wanted.iter().chain(&["s2", "no", "wide", "odd", "p2", "fallback", "far"]) {
        routes.push(route(&format!("/{name}.png"), "image/png", png(8, 8)));
    }
    let server = Server::start(routes);
    let page = load(&server, "/p.html");
    for name in wanted {
        assert_eq!(server.hits(&format!("/{name}.png")), 1, "{name}: {:?}", page.errors);
    }
    for name in ["s2", "no", "wide", "odd", "p2", "fallback", "far"] {
        assert_eq!(server.hits(&format!("/{name}.png")), 0, "{name}");
    }
}

#[test]
fn inline_svg_is_drawn() {
    let body = "<!doctype html><link rel=stylesheet href=/f.css><style>body{margin:0} svg{display:block;width:40px;height:40px}</style>
        <svg style='display:none'><symbol id=box viewBox='0 0 2 2'><rect width=2 height=2 /></symbol></svg>
        <svg style='color:rgb(255,0,0)' viewBox='0 0 4 4' fill=currentColor><path d='M0 0h4v4H0z'/></svg>
        <svg style='color:rgb(0,0,255)' fill=currentColor><use href='#box'/></svg>
        <svg class=icon viewBox='0 0 4 4'><rect width=4 height=4 /></svg>
        <svg viewBox='0 0 4 4'><use href='#self' id=self /><g id=a><use href='#a'/></g><path d='junk'/><rect width=4 height=4 fill=#ff0 /></svg>";
    let server = Server::start(vec![
        route("/p.html", "text/html", body),
        route("/f.css", "text/css", ".icon{fill:rgb(0,128,0)}"),
    ]);
    let p = shot(&load(&server, "/p.html"));
    assert_eq!(pixel(&p, 20, 20), [255, 0, 0]);
    assert_eq!(pixel(&p, 20, 60), [0, 0, 255]);
    assert_eq!(pixel(&p, 20, 100), [0, 128, 0]);
    assert_eq!(pixel(&p, 20, 140), [255, 255, 0]);
}

/// Pictures and preloads are on their way while the style sheet is not here
/// yet, and nothing is fetched twice.
#[test]
fn requests_are_sent_ahead_of_the_style_sheet() {
    let Some((georgia, _)) = fonts() else { return };
    let css = "@font-face{font-family:F;src:url(f.ttf)} body{font-family:F;background:url(bg.png)}";
    let body = "<!doctype html><link rel=stylesheet href=/f.css><link rel=preload as=font crossorigin href=/f.ttf><link rel=preload as=image href=/bg.png>
        <link rel=preload as=image href=/vain.png><p>text<img src=/i.png><img loading=lazy src=/lazy.png>";
    let mut routes = vec![route("/p.html", "text/html", body), route("/f.css", "text/css", css).after(400), route("/f.ttf", "font/ttf", georgia)];
    routes.extend(["/bg.png", "/i.png", "/vain.png", "/lazy.png"].map(|p| route(p, "image/png", png(5, 5))));
    let server = Server::start(routes);
    let page = load(&server, "/p.html");
    let early = |path| server.at(path) < server.at("/f.css") + Duration::from_millis(300);
    for path in ["/f.ttf", "/bg.png", "/i.png"] {
        assert_eq!(server.hits(path), 1, "{path}");
        assert!(early(path), "{path}");
    }
    assert!(!early("/lazy.png"));
    assert_eq!(page.counts.images, 3, "{:?}", page.errors);
}

/// What a page shows when it is loaded is on its way while scripts go on.
#[test]
fn pictures_do_not_wait_for_scripts_to_rest() {
    let page = |more: &str| {
        format!(
            "<!doctype html><style>.b{{background:url(b.png)}} .n{{display:none}}</style><script>0</script><img src=/a.png><p class=b>x
             <p class=n><img src=/hidden.png></p><img loading=lazy src=/near.png><div style='height:20000px'></div><img loading=lazy src=/far.png>
             <script>onload = () => fetch('/slow').then(() => {{ {more} }})</script>"
        )
    };
    let pictures = ["/a.png", "/b.png", "/hidden.png", "/near.png", "/far.png", "/c.png"];
    let start = |more: &str| {
        let mut routes = vec![route("/p.html", "text/html", page(more)), route("/slow", "text/plain", "x").after(400)];
        routes.extend(pictures.map(|p| route(p, "image/png", png(5, 5))));
        Server::start(routes)
    };
    let server = start("const i = new Image; i.src = '/c.png'; document.body.prepend(i)");
    let shown = load(&server, "/p.html");
    assert_eq!(pictures.map(|p| server.hits(p)), [1, 1, 0, 1, 0, 1]);
    for path in ["/a.png", "/b.png", "/near.png"] {
        assert!(server.at(path) < server.at("/slow") + Duration::from_millis(300), "{path}");
    }
    assert_eq!(shown.counts.images, 4, "{:?}", shown.errors);
    // A policy that comes later counts for them too.
    let server = start("const m = document.createElement('meta'); m.httpEquiv = 'content-security-policy'; m.content = \"img-src 'none'\"; document.head.append(m)");
    assert_eq!(load(&server, "/p.html").counts.images, 0);
}

/// Styles that scripts had computed are those of the page only if they know
/// all its style sheets.
#[test]
fn sheets_that_scripts_insert_last_are_loaded() {
    let page = "<!doctype html><p id=p>x</p><script>onload = () => { p.offsetWidth; const s = document.createElement('style');
        s.textContent = '@import \"/i.css\";'; document.head.append(s); document.title = getComputedStyle(p).width }</script><noscript><p>no</p></noscript>";
    let server = Server::start(vec![route("/p.html", "text/html", page), route("/i.css", "text/css", "p{width:77px}")]);
    let page = load(&server, "/p.html");
    let styles = style(&page, viewport());
    let p = page.document.descendants(page.document.root()).find(|n| page.document.tag_name(*n) == Some("p")).unwrap();
    assert!(format!("{:?}", styles.get(p).unwrap().layout.width).contains("77"));
}

struct Live<'a> {
    s: PageSession<'a>,
}

fn options() -> SessionOptions {
    let mut o = SessionOptions::default();
    o.load.viewport = viewport();
    o
}

fn open(client: &Arc<Client>, url: String, f: impl FnOnce(&mut Live)) {
    let mut arrived = Arrived::fetch(client, &Navigation::to(url), options()).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    f(&mut Live { s });
}

impl Live<'_> {
    /// Runs until a condition holds.
    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done(self) {
            assert!(Instant::now() < end, "never: {what}");
            self.s.run(Instant::now());
            self.s.refresh();
            std::thread::sleep(Duration::from_millis(3));
        }
    }
    fn eval(&mut self, js: &str) -> String {
        self.s.command(Command::Eval(js.into()), Instant::now());
        self.s.refresh();
        let found = self.s.take_updates().into_iter().find_map(|u| match u {
            Update::Evaluated(v) => Some(v),
            _ => None,
        });
        found.unwrap().unwrap()
    }
}

#[test]
fn a_live_page_swaps_to_its_font() {
    let Some((_, impact)) = fonts() else { return };
    let css = "@font-face{font-family:F;src:url(f.ttf);font-display:swap} span{font:40px F,monospace}";
    let page = format!("{TEXT}<span id=s>Wide web text</span><script>0</script>");
    let server = Server::start(vec![
        route("/p.html", "text/html", page),
        route("/f.css", "text/css", css),
        route("/f.ttf", "font/ttf", impact).after(500),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    let width = "s.getBoundingClientRect().width";
    let started = Instant::now();
    open(&client, server.url("/p.html"), |p| {
        assert!(started.elapsed() < Duration::from_millis(450), "the first frame waits for the font");
        let before: f32 = p.eval(width).parse().unwrap();
        p.until("the font", |p| p.eval(width).parse::<f32>().unwrap() + 20.0 < before);
        assert!(!p.s.is_dirty() && !p.s.is_fetching());
    });
}

#[test]
fn lazy_pictures_come_when_they_are_near() {
    let body = "<!doctype html><style>body{margin:0}</style><img id=a src=/a.png><div style='height:9000px'></div><img id=b loading=lazy src=/b.png><script>0</script>";
    let server = Server::start(vec![
        route("/p.html", "text/html", body),
        route("/a.png", "image/png", png(30, 30)).after(400),
        route("/b.png", "image/png", png(50, 50)),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    let started = Instant::now();
    open(&client, server.url("/p.html"), |p| {
        assert!(started.elapsed() < Duration::from_millis(350), "the first frame waits for a picture");
        assert_eq!(p.eval("a.getBoundingClientRect().width"), "0");
        p.until("a.png", |p| p.eval("a.getBoundingClientRect().width") == "30");
        assert_eq!(server.hits("/b.png"), 0);
        p.s.command(Command::Scroll(0.0, 8000.0), Instant::now());
        p.until("b.png", |p| p.eval("b.getBoundingClientRect().width") == "50");
        assert_eq!((server.hits("/a.png"), server.hits("/b.png")), (1, 1));
    });
}

#[test]
fn a_live_page_sends_ahead_too() {
    let body = "<!doctype html><link rel=stylesheet href=/f.css><img id=a src=/a.png><script>0</script>";
    let server = Server::start(vec![
        route("/p.html", "text/html", body),
        route("/f.css", "text/css", "p{color:red}").after(400),
        route("/a.png", "image/png", png(30, 30)),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/p.html"), |p| {
        // It was here before the style sheet and so is in the first frame.
        assert_eq!(p.eval("a.getBoundingClientRect().width"), "30");
        assert_eq!(server.hits("/a.png"), 1);
        assert!(server.at("/a.png") < server.at("/f.css") + Duration::from_millis(300));
    });
}

/// Deferred scripts do not hold up the first frame.
#[test]
fn deferred_scripts_run_after_the_first_frame() {
    let body = "<!doctype html><p id=p>first</p><script>window.log='inline'</script><script defer src=/d.js></script>";
    let server = Server::start(vec![
        route("/p.html", "text/html", body),
        route("/d.js", "text/javascript", "document.addEventListener('DOMContentLoaded',()=>log+=' ready');log+=' defer';p.textContent='second'").after(600),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    let started = Instant::now();
    open(&client, server.url("/p.html"), |p| {
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(p.s.paint(|_, _, _| ()).is_some());
        assert_eq!(p.eval("log+' '+p.textContent"), "inline first");
        p.until("the script", |p| p.eval("log+' '+p.textContent") == "inline defer ready second");
    });
}

/// Prints how long real pages take to their first frame and until everything
/// is here. Run with `--release --ignored --nocapture`.
#[test]
#[ignore = "needs the public internet"]
fn time_to_the_first_frame() {
    for url in ["https://news.ycombinator.com/", "https://en.wikipedia.org/wiki/Web_browser", "https://github.com/rust-lang/rust"] {
        let mut times: Vec<(u128, u128, u128)> = (0..5)
            .map(|_| {
                let client = Arc::new(Client::new(Default::default()));
                let started = Instant::now();
                let mut options = options();
                options.load.viewport = Viewport { width: 1280.0, height: 800.0, device_pixel_ratio: 1.0 };
                let mut arrived = Arrived::fetch(&client, &Navigation::to(url), options).unwrap();
                let document = started.elapsed().as_millis();
                let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
                let first = started.elapsed().as_millis();
                let mut p = Live { s };
                p.until("everything", |p| !p.s.is_fetching() && p.eval("document.readyState") == "complete");
                (first, document, started.elapsed().as_millis())
            })
            .collect();
        times.sort();
        println!("{url} (first frame, document, everything) in ms: {times:?}");
    }
}

/// Fonts that a page leaves behind are kept for the next one of its site,
/// unless that one may not use them.
#[test]
fn a_font_left_by_another_page_obeys_the_policy() {
    let Some((_, impact)) = fonts() else { return };
    let page = "<!doctype html><style>@font-face{font-family:F;src:url(/f.ttf)} span{font:40px F,monospace}</style><span id=s>Wide web text</span><script nonce=n>0</script>";
    let server = Server::start(vec![
        route("/free", "text/html", page),
        route("/none", "text/html", page).header("Content-Security-Policy: font-src 'none'"),
        route("/sandbox", "text/html", page).header("Content-Security-Policy: sandbox allow-scripts"),
        route("/f.ttf", "font/ttf", impact),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    let visit = |path: &str, fonts: Option<FontContext>, web: bool| {
        let mut arrived = Arrived::fetch(&client, &Navigation::to(server.url(path)), options()).unwrap();
        let s = PageSession::open(&mut arrived, None, fonts, true, &Cancel::default()).unwrap();
        let mut p = Live { s };
        let end = Instant::now() + Duration::from_millis(400);
        p.until("the font", |p| {
            let width: f32 = p.eval("s.getBoundingClientRect().width").parse().unwrap();
            (width < 270.0) == web && (web || Instant::now() > end)
        });
        p.s.close()
    };
    let mut kept = visit("/free", None, true);
    for (path, web) in [("/none", false), ("/free", true), ("/sandbox", false), ("/free", true), ("/free", true)] {
        kept = visit(path, kept, web);
    }
}

/// Symbols in another file: of the same origin only, fetched once, also for a
/// drawing that comes later.
#[test]
fn drawings_use_places_in_other_files() {
    const FILE: &str = "<svg xmlns='http://www.w3.org/2000/svg'><symbol id='box' viewBox='0 0 1 1'><path d='M0 0h1v1H0z'/></symbol></svg>";
    let other = Server::start(vec![route("/i.svg", "image/svg+xml", FILE).header("Access-Control-Allow-Origin: *")]);
    let page = format!(
        "<!doctype html><style>body{{margin:0}} svg{{display:block;fill:red}}</style><svg width=20 height=20><use href='/i.svg#box'/></svg>\
         <svg width=20 height=20><use xlink:href='i.svg#box'/></svg><svg width=20 height=20><use href='{}#box'/></svg>",
        other.url("/i.svg")
    );
    let server = Server::start(vec![
        route("/", "text/html", page.clone()),
        route("/csp", "text/html", page).header("Content-Security-Policy: img-src 'none'"),
        route("/late", "text/html", "<!doctype html><style>body{margin:0} svg{display:block}</style><p id=p></p><script>0</script>"),
        route("/i.svg", "image/svg+xml", FILE),
    ]);
    let drawn = |path| {
        let shot = shot(&load(&server, path));
        [10, 30, 50].map(|y| pixel(&shot, 10, y) == [255, 0, 0])
    };
    assert_eq!(drawn("/"), [true, true, false]);
    assert_eq!((server.hits("/i.svg"), other.hits("/i.svg")), (1, 0));
    assert_eq!(drawn("/csp"), [false; 3]);
    assert_eq!(server.hits("/i.svg"), 1);
    open(&Arc::new(Client::new(Default::default())), server.url("/late"), |p| {
        p.until("load", |p| !p.s.is_fetching());
        p.eval("p.innerHTML=\"<svg width=20 height=20><use href='/i.svg#box'/></svg>\"");
        p.s.refresh();
        let before = p.s.generation();
        p.until("the file", |p| p.s.generation() > before && !p.s.is_fetching());
    });
    assert_eq!(server.hits("/i.svg"), 2);
}
