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
        Some(r) if path == "/404.png" => ("404 Not Found", r),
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
    // Nobody knows whether somebody listens to the hidden one.
    assert_eq!(pictures.map(|p| server.hits(p)), [1, 1, 1, 1, 0, 1]);
    for path in ["/a.png", "/b.png", "/near.png"] {
        assert!(server.at(path) < server.at("/slow") + Duration::from_millis(300), "{path}");
    }
    assert_eq!(shown.counts.images, 5, "{:?}", shown.errors);
    // A policy that comes later is for what is asked for later: what is here
    // stays, and nothing else comes.
    let server = start("const m = document.createElement('meta'); m.httpEquiv = 'content-security-policy'; m.content = \"img-src 'none'\"; document.head.append(m);
        const i = new Image; i.src = '/c.png'; document.body.prepend(i); document.querySelector('div').style.background = 'url(/far.png)'");
    assert_eq!(load(&server, "/p.html").counts.images, 4);
    assert_eq!(pictures.map(|p| server.hits(p)), [1, 1, 1, 1, 0, 0]);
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
fn a_live_page_fetches_a_subset_on_first_use() {
    let Some((regular, bold)) = fonts() else {
        return;
    };
    let page = "<!doctype html><style>
        @font-face{font-family:F;src:url(latin.ttf);font-weight:600 800;unicode-range:U+41-5A}
        @font-face{font-family:F;src:url(digits.ttf);font-weight:400;unicode-range:U+30-39}
        span{font:700 20px F}</style><span id=s>ABC</span><script>0</script>";
    let server = Server::start(vec![
        route("/p.html", "text/html", page),
        route("/latin.ttf", "font/ttf", bold),
        route("/digits.ttf", "font/ttf", regular),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/p.html"), |p| {
        p.until("letters", |_| server.hits("/latin.ttf") == 1);
        assert_eq!(server.hits("/digits.ttf"), 0);
        p.eval("s.textContent = 'ABC123'");
        p.until("digits", |_| server.hits("/digits.ttf") == 1);
        assert_eq!(server.hits("/latin.ttf"), 1);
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

/// Every kind of `<img>`, each in the words of its own handlers.
const KINDS: &str = "<!doctype html><script>const L = [], n = (w, i) => L.push(w + ' ' + i.complete + i.naturalWidth);</script>
    <img src=/a.png onload=\"n('plain', this)\" onerror=\"n('plain!', this)\">
    <img src=/none.png onload=\"n('missing', this)\" onerror=\"n('missing!', this)\">
    <img src=/text.png onload=\"n('text', this)\" onerror=\"n('text!', this)\">
    <img src='' onload=\"n('empty', this)\" onerror=\"n('empty!', this)\">
    <img src=/s.svg onload=\"n('svg', this)\" onerror=\"n('svg!', this)\">
    <img srcset='/b.png 2x, /c.png 3x' onload=\"n('set', this)\" onerror=\"n('set!', this)\">
    <picture><source srcset=/c.png><img src=/none2.png onload=\"n('picture ' + this.currentSrc.slice(-6), this)\" onerror=\"n('picture!', this)\"></picture>
    <img src=/hidden.png style=display:none onload=\"n('hidden', this)\" onerror=\"n('hidden!', this)\">
    <template><img src=/inert.png onload=\"n('inert', this)\"></template>
    <div style=height:20000px></div><img id=far loading=lazy src=/far.png onload=\"n('far', this)\">
    <p id=out></p>
    <script>
    const make = (name, src) => { const i = new Image; i.onload = () => n(name, i); i.onerror = () => n(name + '!', i); i.src = src; n(name + ' now', i); return i; };
    make('new', '/new.png'); make('gone', '/gone.png');
    make('decoded', '/d.png').decode().then(() => L.push('decode'), () => L.push('decode!'));
    make('broken', '/e.png').decode().then(() => L.push('undecode'), (e) => L.push('undecode ' + e.name));
    const d = document.createElement('div'); d.innerHTML = '<img src=/detached.png onload=\"n(\\'detached\\', this)\">';
    onload = () => { L.push('window ' + [...document.images].map((i) => +i.complete).join('')); setTimeout(() => { out.textContent = L.join('|'); out.id = 'done' }, 100) };
    </script>";

fn kinds() -> Server {
    let picture = |p: &str, w: u32| route(p, "image/png", png(w, 5));
    Server::start(vec![
        route("/p.html", "text/html", KINDS),
        route("/q.html", "text/html", KINDS.replace("<p id=out>", "<canvas></canvas><p id=out>")),
        picture("/a.png", 11).after(300),
        route("/text.png", "image/png", "no picture"),
        route("/s.svg", "image/svg+xml", "<svg xmlns='http://www.w3.org/2000/svg' width='17' height='9'/>"),
        picture("/b.png", 24),
        picture("/c.png", 13),
        picture("/hidden.png", 14),
        picture("/inert.png", 1),
        picture("/far.png", 1),
        picture("/new.png", 15),
        picture("/d.png", 16),
        picture("/detached.png", 18),
    ])
}

/// What [`KINDS`] has written, in order of the alphabet, but for the first.
fn heard(text: &str) {
    let all: Vec<&str> = text.split('|').collect();
    // What was asked for just now is never there at once.
    assert!(["new", "gone", "decoded", "broken"].iter().all(|n| all.contains(&&*format!("{n} now false0"))), "{text}");
    let at = |what: &str| all.iter().position(|w| *w == what).unwrap_or_else(|| panic!("{what} in {text}"));
    let window = at("window 111111110");
    for what in [
        "plain true11", "missing! true0", "text! true0", "empty! true0", "svg true17", "set true12", "picture /c.png true13",
        "hidden true14", "new true15", "gone! true0", "decoded true16", "decode", "broken! true0", "undecode EncodingError", "detached true18",
    ] {
        assert!(at(what) < window, "{what} after the window: {text}");
    }
    assert_eq!(all.len(), 4 + 15 + 1, "{text}");
}

#[test]
fn pictures_of_every_kind_tell_what_became_of_them() {
    for path in ["/p.html", "/q.html"] {
        let server = kinds();
        let page = load(&server, path);
        let doc = &page.document;
        let out = doc.descendants(doc.root()).find(|&n| doc.attr_by_name(n, "id") == Some("done")).expect("the page is done");
        heard(&doc.text_content(out));
        once(&server);

        let server = kinds();
        let client = Arc::new(Client::new(Default::default()));
        open(&client, server.url(path), |p| {
            p.until("the end", |p| p.eval("String(!!self.done)") == "true");
            heard(&p.eval("done.textContent"));
            once(&server);
            // The lazy one when it is near.
            assert_eq!(p.eval("far.complete + '' + far.naturalWidth"), "false0");
            p.s.command(Command::Scroll(0.0, 19_900.0), Instant::now());
            p.until("the lazy one", |p| p.eval("L.at(-1)") == "far true1");
        });
    }
}

/// Nobody has asked twice.
fn once(server: &Server) {
    let hits = server.hits.lock().unwrap();
    for (path, (n, ..)) in hits.iter().filter(|h| !h.0.contains("favicon")) {
        assert_eq!(*n, 1, "{path}");
    }
    assert!(!hits.contains_key("/inert.png") && !hits.contains_key("/far.png") && !hits.contains_key("/none2.png"));
}

/// An element can ask again, and for something else.
#[test]
fn an_element_hears_of_its_last_picture() {
    let server = Server::start(vec![
        route("/p.html", "text/html", "<!doctype html><img id=a><picture id=p><img id=b src=/b.png></picture><script>
            var L = []; for (const i of [a, b]) { i.onload = () => L.push(i.id + i.naturalWidth); i.onerror = () => L.push(i.id + '!') }</script>"),
        route("/b.png", "image/png", png(7, 5)),
        route("/404.png", "image/png", png(7, 5)),
        route("/slow.png", "image/png", png(9, 5)).after(300),
        route("/c.png", "image/png", png(8, 5)),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/p.html"), |p| {
        p.until("the first", |p| p.eval("L.join()") == "b7");
        let mut then = |js: &str, want: &str| {
            p.eval(&format!("L.length = 0; {js}; 0"));
            p.until(js, |p| p.eval("L.join()") == want);
        };
        then("a.src = '/slow.png'; a.src = '/b.png'", "a7");
        assert_eq!(server.hits("/slow.png"), 0, "nobody has wanted it");
        // One that is under way when another is asked for, and comes later.
        then("a.src = '/slow.png'; setTimeout(() => a.src = '/b.png', 100); setTimeout(() => L.push('end'), 600)", "a7,end");
        // It is at hand, and yet the event comes later, and once.
        then("a.src = '/b.png'; a.src = '/b.png'", "a7");
        then("a.src = ''; a.src = '/b.png'", "a7");
        then("a.src = '/b.png'; L.push(a.complete)", "true,a7");
        then("a.setAttribute('src', '/none.png')", "a!");
        // Whoever tries once more asks once more.
        then("a.src = '/none.png'", "a!");
        then("a.src = ''; L.push(a.complete)", "true,a!");
        // What is there no more is gone at once, and nobody waits for it.
        then("a.src = '/b.png'", "a7");
        then("a.removeAttribute('src'); L.push(a.complete, a.naturalWidth, a.width, a.currentSrc)", "true,0,0,");
        then("a.src = '/slow.png?1'; const w = a.decode().catch((e) => L.push(e.name)); a.removeAttribute('src'); L.push(a.complete)", "true,EncodingError");
        then("a.decode().catch((e) => L.push(e.name)); new Image().decode().catch((e) => L.push(e.name))", "EncodingError,EncodingError");
        then("const i = document.implementation.createHTMLDocument().createElement('img'); i.src = '/b.png'; i.decode().catch((e) => L.push(e.name))", "EncodingError");
        // Broken from the start, but nobody sees that before the event.
        then("a.src = 'http://['; L.push(a.complete)", "false,a!");
        // The size is that of the picture, without what is around it.
        then("b.style = 'padding: 5px; border: 2px solid'; L.push(b.width, b.height)", "7,5");
        // Each of these asks anew; another base or place does not.
        then("b.crossOrigin = 'use-credentials'", "b7");
        then("b.crossOrigin = 'use-credentials'; L.push(0)", "0");
        then("b.referrerPolicy = 'no-referrer'", "b7");
        then("b.sizes = '7px'", "b7");
        then("const e = document.createElement('base'); e.href = '/elsewhere/'; document.head.append(e); a.setAttribute('src', '/b.png')", "a7");
        then("document.body.append(a); L.push(0)", "0");
        then("document.querySelector('base').remove()", "");
        then("b.removeAttribute('crossorigin'); b.removeAttribute('sizes')", "b7");
        then("a.removeAttribute('src')", "");
        // Some servers say that there is none with a picture.
        then("a.src = '/404.png'; ", "a7");
        then("a.removeAttribute('src')", "");
        then("a.srcset = '/c.png'", "a8");
        // A `<source>` that comes and goes.
        then("const s = document.createElement('source'); s.srcset = '/c.png'; p.prepend(s)", "b8");
        then("p.firstChild.remove()", "b7");
        then("b.loading = 'lazy'; b.src = '/c.png'; b.loading = 'eager'", "b8");
        // Broken by its server for others, but not here.
        then("a.crossOrigin = ''", "a8");
        then("a.removeAttribute('srcset'); a.src = URL.createObjectURL(new Blob(['x']))", "a!");
    });
    assert_eq!(server.hits("/none.png"), 2);
    assert_eq!(server.hits("/slow.png"), 1);
}

/// 10,000 pictures: none is lost, and what nobody holds is given back.
#[test]
fn many_pictures_are_cheap() {
    let server = Server::start(vec![
        route("/p.html", "text/html", "<!doctype html><p id=p></p><script>
            var loaded = 0, broken = 0;
            var many = (n, src) => { for (let i = 0; i < n; i++) { const m = new Image; m.onload = () => loaded++; m.onerror = () => broken++; m.src = src(i) } };</script>"),
        route("/a.png", "image/png", png(7, 5)),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/p.html"), |p| {
        p.eval("many(10000, () => '/a.png'); 0");
        let started = Instant::now();
        p.until("all", |p| p.eval("loaded") == "10000");
        eprintln!("10,000 of one file: {:?}", started.elapsed());
        assert_eq!(server.hits("/a.png"), 1);
        let markup = "loaded = 0; p.innerHTML = '<img src=/a.png onload=loaded++>'.repeat(5000); 0";
        let started = Instant::now();
        p.eval(markup);
        p.until("the markup", |p| p.eval("loaded") == "5000");
        eprintln!("5,000 in markup: {:?}", started.elapsed());
        // A deep tree that is put together piece by piece, from above and below.
        for way in ["at.append(d); at = d", "d.append(at); at = d; i === 1998 && p.append(at)"] {
            p.eval("p.textContent = ''; loaded = 0; 0");
            let started = Instant::now();
            p.eval(&format!("{{ let at = document.createElement('img'); at.onload = () => loaded++; at.src = '/a.png'; if ('{way}'[0] === 'a') {{ p.append(at); at = p }}
                for (let i = 0; i < 1999; i++) {{ const d = document.createElement('b'); {way} }} }} 0"));
            p.until("the deep one", |p| p.eval("loaded") == "1");
            eprintln!("2,000 levels: {:?}", started.elapsed());
        }
        // Those beyond the limit fail. When the others are gone, there is room.
        for _ in 0..2 {
            p.eval("p.textContent = ''; loaded = broken = 0; many(100050, () => '/a.png'); 0");
            p.until("the many", |p| p.eval("loaded + ' ' + broken") == "100000 50");
            p.s.low_memory(lean_mem::MemoryPressure::Critical);
            p.s.run(Instant::now());
        }
        // 3,000 files of 10 kB that nobody holds afterwards.
        p.eval("loaded = broken = 0; const head = '<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"5\" height=\"5\"><!--' + 'x'.repeat(10000);
            many(3000, (i) => 'data:image/svg+xml,' + encodeURIComponent(head + i + '--></svg>')); 0");
        p.until("the files", |p| p.eval("loaded + broken") == "3000");
        assert_eq!(p.eval("broken"), "0");
        for _ in 0..3 {
            p.s.low_memory(lean_mem::MemoryPressure::Critical);
            p.s.run(Instant::now());
        }
        p.eval("many(1, () => '/a.png?last'); 0");
        p.until("the last", |p| p.eval("loaded + broken") == "3001");
        let kept = p.s.memory().images_encoded;
        assert!(kept < 12 << 20, "{kept}");
    });
}

/// The `load` event of a page whose picture never comes does come.
#[test]
fn a_picture_that_never_comes_does_not_hold_the_page() {
    let server = Server::start(vec![
        route("/p.html", "text/html", "<!doctype html><script>var L = []; onload = () => L.push('window')</script><img src=/never.png onerror=\"L.push('error')\">"),
        route("/never.png", "image/png", png(1, 1)).after(60_000),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    let mut o = options();
    o.load.request_timeout = Duration::from_millis(700);
    let mut arrived = Arrived::fetch(&client, &Navigation::to(server.url("/p.html")), o).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut p = Live { s };
    assert_eq!(p.eval("L.join()"), "");
    p.until("both", |p| p.eval("L.join()") == "error,window");
}

/// One that was loaded for an element that is not shown is drawn at once
/// wherever the page wants it.
#[test]
fn a_picture_that_is_here_can_be_shown() {
    let mut red = Pixmap::new(8, 8).unwrap();
    red.data_mut().chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[255, 0, 0, 255]));
    let server = Server::start(vec![
        route("/p.html", "text/html", "<!doctype html><style>body{margin:0}div{height:3000px;background-attachment:fixed}</style><img id=i hidden src=/r.png><div id=b></div><script>0</script>"),
        route("/r.png", "image/png", encode_png(&red)),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    for how in ["b.style.backgroundImage = 'url(/r.png)'; 0", "i.style = 'display:block;width:400px;height:300px'; 0"] {
        open(&client, server.url("/p.html"), |p| {
            p.until("the picture", |p| p.eval("i.complete && i.naturalWidth") == "8");
            p.eval(how);
            let drawn = |p: &mut Live| {
                let picture = p.s.paint(|layout, fonts, images| {
                    let list = layout.display_list(fonts, lean_paint::Rect::new(0.0, 0.0, 400.0, 300.0));
                    lean_paint::render(&list, images, fonts, 400, 300, 1.0, lean_paint::Color::WHITE).unwrap()
                });
                pixel(&picture.unwrap(), 200, 100) == [255, 0, 0]
            };
            p.until(how, drawn);
        });
    }
    assert_eq!(server.hits("/r.png"), 2, "once for each page");
}

/// Events come without anybody painting: in a page in the background, and in a
/// frame far below. Afterwards nobody has anything to do.
#[test]
fn pictures_load_where_nobody_looks() {
    let body = "<!doctype html><img src=/a.png onload=\"n('markup')\"><img src=/none.png onerror=\"n('error')\"><img hidden srcset=/a.png onload=\"n('hidden')\">
        <script>const L = []; function n(w) { L.push(w) }
        const i = new Image; i.onload = () => n('new'); i.src = '/a.png?2'; onload = () => { n('window'); (parent.told || (parent.told = [])).push(L.sort().join()) }</script>";
    let server = Server::start(vec![
        route("/in.html", "text/html", body),
        route("/around.html", "text/html", "<!doctype html><div style=height:20000px></div><iframe src=/in.html></iframe><script>var around; onload = () => around = 1</script>"),
        route("/a.png", "image/png", png(7, 5)).after(50),
        route("/a.png?2", "image/png", png(7, 5)).after(100),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    for (path, visible) in [("/in.html", false), ("/around.html", true), ("/around.html", false)] {
        let mut arrived = Arrived::fetch(&client, &Navigation::to(server.url(path)), options()).unwrap();
        let mut s = PageSession::open(&mut arrived, None, None, visible, &Cancel::default()).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        let mut eval = |s: &mut PageSession, js: &str| {
            s.command(Command::Eval(js.into()), Instant::now());
            s.take_updates().into_iter().find_map(|u| if let Update::Evaluated(v) = u { Some(v.unwrap()) } else { None }).unwrap()
        };
        // Only what `wake_at` asks for, and no layout.
        let idle = |s: &mut PageSession, until: Instant| {
            let mut runs = 0;
            while Instant::now() < until {
                let now = Instant::now();
                if s.wake_at(now).is_some_and(|t| t <= now) {
                    s.run(now);
                    runs += 1;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            runs
        };
        let done = if path == "/in.html" { "String(self.told)" } else { "around ? String(self.told) : ''" };
        while eval(&mut s, done) != "error,hidden,markup,new,window" {
            assert!(Instant::now() < end, "{path} {visible}: {}", eval(&mut s, done));
            idle(&mut s, Instant::now() + Duration::from_millis(20));
        }
        idle(&mut s, Instant::now() + Duration::from_millis(400));
        let runs = idle(&mut s, Instant::now() + Duration::from_millis(400));
        assert!(runs < 40, "{path} {visible}: {runs} runs in 400 ms of rest");
    }
}

/// How far away a lazy picture is counts sideways too, and in the boxes around
/// it that scroll or cut off what is in them.
#[test]
fn lazy_pictures_in_boxes_that_scroll() {
    let body = "<!doctype html><style>body{margin:0} .s{width:100px;height:100px;overflow:scroll} .w{display:flex} .w>*{flex-shrink:0}</style>
        <div class='s w' id=wide><img loading=lazy src=/first.png><div style='width:10000vw'></div><img loading=lazy src=/right.png></div>
        <div class=s id=tall><img loading=lazy src=/top.png><div style='height:10000vh'></div><img loading=lazy src=/bottom.png></div>
        <div class=s id=outer><div class=s id=inner><div style='height:10000vh'></div><img loading=lazy src=/deep.png></div></div>
        <div style='width:200px;height:200px;overflow:hidden'><img id=out loading=lazy src=/out.png width=5 style='margin-left:-10000vw'></div>
        <div style='height:0;overflow:hidden'><img loading=lazy src=/shut.png></div>";
    let names = ["/first.png", "/top.png", "/shut.png", "/right.png", "/bottom.png", "/deep.png", "/out.png"];
    for script in ["<script>0</script>", ""] {
        let mut routes = vec![route("/p.html", "text/html", format!("{body}{script}"))];
        routes.extend(names.map(|n| route(n, "image/png", png(5, 5))));
        let server = Server::start(routes);
        load(&server, "/p.html");
        assert_eq!(names.map(|n| server.hits(n)), [1, 1, 1, 0, 0, 0, 0], "{script}");
        open(&Arc::new(Client::new(Default::default())), server.url("/p.html"), |p| {
            let settle = |p: &mut Live| {
                for _ in 0..30 {
                    p.s.run(Instant::now());
                    p.s.refresh();
                    if p.s.wants_animation() {
                        p.s.animate();
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            settle(p);
            assert_eq!(names.map(|n| server.hits(n)), [2, 2, 2, 0, 0, 0, 0], "{script}");
            // By the user,
            let mods = lean_shell::session::Mods::default();
            p.s.command(Command::Mouse { kind: lean_shell::session::MouseKind::Move, point: (50.0, 150.0), mods }, Instant::now());
            p.s.command(Command::Wheel { point: (50.0, 150.0), delta: (0.0, 1e7), mods, notched: false }, Instant::now());
            settle(p);
            assert_eq!(names.map(|n| server.hits(n)), [2, 2, 2, 0, 1, 0, 0], "{script}");
            if script.is_empty() {
                return;
            }
            // by a script, and as the page changes.
            for (js, now) in [("wide.scrollLeft = 1e7", [2, 2, 2, 1, 1, 0, 0]), ("inner.scrollTop = 1e7", [2, 2, 2, 1, 1, 1, 0]), ("out.style.margin = 0", [2, 2, 2, 1, 1, 1, 1])] {
                p.eval(js);
                settle(p);
                assert_eq!(names.map(|n| server.hits(n)), now, "{js}");
            }
        });
    }
}

/// In a box that is scaled, scrolling moves what is in it as much more.
#[test]
fn a_box_that_is_scaled_scrolls_by_more() {
    let body = "<!doctype html><style>body{margin:0}</style>
        <div id=box style='width:100px;height:100px;overflow:scroll;transform:scale(2);transform-origin:0 0'>
        <div style='height:10000px'></div><img id=i loading=lazy src=/deep.png width=5 height=5 style='display:block'></div>
        <div id=turned style='width:100px;height:100px;overflow:scroll;transform:rotate(90deg)'><div id=t style='width:300px;height:10px'></div></div>";
    let server = Server::start(vec![route("/p.html", "text/html", format!("{body}<script>0</script>")), route("/deep.png", "image/png", png(5, 5))]);
    open(&Arc::new(Client::new(Default::default())), server.url("/p.html"), |p| {
        let at = "(() => { const r = i.getBoundingClientRect(); return [r.x, r.y, r.width].join() })()";
        assert_eq!((p.eval(at).as_str(), server.hits("/deep.png")), ("0,20000,10", 0));
        assert_eq!(p.eval("box.scrollTop = 1e7; box.scrollTop").as_str(), "9905");
        assert_eq!(p.eval(at), "0,190,10");
        p.until("the picture", |_| server.hits("/deep.png") == 1);
        // Turned to the right, what is scrolled to the left goes up.
        let y = "Math.round(t.getBoundingClientRect().y - turned.getBoundingClientRect().y)";
        assert_eq!((p.eval(y), p.eval("turned.scrollLeft = 50; 0"), p.eval(y)), ("0".into(), "0".into(), "-50".into()));
    });
}

/// What is known of a node ends with it, also if too much has changed to list
/// it: others get its id.
#[test]
fn freed_pictures_are_forgotten() {
    let server = Server::start(vec![route("/p.html", "text/html", "<!doctype html><p id=p></p><script>var ok = 0, bad = 0</script>"), route("/a.png", "image/png", png(5, 5)), route("/b.png", "image/png", png(9, 9))]);
    open(&Arc::new(Client::new(Default::default())), server.url("/p.html"), |p| {
        // More nodes go at once than changes are listed.
        p.eval("{ const t = document.createElement('div'); t.innerHTML = '<b><i></i><u></u></b>';
            for (let k = 0; k < 100000; k++) { const c = t.firstChild.cloneNode(true), m = new Image; m.onload = () => ok++; m.onerror = () => bad++; c.append(m); m.src = '/a.png' } } 0");
        let end = Instant::now() + Duration::from_secs(60);
        while p.eval("ok") != "100000" {
            assert!(Instant::now() < end, "{}", p.eval("ok + ' ' + bad"));
            p.s.run(Instant::now());
            p.s.refresh();
        }
        for _ in 0..4 {
            p.s.low_memory(lean_mem::MemoryPressure::Critical);
            p.s.run(Instant::now());
            p.s.refresh();
        }
        p.eval("ok = bad = 0; p.innerHTML = '<img src=/b.png onload=ok++ onerror=bad++>'.repeat(50); var hold = []; for (let k = 0; k < 500; k++) { const m = new Image; m.onload = () => ok++; m.onerror = () => bad++; m.src = '/a.png'; hold.push(m) } 0");
        let end = Instant::now() + Duration::from_secs(5);
        while p.eval("ok + bad") != "550" && Instant::now() < end {
            p.s.run(Instant::now());
            p.s.refresh();
        }
        assert_eq!(p.eval("ok + ' ' + bad + ' ' + [...p.children].filter((i) => i.naturalWidth !== 9).length + ' ' + hold.filter((i) => i.naturalWidth !== 5).length"), "550 0 0 0");
    });
}

/// Markup in a document without a window is only read: nothing in it loads and
/// none of its handlers runs, whatever way it came there.
#[test]
fn pictures_need_a_window() {
    const M: &str = "<img src=/evil.png onerror=ran++ onload=ran++>";
    let ways = [
        "keep = document.implementation.createHTMLDocument(''); keep.body.innerHTML = M",
        "keep = document.implementation.createHTMLDocument('').createElement('div'); keep.innerHTML = M",
        "keep = new DOMParser().parseFromString(M, 'text/html')",
        "keep = new DOMParser().parseFromString(M, 'text/html'); keep.images[0].complete || keep.images[0].decode().catch(() => 0)",
        "keep = new DOMParser().parseFromString('<img onerror=ran++>', 'text/html').images[0]; keep.src = '/evil.png'",
        "keep = new DOMParser().parseFromString('<p>', 'text/html').body.firstChild; keep.remove(); keep.innerHTML = M",
        "keep = document.implementation.createDocument('http://www.w3.org/1999/xhtml', 'html'); keep.documentElement.innerHTML = '<img src=\"/evil.png\" onerror=\"ran++\"/>'",
        "x = new XMLHttpRequest(); x.open('GET', '/doc.xml'); x.onload = () => { keep = x.responseXML; keep.documentElement.firstChild.setAttribute('src', '/evil.png'); document.title = 'set' }; x.send()",
        "keep = document.createElement('template'); keep.innerHTML = M; keep.content.firstChild.src = '/evil.png'",
        "t = document.createElement('template'); t.innerHTML = '<div></div>'; keep = t.content.cloneNode(true); keep.firstChild.innerHTML = M",
        "t = document.createElement('template'); t.innerHTML = '<div></div>'; keep = t.content.firstChild; keep.remove(); keep.innerHTML = M",
        "t = new DOMParser().parseFromString(M, 'text/html'); r = t.createRange(); r.selectNodeContents(t.body); keep = r.extractContents()",
        "t = new DOMParser().parseFromString('<p>', 'text/html'); r = t.createRange(); r.selectNodeContents(t.body); keep = r.createContextualFragment(M)",
        "t = document.implementation.createHTMLDocument(''); keep = t.importNode(document.createElement('div')); keep.innerHTML = M",
        "t = document.implementation.createHTMLDocument(''); keep = t.adoptNode(document.createElement('div')); keep.innerHTML = M",
        "t = document.implementation.createHTMLDocument(''); t.body.innerHTML = M; i = t.images[0]; i.dispatchEvent(new Event('error')); keep = t",
        "t = document.implementation.createHTMLDocument(''); t.body.innerHTML = M; keep = [t, t.images[0].onerror]; if (keep[1] !== null) ran++",
        "t = document.implementation.createHTMLDocument(''); t.body.innerHTML = '<audio src=/evil.png onerror=ran++></audio>'; t.body.firstChild.src = '/evil.png'; keep = t",
    ];
    for way in ways {
        let routes = vec![route("/p.html", "text/html", "<!doctype html><p id=p></p><script>var ran = 0, keep, t, r, x, i</script>"), route("/doc.xml", "text/xml", "<a><img xmlns='http://www.w3.org/1999/xhtml' onerror='ran++'/></a>")];
        let server = Server::start(routes);
        open(&Arc::new(Client::new(Default::default())), server.url("/p.html"), |p| {
            p.eval(&format!("const M = '{M}'; {way}; 0"));
            for _ in 0..40 {
                p.s.run(Instant::now());
                p.s.refresh();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!((p.eval("ran").as_str(), server.hits("/evil.png")), ("0", 0), "{way}");
        });
    }
}

/// As soon as it gets one, it loads, and its handlers run.
#[test]
fn pictures_load_when_they_get_a_window() {
    let ways = [
        "const d = new DOMParser().parseFromString(M, 'text/html'); p.append(d.images[0])",
        "const d = new DOMParser().parseFromString(M, 'text/html'); keep = document.adoptNode(d.images[0])",
        "const d = new DOMParser().parseFromString(M, 'text/html'); keep = document.importNode(d.images[0])",
        "const d = new DOMParser().parseFromString(M, 'text/html'); d.images[0].onload; d.images[0].dispatchEvent(new Event('load')); p.append(d.images[0])",
        "const t = document.createElement('template'); t.innerHTML = M; p.append(t.content)",
        "const t = document.createElement('template'); t.innerHTML = M; p.append(t.content.cloneNode(true))",
        "const t = document.createElement('template'); t.innerHTML = M; keep = document.importNode(t.content, true)",
        "const t = document.createElement('template'); t.innerHTML = M; keep = document.createElement('div'); keep.append(t.content.firstChild)",
    ];
    for way in ways {
        let server = Server::start(vec![route("/p.html", "text/html", "<!doctype html><p id=p></p><script>var ran = 0, keep</script>"), route("/a.png", "image/png", png(5, 5))]);
        open(&Arc::new(Client::new(Default::default())), server.url("/p.html"), |p| {
            p.eval(&format!("const M = '<img src=/a.png onload=ran++>'; {way}; 0"));
            p.until(way, |p| p.eval("ran") != "0");
            for _ in 0..10 {
                p.s.run(Instant::now());
                p.s.refresh();
            }
            assert_eq!((p.eval("ran").as_str(), server.hits("/a.png")), ("1", 1), "{way}");
        });
    }
}

/// However often a `<source>` changes, each picture beside it is looked at once.
#[test]
fn changes_of_a_source_do_not_multiply() {
    let server = Server::start(vec![route("/p.html", "text/html", "<!doctype html><script>0</script>"), route("/a.png", "image/png", png(5, 5)), route("/b.png", "image/png", png(9, 9))]);
    open(&Arc::new(Client::new(Default::default())), server.url("/p.html"), |p| {
        p.eval("var P = document.createElement('picture'); P.innerHTML = '<img src=/a.png><source>' + '<img src=/a.png>'.repeat(4000); var S = P.children[1]; 0");
        p.until("the pictures", |p| p.eval("P.lastChild.naturalWidth") == "5");
        let t = Instant::now();
        p.eval("for (let i = 0; i < 200000; i++) { if (i & 1) S.media = 'x' + i; else S.sizes = i + 'px' } S.media = ''; S.srcset = '/b.png'; 0");
        p.until("the other picture", |p| p.eval("P.lastChild.naturalWidth") == "9");
        // One before it does not ask it.
        assert_eq!(p.eval("P.firstChild.naturalWidth"), "5");
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    });
}

fn svg_of(color: &str) -> String {
    format!("<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'><rect width='8' height='8' fill='{color}'/></svg>")
}

/// `object-src` and `img-src` are two rules: neither element answers for the
/// other, whichever comes first, also with a `blob:` URL.
#[test]
fn objects_and_pictures_have_rules_of_their_own() {
    let ways = ["/a.svg", "blob"];
    for (policy, want) in [("object-src 'none'", "loaded"), ("img-src 'none'", "failed")] {
        for way in ways {
            let html = "<!doctype html><p id=p></p><object id=o type=image/svg+xml width=8 height=8></object><script>var L = []</script>";
            let page = route("/p.html", "text/html", html).header(&format!("Content-Security-Policy: {policy}"));
            let server = Server::start(vec![page, route("/a.svg", "image/svg+xml", svg_of("red"))]);
            open(&Arc::new(Client::new(Default::default())), server.url("/p.html"), |p| {
                p.eval(&format!("var U = '{way}'; if (U === 'blob') U = URL.createObjectURL(new Blob([\"{}\"], {{ type: 'image/svg+xml' }})); o.data = U; 0", svg_of("red")));
                for _ in 0..60 {
                    p.s.run(Instant::now());
                    p.s.refresh();
                    std::thread::sleep(Duration::from_millis(5));
                }
                p.eval("p.innerHTML = `<img src='${U}' onload=L.push('loaded') onerror=L.push('failed')>`; 0");
                p.until("an answer", |p| p.eval("L.length") != "0");
                assert_eq!(p.eval("L.join()"), want, "{policy}, {way}");
            });
        }
    }
}

/// A `blob:` URL that is gone fails for whoever asks for it, also if a style
/// has named it before, and the window loads.
#[test]
fn a_blob_that_is_gone_fails() {
    let html = "<!doctype html><p id=p></p><img src=/slow.png><script>var L = []; onload = () => L.push('window')</script>";
    let server = Server::start(vec![route("/p.html", "text/html", html), route("/slow.png", "image/png", png(5, 5)).after(1000)]);
    open(&Arc::new(Client::new(Default::default())), server.url("/p.html"), |p| {
        p.eval("var u = URL.createObjectURL(new Blob(['x'])); URL.revokeObjectURL(u); p.style = `width:9px;height:9px;background:url(${u})`; 0");
        for _ in 0..40 {
            p.s.run(Instant::now());
            p.s.refresh();
            std::thread::sleep(Duration::from_millis(5));
        }
        p.eval("var i = new Image; i.onerror = () => L.push('error'); i.src = u; 0");
        let end = Instant::now() + Duration::from_secs(8);
        while p.eval("L.join()") != "error,window" && Instant::now() < end {
            p.s.run(Instant::now());
            p.s.refresh();
        }
        assert_eq!(p.eval("L.join() + ' ' + document.readyState"), "error,window complete");
    });
}

/// Densities that make a picture larger than anything end somewhere.
#[test]
fn sizes_of_pictures_are_finite() {
    let server = Server::start(vec![route("/p.html", "text/html", "<!doctype html><p id=p></p><script>var n = 0</script>"), route("/a.svg", "image/svg+xml", svg_of("red"))]);
    open(&Arc::new(Client::new(Default::default())), server.url("/p.html"), |p| {
        for (set, sizes) in [("/a.svg 1e-38x", ""), ("/a.svg 1e-45x", ""), ("/a.svg 1w", "3e38px"), ("/a.svg 1w", "1e30px")] {
            p.eval(&format!("n = 0; p.innerHTML = '<img onload=n++>'; p.firstChild.sizes = '{sizes}'; p.firstChild.srcset = '{set}'; 0"));
            p.until(set, |p| p.eval("n") == "1");
            let size = "(() => { const r = p.firstChild.getBoundingClientRect(); return [r.width, r.height, p.firstChild.naturalWidth, document.documentElement.scrollWidth].every((v) => Number.isFinite(v) && v < 1e9) })()";
            assert_eq!(p.eval(size), "true", "{set} {sizes}: {}", p.eval("p.firstChild.getBoundingClientRect().width"));
            p.eval("document.createElement('canvas').getContext('2d').drawImage(p.firstChild, 0, 0); 0");
        }
        assert_eq!(p.eval("1 + 1"), "2");
    });
}

/// An event that is on its way when its element gets another picture, or none,
/// does not come.
#[test]
fn events_of_pictures_are_for_what_they_ask_now() {
    let server = Server::start(vec![
        route("/p.html", "text/html", "<!doctype html><script>var L = []</script>"),
        route("/a.png", "image/png", png(5, 5)).after(200),
        route("/b.png", "image/png", png(9, 9)).after(200),
    ]);
    open(&Arc::new(Client::new(Default::default())), server.url("/p.html"), |p| {
        // All three hear in the same step; the first one changes the others.
        p.eval("var [a, b, c] = [0, 1, 2].map((k) => { const i = new Image; i.onload = () => L.push(k + ':' + i.naturalWidth); i.onerror = () => L.push(k + ' failed'); return i });
            a.onload = () => { L.push('0'); b.src = '/b.png'; c.removeAttribute('src') }; for (const i of [a, b, c]) i.src = '/a.png'; 0");
        p.until("the other picture", |p| p.eval("L.length") != "0" && p.eval("L.includes('1:9')") == "true");
        assert_eq!(p.eval("L.join()"), "0,1:9");
    });
}

/// What is drawn is the picture that the element has at the call, and a pattern
/// keeps it, whatever the element asks for next. A canvas that has seen a
/// picture of another origin stays closed.
#[test]
fn a_canvas_keeps_the_picture_of_the_call() {
    let other = Server::start(vec![route("/o.svg", "image/svg+xml", svg_of("blue"))]);
    let server = Server::start(vec![
        route("/p.html", "text/html", "<!doctype html><script>var L = []</script>"),
        route("/red.svg", "image/svg+xml", svg_of("red")),
        route("/blue.svg", "image/svg+xml", svg_of("blue")),
    ]);
    open(&Arc::new(Client::new(Default::default())), server.url("/p.html"), |p| {
        let foreign = other.url("/o.svg");
        p.eval(&format!("var keep = ['/red.svg', '/blue.svg', '{foreign}'].map((s) => {{ const i = new Image; i.onload = () => L.push(1); i.src = s; return i }}); 0"));
        p.until("the pictures", |p| p.eval("L.length") == "3");
        let draw = "x.drawImage(i, 0, 0); CHANGE";
        let before = "x.fillStyle = x.createPattern(i, 'repeat'); x.fillRect(0, 0, 8, 8); CHANGE";
        let after = "const q = x.createPattern(i, 'repeat'); CHANGE; x.fillStyle = q; x.fillRect(0, 0, 8, 8)";
        for how in [draw, before, after] {
            let mut run = |first: &str, change: &str| {
                p.eval(&format!(
                    "(() => {{ const i = new Image; i.src = '{first}'; const x = document.createElement('canvas').getContext('2d');
                    {}; try {{ return x.getImageData(2, 2, 1, 1).data.join() }} catch (e) {{ return e.name }} }})()",
                    how.replace("CHANGE", change)
                ))
            };
            for change in ["i.src = '/blue.svg'", &format!("i.src = '{foreign}'"), "i.srcset = '/blue.svg'", "i.removeAttribute('src')"] {
                assert_eq!(run("/red.svg", change), "255,0,0,255", "{how}: {change}");
            }
            assert_eq!(run(&foreign, "i.src = '/red.svg'"), "SecurityError", "{how}");
        }
    });
}

/// `document.open()` takes the handlers of what was in the document, so nobody
/// hears of its pictures. It stops no request, so others do hear of theirs.
#[test]
fn pictures_of_a_document_that_script_opens() {
    let inner = "<!doctype html><img src=/a.png onload='top.L.push(1)'><script>const i = new Image; i.onload = i.onerror = () => top.L.push(2); i.src = '/b.png'</script>";
    let server = Server::start(vec![
        route("/p.html", "text/html", "<!doctype html><script>var L = []</script><iframe id=f src=/in.html></iframe>"),
        route("/in.html", "text/html", inner),
        route("/a.png", "image/png", png(5, 5)).after(500),
        route("/b.png", "image/png", png(5, 5)).after(700),
    ]);
    open(&Arc::new(Client::new(Default::default())), server.url("/p.html"), |p| {
        p.until("both requests", |_| server.hits("/a.png") + server.hits("/b.png") == 2);
        assert_eq!(p.eval("const had = L.length; f.contentDocument.open(); f.contentDocument.close(); had"), "0");
        p.until("the other one", |p| p.eval("L.includes(2)") == "true");
        assert_eq!(p.eval("L.join()"), "2");
    });
}

/// A frame whose address is that of a picture has a document with an `<img>`,
/// which the page can reach if it is of the same origin. The picture is not
/// sent for twice, whatever its own response forbids.
#[test]
fn a_picture_in_a_frame_is_a_document() {
    let page = |src: &str| format!("<!doctype html><script>var L = []</script><iframe id=f src=\"{src}\" onload='L.push(1)'></iframe>");
    let server = Server::start(vec![
        route("/p.html", "text/html", page("/a.png?x=1&amp;y#z")),
        route("/strict.html", "text/html", page("/b.png")),
        route("/broken.html", "text/html", page("/c.png")),
        route("/boxed.html", "text/html", page("/a.png?x=1&amp;y").replace("<iframe", "<iframe sandbox")),
        route("/a.png?x=1&y", "image/png", png(7, 5)),
        route("/b.png", "image/png", png(6, 4)).header("Content-Security-Policy: default-src 'none'"),
        route("/c.png", "image/png", "\x7fno picture\0"),
    ]);
    let client = || Arc::new(Client::new(Default::default()));
    let shown = "(() => { const d = f.contentDocument, i = d.images[0]; return [d.images.length, d.body.children.length, i.complete, i.naturalWidth, i.naturalHeight, d.compatMode].join() })()";
    for (at, file, want) in [
        ("/p.html", "/a.png?x=1&y", "1,1,true,7,5,CSS1Compat"),
        ("/strict.html", "/b.png", "1,1,true,6,4,CSS1Compat"),
        ("/broken.html", "/c.png", "1,1,true,0,0,CSS1Compat"),
    ] {
        open(&client(), server.url(at), |p| {
            p.until("load", |p| p.eval("L.length") == "1");
            p.until("the picture", |p| p.eval("f.contentDocument.images[0]?.complete") == "true");
            assert_eq!(p.eval(shown), want, "{at}");
            assert_eq!(p.eval("new URL(f.contentDocument.URL).pathname"), file.split('?').next().unwrap());
        });
        assert_eq!(server.hits(file), 1, "{at}");
    }
    // Not for others, and a tab still has the file to save.
    open(&client(), server.url("/boxed.html"), |p| {
        p.until("load", |p| p.eval("L.length") == "1");
        assert_eq!(p.eval("String(f.contentDocument)"), "null");
    });
    assert!(Arrived::fetch(&client(), &Navigation::to(server.url("/b.png")), options()).is_err());
}

/// An address that is none will never bring a picture, whether script waits for it or not.
#[test]
fn a_picture_without_a_real_address_is_its_text() {
    // The script is in front of the picture, or behind it.
    for (first, script) in [("<script>0</script>", ""), ("", "<script>0</script>")] {
        let page = format!("<!doctype html>{first}<style>body{{margin:0;font:16px/20px sans-serif}}div{{width:300px}}</style>
            <div id=d><img id=a src='http://[' width=40 height=70 alt='Portrait of a person'></div>{script}");
        let server = Server::start(vec![route("/p.html", "text/html", page)]);
        let client = Arc::new(Client::new(Default::default()));
        open(&client, server.url("/p.html"), |p| {
            let high = |p: &mut Live| p.eval("d.offsetHeight");
            p.until("the text", |p| high(p) == "20");
            p.eval(&format!("a.src = '{}'; 0", "data:image/svg+xml,<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"9\" height=\"9\"/>"));
            p.until("the picture", |p| p.eval("a.naturalWidth + ' ' + a.height") == "9 70");
            p.eval("a.src = 'http://['; 0");
            p.until("the text again", |p| high(p) == "20");
        });
    }
}

/// A picture keeps its place until it is known that it will not come. Then its
/// text is there instead, also for the script that hears of it.
#[test]
fn a_failed_picture_is_its_text() {
    let page = "<!doctype html><style>body{margin:0;font:16px/20px sans-serif}div{width:300px}</style>
        <div><img id=a src=/text.png width=40 height=40 alt='Portrait of a person who writes' onerror='L.push(this.width)'></div>
        <div><img id=b src=/text.png width=40 height=40 style='display:block;height:auto' alt='Portrait of a person who writes' onerror='L.push(this.height)'></div>
        <div><img id=c src=/text.png width=40 height=40 alt=''></div><script>var L = []</script>";
    let server = Server::start(vec![
        route("/p.html", "text/html", page),
        route("/text.png", "image/png", "no picture").after(700),
        route("/again.png", "image/png", "bad").after(700),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/p.html"), |p| {
        assert_eq!(p.eval("L.length + ' ' + a.width + ' ' + a.height"), "0 40 40");
        p.until("both events", |p| p.eval("L.length") == "2");
        assert_eq!(p.eval("L[0] > 200 && L[1] >= 80 || L.join()"), "true");
        assert_eq!(p.eval("a.width > 200 && a.parentNode.offsetHeight == 20 && b.width == 40 && b.offsetHeight >= 80"), "true");
        assert_eq!(p.eval("c.width + ' ' + c.height"), "40 40");
        assert_eq!(p.eval("a.src='/again.png'; a.width + ' ' + a.height"), "40 40");
        p.until("second failure", |p| p.eval("L.length == 3 && a.width > 200") == "true");
        // Another one that comes has the size again.
        p.eval(&format!("a.src = '{}'; 0", "data:image/svg+xml,<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"9\" height=\"9\"/>"));
        p.until("the picture", |p| p.eval("a.naturalWidth + ' ' + a.width + ' ' + a.height") == "9 40 40");
    });
}

#[test]
fn a_picture_without_a_matching_source_uses_its_title() {
    let page = "<!doctype html><picture><source media='not all' srcset='/unused.png'>
        <img id=a width=40 height=40 title='Portrait of a person who writes'></picture><script>0</script>";
    let server = Server::start(vec![route("/p.html", "text/html", page)]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/p.html"), |p| {
        p.until("title", |p| p.eval("a.width > 100") == "true");
        assert_eq!(p.eval("a.title='x'; a.width < 40"), "true");
        assert_eq!(p.eval("a.alt=''; a.width"), "40");
    });
}

fn blue_icon(markup: &str) {
    let page = format!("<!doctype html><style>body{{margin:0}} div,svg{{display:block;width:40px;height:40px}}</style>{markup}");
    let server = Server::start(vec![
        route("/", "text/html", page),
        route("/blue.svg", "image/svg+xml", "<svg xmlns='http://www.w3.org/2000/svg' width='40' height='40'><rect width='40' height='40' fill='blue'/></svg>"),
    ]);
    let picture = shot(&load(&server, "/"));
    assert_eq!(pixel(&picture, 20, 20), [0, 0, 255]);
    assert_eq!(server.hits("/blue.svg"), 1);
}

#[test]
fn whole_icon_content() {
    blue_icon("<div style='content:url(blue.svg)'><div style='background:red'></div></div>");
}

#[test]
fn whole_icon_image() {
    blue_icon("<svg><image href='blue.svg' width='40' height='40'/></svg>");
}

#[test]
fn whole_icon_use() {
    blue_icon("<svg><use href='blue.svg'/></svg>");
}

#[test]
fn whole_icons_share_files_but_do_not_follow_nested_links() {
    let icon = "<svg xmlns='http://www.w3.org/2000/svg' width='20' height='20'><rect width='20' height='20' fill='blue'/><image href='nested.svg' width='20' height='20'/></svg>";
    let other = Server::start(vec![route("/other.svg", "image/svg+xml", icon)]);
    let page = format!("<!doctype html><style>body{{margin:0}}</style><svg width=120 height=20>
        <image xlink:href='a.svg' width='20' height='20'/>
        <use href='a.svg' x='20'/><use href='b.svg' x='40'/>
        <image href='{}' x='60' width='20' height='20'/><use href='{}' x='80'/>
        <use href='a.svg#root' x='100'/></svg>", other.url("/other.svg"), other.url("/other.svg"));
    let server = Server::start(vec![
        route("/", "text/html", page.clone()),
        route("/blocked", "text/html", page).header("Content-Security-Policy: img-src 'none'"),
        route("/a.svg", "image/svg+xml", icon),
        route("/b.svg", "image/svg+xml", icon.replace("blue", "red")),
        route("/nested.svg", "image/svg+xml", icon),
    ]);
    let white = [255; 3];
    let row = |path| {
        let p = shot(&load(&server, path));
        [10, 30, 50, 70, 90, 110].map(|x| pixel(&p, x, 10))
    };
    assert_eq!(row("/"), [[0, 0, 255], [0, 0, 255], [255, 0, 0], white, white, white]);
    assert_eq!(row("/blocked"), [white; 6]);
    assert_eq!((server.hits("/a.svg"), server.hits("/b.svg")), (1, 1));
    assert_eq!((server.hits("/nested.svg"), other.hits("/other.svg")), (0, 0));
}

fn local_svg_effect(css: &str) {
    let page = format!("<!doctype html><style>body{{margin:0}}div{{margin-left:10px;width:40px;height:40px;background:red;{css}}}</style>
        <div></div><svg width='0' height='0'><defs>
        <clipPath id='cut'><circle cx='20' cy='20' r='12'/></clipPath>
        <mask id='shade'><circle cx='20' cy='20' r='12' fill='white'/></mask>
        </defs></svg>");
    let server = Server::start(vec![route("/", "text/html", page)]);
    let p = shot(&load(&server, "/"));
    assert_eq!(pixel(&p, 30, 20), [255, 0, 0]);
    assert_eq!(pixel(&p, 12, 2), [255; 3]);
    assert_eq!(server.hits("/"), 1);
}

#[test]
fn local_svg_clip_on_html() {
    local_svg_effect("clip-path:url(#cut)");
}

#[test]
fn local_svg_mask_on_html() {
    local_svg_effect("mask:url(#shade)");
}

#[test]
fn local_svg_clip_hit_testing_tracks_box_size() {
    let page = "<!doctype html><style>body{margin:0}div{width:40px;height:40px;clip-path:url(#half)}</style>
        <div id='box'></div><svg width='0' height='0'><defs>
        <clipPath id='half' clipPathUnits='objectBoundingBox'><path d='M0 0H.5V1H0Z'/></clipPath>
        </defs></svg><script>0</script>";
    let server = Server::start(vec![route("/", "text/html", page)]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/"), |p| {
        let hits = "[10,30,50].map(x => document.elementFromPoint(x,10).id === 'box').join()";
        assert_eq!(p.eval(hits), "true,false,false");
        p.eval("document.getElementById('box').style.width='80px'; 0");
        assert_eq!(p.eval(hits), "true,true,false");
    });
}

#[test]
fn local_svg_mask_luminance_and_alpha_cover_children() {
    let page = "<!doctype html><style>body{margin:0}div,p{margin:0;width:60px;height:20px}p{background:blue}</style>
        <div style='mask:url(#lum)'><p></p></div><div style='mask-image:url(#alpha)'><p></p></div>
        <svg width='0' height='0'><defs>
        <mask id='lum'><rect width='40' height='20' fill='white'/><rect width='20' height='20' fill='black'/></mask>
        <mask id='alpha' style='mask-type:alpha'><rect width='40' height='20' fill='black'/></mask>
        </defs></svg>";
    let server = Server::start(vec![route("/", "text/html", page)]);
    let p = shot(&load(&server, "/"));
    let row = |y| [10, 30, 50].map(|x| pixel(&p, x, y));
    let blue = [0, 0, 255];
    assert_eq!(row(10), [[255; 3], blue, [255; 3]]);
    assert_eq!(row(30), [blue, blue, [255; 3]]);
    assert_eq!(server.hits("/"), 1);
}

#[test]
fn local_svg_clip_use_and_empty_clip() {
    let page = "<!doctype html><style>body{margin:0}div{width:40px;height:40px;background:red;clip-path:url(#full)}</style>
        <div id='box'></div><div style='clip-path:url(#empty)'></div>
        <svg width='0' height='0'><defs><rect id='r' width='40' height='40'/>
        <clipPath id='full'><use href='#r'/></clipPath><clipPath id='empty'></clipPath>
        <clipPath id='part' clipPathUnits='objectBoundingBox'><use xlink:href='#small' x='.1' transform='translate(.1 0)'/></clipPath>
        <rect id='small' width='.25' height='1' transform='translate(.1 0)'/>
        <clipPath id='bad'><use href='#missing'/><use id='loop' href='#loop'/><use href='#hidden'/><use href='#chain'/></clipPath>
        <rect id='hidden' display='none' width='40' height='40'/><use id='chain' href='#r'/>
        </defs></svg><script>0</script>";
    let server = Server::start(vec![route("/", "text/html", page)]);
    let pic = shot(&load(&server, "/"));
    assert_eq!(pixel(&pic, 20, 60), [255; 3]);
    assert_eq!(pixel(&pic, 20, 20), [255, 0, 0]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/"), |p| {
        let hits = "[10,16,24,36].map(x => + (document.elementFromPoint(x,10).id === 'box')).join('')";
        for (id, want) in [("full", "1111"), ("empty", "0000"), ("part", "0100"), ("bad", "0000"), ("full", "1111")] {
            p.eval(&format!("document.getElementById('box').style.clipPath='url(#{id})'; 0"));
            assert_eq!(p.eval(hits), want, "{id}");
        }
    });
}

#[test]
fn local_svg_masks_release_old_sizes_but_keep_shared_images() {
    let page = "<!doctype html><style>body{margin:0}div{width:40px;height:20px;background:red;mask:url(#m)}</style>
        <div id='changing'></div><div></div><svg width='0' height='0'><defs>
        <mask id='m' maskContentUnits='objectBoundingBox'><rect width='.5' height='1' fill='white'/></mask>
        </defs></svg><script>0</script>";
    let server = Server::start(vec![route("/", "text/html", page)]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/"), |p| {
        let initial = p.s.memory().images_encoded;
        assert!(initial > 0);
        let mut peak = initial;
        for width in (41..=240).chain([40, 100, 40]) {
            assert_eq!(p.eval(&format!("changing.style.width='{width}px'; changing.offsetWidth")), width.to_string());
            peak = peak.max(p.s.memory().images_encoded);
            if matches!(width, 40 | 100 | 240) {
                let pic = p.s.paint(|layout, fonts, images| {
                    let list = layout.display_list(fonts, lean_paint::Rect::new(0.0, 0.0, 250.0, 40.0));
                    lean_paint::render(&list, images, fonts, 250, 40, 1.0, lean_paint::Color::WHITE).unwrap()
                }).unwrap();
                for (y, w) in [(10, width), (30, 40)] {
                    assert_eq!(pixel(&pic, w / 4, y), [255, 0, 0]);
                    assert_eq!(pixel(&pic, 3 * w / 4, y), [255; 3]);
                }
            }
        }
        assert!(peak <= initial * 3, "initial {initial}, peak {peak}");
        assert_eq!(p.s.memory().images_encoded, initial);
        p.eval("document.querySelectorAll('div').forEach(d => d.style.mask = 'none'); 0");
        assert!(p.s.memory().images_encoded < initial);
    });
}

fn dual_href_icon(tag: &str) {
    let page = format!("<!doctype html><style>body{{margin:0}}</style><svg style='display:block' width='32' height='8'>
        <rect width='8' height='8' fill='red'/>
        <{tag} x='8' width='8' height='8' href='a.svg' xlink:href='a.svg'/>
        <{tag} x='16' width='8' height='8' xlink:href='unused.svg' href='a.svg'/>
        <{tag} x='24' width='8' height='8' href='' xlink:href='a.svg'/></svg>");
    let server = Server::start(vec![
        route("/", "text/html", page),
        route("/a.svg", "image/svg+xml", svg_of("blue")),
        route("/unused.svg", "image/svg+xml", svg_of("green")),
    ]);
    let pic = shot(&load(&server, "/"));
    assert_eq!([4, 12, 20, 28].map(|x| pixel(&pic, x, 4)),
        [[255, 0, 0], [0, 0, 255], [0, 0, 255], [255; 3]]);
    assert_eq!((server.hits("/a.svg"), server.hits("/unused.svg")), (1, 0));
}

#[test]
fn dual_href_image() {
    dual_href_icon("image");
}

#[test]
fn dual_href_use() {
    dual_href_icon("use");
}

#[test]
fn dual_href_tracks_local_changes() {
    let page = "<!doctype html><style>body{margin:0}</style><svg style='display:block' width='16' height='8'>
        <defs><rect id='b' width='8' height='8' fill='blue'/><rect id='g' width='8' height='8' fill='lime'/></defs>
        <rect width='8' height='8' fill='red'/><use x='8' xlink:href='#g'/></svg><script>0</script>";
    let server = Server::start(vec![route("/", "text/html", page)]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/"), |p| {
        let green = [0, 255, 0];
        let blue = [0, 0, 255];
        for (link, want) in [("#b", blue), ("#missing", [255; 3]), ("#g", green), ("#b", blue), ("", green)] {
            let change = if link.is_empty() {
                "removeAttribute('href')".to_owned()
            } else {
                format!("setAttribute('href','{link}')")
            };
            let before = p.s.generation();
            p.eval(&format!("document.querySelector('use').{change}; 0"));
            assert!(p.s.generation() > before, "no new frame for {change}");
            let pic = p.s.paint(|layout, fonts, images| {
                let list = layout.display_list(fonts, lean_paint::Rect::new(0.0, 0.0, 16.0, 8.0));
                lean_paint::render(&list, images, fonts, 16, 8, 1.0, lean_paint::Color::WHITE).unwrap()
            }).unwrap();
            assert_eq!([4, 12].map(|x| pixel(&pic, x, 4)), [[255, 0, 0], want], "{change}");
        }
    });
}

#[test]
fn svg_limit_keeps_siblings_around_large_images() {
    let icon = format!("<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>
        <rect width='10' height='10' fill='blue' data-label='{}'/></svg>", "x".repeat(20 * 1024));
    let image = "<image x='10' width='10' height='10' href='a.svg'/>";
    let page = format!("<!doctype html><style>body{{margin:0}}</style><svg width='40' height='10'>
        <rect width='10' height='10' fill='red'/>{}
        <image x='20' width='10' height='10' href='a.svg'/>
        <rect x='30' width='10' height='10' fill='lime'/></svg>", image.repeat(100));
    let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", icon)]);
    let pic = shot(&load(&server, "/"));
    assert_eq!([5, 15, 25, 35].map(|x| pixel(&pic, x, 5)),
        [[255, 0, 0], [0, 0, 255], [255; 3], [0, 255, 0]]);
    assert_eq!(server.hits("/a.svg"), 1);
}

#[test]
fn svg_limit_text_clip_falls_back_but_empty_clip_hides() {
    let page = "<!doctype html><style>body{margin:0}div{width:40px;height:40px;background:red}</style>
        <div id='box'></div><svg width='0' height='0'><defs>
        <clipPath id='letters'><text id='letter' y='34' font-size='40'>M</text></clipPath>
        <clipPath id='via'><use href='#letter'/></clipPath>
        <clipPath id='mixed'><circle r='2'/><text y='34'><tspan>M</tspan></text></clipPath>
        <clipPath id='empty'><text></text><text display='none'>M</text></clipPath>
        </defs></svg><script>0</script>";
    let server = Server::start(vec![route("/", "text/html", page)]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/"), |p| {
        for id in ["letters", "empty", "via", "mixed", "empty", "letters"] {
            p.eval(&format!("document.getElementById('box').style.clipPath='url(#{id})'; 0"));
            let pic = p.s.paint(|layout, fonts, images| {
                let list = layout.display_list(fonts, lean_paint::Rect::new(0.0, 0.0, 40.0, 40.0));
                lean_paint::render(&list, images, fonts, 40, 40, 1.0, lean_paint::Color::WHITE).unwrap()
            }).unwrap();
            let hit = p.eval("document.elementFromPoint(10,20).id === 'box'") == "true";
            let visible = id != "empty";
            assert_eq!((pixel(&pic, 10, 20), hit), (if visible { [255, 0, 0] } else { [255; 3] }, visible), "{id}");
        }
    });
}

#[test]
fn svg_external_use_over_budget_preserves_siblings() {
    let icon = format!("<svg width='10' height='10'>
        <rect width='10' height='10' fill='blue' data-label='{}'/></svg>", "x".repeat(1_153_434));
    let page = "<!doctype html><style>body{margin:0}</style><svg width='40' height='10'>
        <rect width='10' height='10' fill='red'/>
        <use href='a.svg' x='10'/><use href='b.svg' x='20'/>
        <rect x='30' width='10' height='10' fill='lime'/></svg>";
    let server = Server::start(vec![
        route("/", "text/html", page),
        route("/a.svg", "image/svg+xml", icon.clone()),
        route("/b.svg", "image/svg+xml", icon),
    ]);
    let pic = shot(&load(&server, "/"));
    let row = [5, 15, 25, 35].map(|x| pixel(&pic, x, 5));
    assert_eq!([row[0], row[3]], [[255, 0, 0], [0, 255, 0]]);
    assert!(matches!([row[1], row[2]], [[0, 0, 255], [255, 255, 255]] | [[255, 255, 255], [0, 0, 255]]));
}

#[test]
fn svg_external_use_preserves_the_last_fragment() {
    let mut icon = String::from("<svg width='10' height='10'>");
    let mut page = String::from("<!doctype html><style>body{margin:0}</style><svg width='30' height='10'>
        <use id='first' href='a.svg'/>");
    for i in 1..=200 {
        icon.push_str(&format!("<rect id='r{i}' width='10' height='10' fill='blue'/>"));
        let x = if i == 200 { 20 } else { 10 };
        page.push_str(&format!("<use href='a.svg#r{i}' x='{x}'/>"));
    }
    icon.push_str(&"<g>".repeat(121));
    icon.push_str(&"</g>".repeat(121));
    icon.push_str("</svg>");
    page.push_str("</svg><script>0</script>");
    let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", icon)]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/"), |p| {
        p.until("svg", |p| !p.s.is_fetching());
        for href in ["a.svg", "a.svg#r1", "a.svg", "a.svg#r200", "a.svg"] {
            p.eval(&format!("document.getElementById('first').setAttribute('href','{href}'); 0"));
            let pic = p.s.paint(|layout, fonts, images| {
                let list = layout.display_list(fonts, lean_paint::Rect::new(0.0, 0.0, 30.0, 10.0));
                lean_paint::render(&list, images, fonts, 30, 10, 1.0, lean_paint::Color::WHITE).unwrap()
            }).unwrap();
            let blue = [0, 0, 255];
            let first = if href.contains('#') { blue } else { [255; 3] };
            assert_eq!([5, 15, 25].map(|x| pixel(&pic, x, 5)), [first, blue, blue], "{href}");
        }
    });
}

#[test]
fn svg_external_use_too_deep_keeps_other_targets() {
    let deep = format!("<svg width='10' height='10'><rect id='ok' width='10' height='10' fill='blue'/>{}{}</svg>",
        "<g>".repeat(121), "</g>".repeat(121));
    let page = "<!doctype html><style>body{margin:0}</style><svg width='30' height='10'>
        <rect width='10' height='10' fill='red'/>
        <use href='a.svg#ok' x='10'/><use href='a.svg' x='20'/></svg><script>0</script>";
    let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", deep)]);
    let pic = shot(&load(&server, "/"));
    assert_eq!([5, 15, 25].map(|x| pixel(&pic, x, 5)), [[255, 0, 0], [0, 0, 255], [255; 3]]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/"), |p| {
        p.until("svg", |p| !p.s.is_fetching());
        for href in ["a.svg", "a.svg#ok", "a.svg", "a.svg#ok"] {
            p.eval(&format!("document.querySelector('use').setAttribute('href','{href}'); 0"));
            let pic = p.s.paint(|layout, fonts, images| {
                let list = layout.display_list(fonts, lean_paint::Rect::new(0.0, 0.0, 30.0, 10.0));
                lean_paint::render(&list, images, fonts, 30, 10, 1.0, lean_paint::Color::WHITE).unwrap()
            }).unwrap();
            let middle = if href.contains('#') { [0, 0, 255] } else { [255; 3] };
            assert_eq!([5, 15, 25].map(|x| pixel(&pic, x, 5)), [[255, 0, 0], middle, [255; 3]], "{href}");
        }
    });
}

#[test]
fn svg_external_clip_visible_span_under_hidden_text() {
    let page = "<!doctype html><style>body{margin:0}div{width:40px;height:40px;background:red;clip-path:url(#clip)}</style>
        <div id='box'></div><svg width='0' height='0'><defs>
        <clipPath id='clip'><text style='visibility:hidden'>X<tspan style='visibility:visible'>M</tspan></text></clipPath>
        </defs></svg><script>0</script>";
    let server = Server::start(vec![route("/", "text/html", page)]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/"), |p| {
        for (change, visible) in [
            ("0", true),
            ("document.querySelector('tspan').style.visibility='hidden'", false),
            ("document.querySelector('tspan').style.visibility='visible'", true),
            ("document.querySelector('text').style.display='none'", false),
            ("document.querySelector('text').style.display='inline'", true),
        ] {
            p.eval(&format!("{change}; 0"));
            let pic = p.s.paint(|layout, fonts, images| {
                let list = layout.display_list(fonts, lean_paint::Rect::new(0.0, 0.0, 40.0, 40.0));
                lean_paint::render(&list, images, fonts, 40, 40, 1.0, lean_paint::Color::WHITE).unwrap()
            }).unwrap();
            let hit = p.eval("document.elementFromPoint(10,20).id === 'box'") == "true";
            assert_eq!((pixel(&pic, 10, 20), hit), (if visible { [255, 0, 0] } else { [255; 3] }, visible), "{change}");
        }
    });
}

fn external_drawing(body: &str) -> [[u8; 3]; 3] {
    let page = "<!doctype html><style>body{margin:0}</style><svg width='30' height='10'>
        <rect width='10' height='10' fill='red'/>
        <use href='a.svg' x='10'/><use href='b.svg' x='20'/></svg>";
    let server = Server::start(vec![
        route("/", "text/html", page),
        route("/a.svg", "image/svg+xml", format!("<svg width='10' height='10'>{body}</svg>")),
        route("/b.svg", "image/svg+xml", "<svg width='10' height='10'><rect width='10' height='10' fill='lime'/></svg>"),
    ]);
    let pic = shot(&load(&server, "/"));
    [5, 15, 25].map(|x| pixel(&pic, x, 5))
}

#[test]
fn svg_isolation_rejected_arc_keeps_siblings() {
    let row = external_drawing("<rect width='10' height='10' fill='blue'/>
        <path fill='black' d='M0 0 A1e13 1e13 0 0 1 10 10 Z'/>");
    assert_eq!(row, [[255, 0, 0], [0, 0, 255], [0, 255, 0]]);
}

#[test]
fn svg_isolation_style_stays_in_source() {
    let row = external_drawing("<style>rect{display:none}circle{fill:blue}</style>
        <circle cx='5' cy='5' r='5'/><rect width='10' height='10' fill='black'/>");
    assert_eq!(row, [[255, 0, 0], [0, 0, 255], [0, 255, 0]]);
}

#[test]
fn svg_isolation_repeated_paths_consume_input_budget() {
    // Whitespace costs parsing work even though the path has just four points.
    let page = |copies| format!("<!doctype html><style>body{{margin:0}}div{{background:red;width:20px;height:20px;clip-path:url(#clip)}}</style>
        <div></div><svg width='0' height='0'><defs><path id='p' d='M0 0{}H5V5H0Z'/>
        <clipPath id='clip'>{}</clipPath></defs></svg>", " ".repeat(65536), "<use href='#p'/>".repeat(copies));
    let server = Server::start(vec![route("/", "text/html", page(1)), route("/many", "text/html", page(8))]);
    for (url, outside) in [("/", [255; 3]), ("/many", [255, 0, 0])] {
        let pic = shot(&load(&server, url));
        assert_eq!([2, 15].map(|x| pixel(&pic, x, 2)), [[255, 0, 0], outside], "{url}");
    }
}

#[test]
fn svg_id_changes_refresh_clip_paint_and_hits() {
    let page = "<!doctype html><style>body{margin:0}div{background:red;width:20px;height:20px;clip-path:url(#cut)}</style>
        <div id='box'></div><svg width='0' height='0'><defs><clipPath id='cut'></clipPath></defs></svg>
        <script>const clip = document.getElementById('cut')</script>";
    check_clip_changes(page, &[
        ("0", false),
        ("clip.id='other'", true),
        ("clip.id='cut'", false),
        ("clip.removeAttribute('id')", true),
        ("clip.setAttribute('id','cut')", false),
    ]);
}

#[test]
fn svg_rejection_distinguishes_empty_and_oversized_circles() {
    let page = "<!doctype html><style>body{margin:0}div{background:red;width:20px;height:20px;clip-path:url(#cut)}</style>
        <div id='box'></div><svg width='0' height='0'><defs><clipPath id='cut'>
        <circle id='arc' r='10000000000000'/></clipPath></defs></svg>
        <script>const arc = document.getElementById('arc')</script>";
    check_clip_changes(page, &[
        ("0", true),
        ("arc.setAttribute('r','0')", false),
        ("arc.setAttribute('r','20')", true),
        ("arc.setAttribute('r','1')", false),
        ("arc.setAttribute('r','1e13')", true),
        ("arc.removeAttribute('r')", false),
    ]);
}

#[test]
fn svg_rejection_discards_partial_unions() {
    let rect = "<rect width='5' height='5'/>";
    let defs = "<circle id='large' r='1e13'/>";
    check_clip_budget(defs, &format!("{rect}<use href='#large'/>"), [true, true]);
    // A syntax error, unlike a rejected arc, preserves the valid prefix.
    check_clip_budget("", "<path d='M0 0h5v5h-5Z A1 1'/>", [true, false]);
    for (radius, visible) in [("1e12", false), ("1000000000001", true)] {
        let arc = format!("<path d='M0 0 A{radius} {radius} 0 0 1 1 0Z'/>");
        check_clip_budget("", &format!("{arc}{rect}"), [true, visible]);
    }
}

fn check_clip_changes(page: &str, changes: &[(&str, bool)]) {
    let server = Server::start(vec![route("/", "text/html", page)]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/"), |p| {
        for &(change, visible) in changes {
            p.eval(change);
            let pic = p.s.paint(|layout, fonts, images| {
                let list = layout.display_list(fonts, lean_paint::Rect::new(0.0, 0.0, 20.0, 20.0));
                lean_paint::render(&list, images, fonts, 20, 20, 1.0, lean_paint::Color::WHITE).unwrap()
            }).unwrap();
            let hit = p.eval("document.elementFromPoint(10,10).id === 'box'") == "true";
            assert_eq!((pixel(&pic, 10, 10), hit), (if visible { [255, 0, 0] } else { [255; 3] }, visible), "{change}");
        }
    });
}

#[test]
fn svg_id_repeated_target_transforms_consume_input_budget() {
    // Six instances fit the 100k budget. The seventh must drop the whole clip.
    let page = |copies| format!("<!doctype html><style>body{{margin:0}}div{{background:red;width:20px;height:20px;clip-path:url(#clip)}}</style>
        <div></div><svg width='0' height='0'><defs><rect id='r' width='5' height='5' transform='translate({}5)'/>
        <clipPath id='clip'>{}</clipPath></defs></svg>", " ".repeat(65536), "<use href='#r'/>".repeat(copies));
    let server = Server::start(vec![route("/", "text/html", page(6)), route("/over", "text/html", page(7))]);
    for (url, outside) in [("/", [255; 3]), ("/over", [255, 0, 0])] {
        let pic = shot(&load(&server, url));
        assert_eq!([2, 7, 15].map(|x| pixel(&pic, x, 2)), [outside, [255, 0, 0], outside], "{url}");
    }
}

fn check_clip_budget(defs: &str, content: &str, expected: [bool; 2]) {
    let page = format!("<!doctype html><style>body{{margin:0}}div{{background:red;width:20px;height:20px;clip-path:url(#clip)}}</style>
        <div id='box'></div><svg width='0' height='0'><defs>{defs}<clipPath id='clip'>{content}</clipPath></defs></svg><script>0</script>");
    let server = Server::start(vec![route("/", "text/html", page)]);
    let client = Arc::new(Client::new(Default::default()));
    open(&client, server.url("/"), |p| {
        let pic = p.s.paint(|layout, fonts, images| {
            let list = layout.display_list(fonts, lean_paint::Rect::new(0.0, 0.0, 20.0, 20.0));
            lean_paint::render(&list, images, fonts, 20, 20, 1.0, lean_paint::Color::WHITE).unwrap()
        }).unwrap();
        let actual = [2, 15].map(|x| {
            let hit = p.eval(&format!("document.elementFromPoint({x},2).id === 'box'")) == "true";
            (pixel(&pic, x, 2), hit)
        });
        assert_eq!(actual, expected.map(|on| (if on { [255, 0, 0] } else { [255; 3] }, on)));
    });
}

#[test]
fn svg_cost_repeated_line_lengths() {
    let line = format!("<line id='l' x1='{}1' x2='10' y2='10'/>", " ".repeat(65536));
    for copies in [6, 7] {
        let clip = format!("<rect width='5' height='5'/>{}", "<use href='#l'/>".repeat(copies));
        check_clip_budget(&line, &clip, [true, copies == 7]);
    }
}

#[test]
fn svg_cost_empty_parts_and_exhaustion() {
    let empty = "<rect width='0' height='5'/>";
    let final_rect = "<rect width='5' height='5'/>";
    check_clip_budget("", &empty.repeat(20_000), [false, false]);
    check_clip_budget("", &(empty.repeat(19_999) + final_rect), [true, false]);
    check_clip_budget("", &(empty.repeat(20_000) + final_rect), [true, true]);
    let full = "<rect width='20' height='20'/>";
    check_clip_budget("", &(empty.repeat(20_000) + full), [true, true]);
    // Do not keep an earlier, partial union either.
    check_clip_budget("", &format!("{final_rect}{}{full}", empty.repeat(19_999)), [true, true]);
}

#[test]
fn svg_cost_direct_and_use_inputs() {
    let spaces = " ".repeat(65536);
    let rect = "<rect id='r' width='5' height='5'/>";
    for shape in [
        format!("<rect width='5' height='5' rx='{spaces}0'/>"),
        format!("<use xlink:href='#r' x='{spaces}0'/>"),
        format!("<use href='{spaces}#r'/>"),
    ] {
        check_clip_budget(rect, &shape.repeat(6), [true, false]);
        check_clip_budget(rect, &shape.repeat(7), [true, true]);
    }
}

#[test]
fn svg_cost_inherited_clip_rule() {
    let defs = format!("<g clip-rule='{}evenodd'><rect id='r' width='5' height='5'/></g>", " ".repeat(65536));
    let instance = "<use href='#r'/>";
    check_clip_budget(&defs, &instance.repeat(6), [true, false]);
    check_clip_budget(&defs, &instance.repeat(7), [true, true]);
}

#[test]
fn svg_dimensions_overflow_drops_the_whole_clip() {
    let page = "<!doctype html><style>body{margin:0}div{background:red;width:20px;height:20px;clip-path:url(#cut)}</style>
        <div id='box'></div><svg width='0' height='0'><defs><clipPath id='cut'>
        <circle id='arc' r='2e38'/></clipPath></defs></svg>
        <script>const arc = document.getElementById('arc')</script>";
    check_clip_changes(page, &[
        ("0", true),
        ("arc.setAttribute('r','0')", false),
        ("arc.setAttribute('r','1.7e38')", true),
        ("arc.setAttribute('r','1')", false),
        ("arc.setAttribute('r','1.71e38')", true),
        ("arc.removeAttribute('r')", false),
    ]);
}

#[test]
fn svg_dimensions_overflow_in_a_union() {
    let rect = "<rect width='5' height='5'/>";
    let circle = "<circle id='large' r='2e38'/>";
    check_clip_budget(circle, &format!("{rect}<use href='#large'/>"), [true, true]);
    check_clip_budget("", &format!("{rect}{circle}"), [true, true]);
    check_clip_budget("", &format!("<ellipse rx='1' ry='2e38'/>{rect}"), [true, true]);
    check_clip_budget("", &format!("<ellipse rx='2e38' ry='0'/>{rect}"), [true, false]);
    check_clip_budget("", &format!("<polygon/>{rect}"), [true, false]);
    check_clip_budget("", &format!("<circle cx='-3e38' r='1e38'/>{rect}"), [true, true]);
}

#[test]
fn svg_dimensions_mask_respects_embedded_image_policy() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut white = Pixmap::new(10, 20).unwrap();
    white.data_mut().fill(255);
    let data = STANDARD.encode(encode_png(&white));
    let page = format!("<!doctype html><style>body{{margin:0}}div{{background:red;width:20px;height:20px;mask:url(#m)}}</style>
        <div></div><svg width='0' height='0'><defs><mask id='m'>
        <rect width='10' height='20' fill='white'/>
        <image id='pic' x='10' width='10' height='20' href='data:image/png;base64,{data}'/>
        </mask></defs></svg><script>const image = document.getElementById('pic'), src = image.getAttribute('href')</script>");
    let server = Server::start(vec![
        route("/", "text/html", page.clone()),
        route("/blocked", "text/html", page).header("Content-Security-Policy: img-src 'none'"),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    for url in ["/blocked", "/"] {
        open(&client, server.url(url), |p| {
            for present in [true, false, true, false, true] {
                p.eval(if present { "image.setAttribute('href',src)" } else { "image.removeAttribute('href')" });
                let pic = p.s.paint(|layout, fonts, images| {
                    let list = layout.display_list(fonts, lean_paint::Rect::new(0.0, 0.0, 20.0, 20.0));
                    lean_paint::render(&list, images, fonts, 20, 20, 1.0, lean_paint::Color::WHITE).unwrap()
                }).unwrap();
                let red = [255, 0, 0];
                let right = if present && url == "/" { red } else { [255; 3] };
                assert_eq!([5, 15].map(|x| pixel(&pic, x, 10)), [red, right], "{url} {present}");
            }
        });
    }
}

#[test]
fn svg_fragment_survives_image_byte_pressure_in_either_order() {
    // Reuse a small image until the remaining space is less than one
    // image (and hence less than the blue fragment).
    let image = format!("<svg width='10' height='10'>
        <rect width='10' height='10' fill='red' data-label='{}'/></svg>", "x".repeat(20 * 1024));
    let part = format!("<svg><rect id='r' width='10' height='10' fill='blue'
        data-label='{}'/></svg>", "y".repeat(32 * 1024));
    let pictures = "<image width='10' height='10' href='a.svg'/>".repeat(80);
    let fragment = "<use x='10' href='b.svg#r'/>";
    let page = format!("<!doctype html><style>body{{margin:0}}svg{{display:block}}</style>
        <svg width='20' height='10'>{pictures}{fragment}</svg>
        <svg width='20' height='10'>{fragment}{pictures}</svg>");
    let server = Server::start(vec![
        route("/", "text/html", page),
        route("/a.svg", "image/svg+xml", image),
        route("/b.svg", "image/svg+xml", part),
    ]);
    let pic = shot(&load(&server, "/"));
    let rows = [5, 15].map(|y| [5, 15].map(|x| pixel(&pic, x, y)));
    assert_eq!(rows, [[[255, 0, 0], [0, 0, 255]]; 2]);
}

fn check_svg_external_group(group_first: bool) {
    let mut icon = String::from("<svg width='10' height='10'><g id='all'>");
    let mut children = String::new();
    for i in 1..=200 {
        icon.push_str(&format!("<rect id='r{i}' width='10' height='10' fill='blue'/>"));
        let x = if i == 200 { 10 } else { 0 };
        children.push_str(&format!("<use href='a.svg#r{i}' x='{x}'/>"));
    }
    icon.push_str("</g></svg>");
    let group = "<use href='a.svg#all' x='20'/>";
    let (first, last) = if group_first { (group, children.as_str()) } else { (children.as_str(), group) };
    let page = format!("<!doctype html><style>body{{margin:0}}</style><svg width='30' height='10'>{first}{last}</svg>");
    let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", icon)]);
    let pic = shot(&load(&server, "/"));
    assert_eq!([5, 15, 25].map(|x| pixel(&pic, x, 5)), [[0, 0, 255]; 3]);
}

#[test]
fn svg_external_group_before_children() {
    check_svg_external_group(true);
}

#[test]
fn svg_external_group_after_children() {
    check_svg_external_group(false);
}

fn check_svg_group_alias(first: bool, aliases: &str) {
    let mut icon = String::from("<svg width='10' height='10'><g id='all'>");
    let mut children = String::new();
    for i in 1..=200 {
        icon.push_str(&format!("<rect id='r{i}' width='10' height='10' fill='blue'/>"));
        let x = if i == 200 { 10 } else { 0 };
        children.push_str(&format!("<use href='a.svg#r{i}' x='{x}'/>"));
    }
    icon.push_str(&format!("</g>{aliases}</svg>"));
    let alias = "<use href='a.svg#alias' x='20'/>";
    let (a, b) = if first { (alias, children.as_str()) } else { (children.as_str(), alias) };
    let page = format!("<!doctype html><style>body{{margin:0}}</style><svg width='30' height='10'>{a}{b}</svg>");
    let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", icon)]);
    let pic = shot(&load(&server, "/"));
    assert_eq!([5, 15, 25].map(|x| pixel(&pic, x, 5)), [[0, 0, 255]; 3]);
}

#[test]
fn svg_group_alias_after_children() {
    check_svg_group_alias(false, "<g id='alias'><use href='#all'/></g>");
}

#[test]
fn svg_group_alias_before_children() {
    check_svg_group_alias(true, "<g id='alias'><use href='#all'/></g>");
}

#[test]
fn svg_group_alias_nested() {
    let aliases = "<g id='alias'><g><use href='#middle'/></g></g>
        <g id='middle'><use xlink:href='#all'/></g>";
    for first in [false, true] {
        check_svg_group_alias(first, aliases);
    }
}

#[test]
fn svg_group_alias_inside_an_import() {
    let mut icon = String::from("<svg><g id='all'>");
    let mut uses = String::from("<g id='alias'><use href='#all'/>");
    for i in 1..=200 {
        icon.push_str(&format!("<rect id='r{i}' width='10' height='10' fill='blue'/>"));
        uses.push_str(&format!("<use href='#r{i}'/>"));
    }
    icon.push_str(&format!("</g>{uses}</g></svg>"));
    let page = "<!doctype html><style>body{margin:0}</style><svg width='10' height='10'>
        <use href='a.svg#alias'/></svg>";
    let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", icon)]);
    assert_eq!(pixel(&shot(&load(&server, "/")), 5, 5), [0, 0, 255]);
}

fn repeated_svg_pixels(repeat_after_all: bool) -> [[u8; 3]; 4] {
    let mut icon = String::from("<svg><rect id='a' width='10' height='10' fill='red'/>");
    let mut uses = String::from("<use href='a.svg#a'/><use href='a.svg#b0' x='10'/>");
    let repeat = "<use href='a.svg#a' x='20'/>";
    if !repeat_after_all {
        uses.push_str(repeat);
    }
    for i in 0..200 {
        icon.push_str(&format!("<rect id='b{i}' width='10' height='10' fill='blue'/>"));
        if i > 0 {
            uses.push_str(&format!("<use href='a.svg#b{i}' x='30'/>"));
        }
    }
    if repeat_after_all {
        uses.push_str(repeat);
    }
    icon.push_str("</svg>");
    let page = format!("<!doctype html><style>body{{margin:0}}</style><svg width='40' height='10'>{uses}</svg>");
    let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", icon)]);
    let pic = shot(&load(&server, "/"));
    [5, 15, 25, 35].map(|x| pixel(&pic, x, 5))
}

#[test]
fn svg_repeated_fragment_last() {
    assert_eq!(repeated_svg_pixels(true), [[255, 0, 0], [255; 3], [255, 0, 0], [0, 0, 255]]);
}

#[test]
fn svg_repeated_fragment_one_slot_left() {
    assert_eq!(repeated_svg_pixels(false), [[255, 0, 0], [255; 3], [255, 0, 0], [0, 0, 255]]);
}

fn check_svg_alias_priority(count: usize) {
    let mut icon = String::from("<svg><rect id='a' width='10' height='10' fill='red'/>
        <g id='alias'><use href='#a'/></g>");
    let mut uses = String::from("<use href='a.svg#alias' x='10'/>");
    for i in 0..count {
        icon.push_str(&format!("<rect id='b{i}' width='10' height='10' fill='blue'/>"));
        uses.push_str(&format!("<use href='a.svg#b{i}'/>"));
    }
    icon.push_str("</svg>");
    let page = format!("<!doctype html><style>body{{margin:0}}</style><svg width='30' height='10'>
        {uses}<use href='a.svg#a' x='20'/></svg>");
    let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", icon)]);
    let pic = shot(&load(&server, "/"));
    assert_eq!([5, 15, 25].map(|x| pixel(&pic, x, 5)), [[0, 0, 255], [255; 3], [255, 0, 0]]);
}

#[test]
fn svg_alias_priority_full() {
    check_svg_alias_priority(200);
}

#[test]
fn svg_alias_priority_one_slot_left() {
    check_svg_alias_priority(199);
}

fn check_svg_direct_child(before: bool, group: &str, end: &str, count: usize) {
    let mut icon = format!("<svg>{group}<rect id='p' width='10' height='10' fill='blue'/>{end}</g>
        <rect id='q' width='10' height='10' fill='red'/>");
    let parent = "<use href='a.svg#g'/>";
    let child = "<use href='a.svg#p' x='10'/>";
    let mut uses = if before { format!("{parent}{child}") } else { format!("{child}{parent}") };
    for i in 0..count {
        icon.push_str(&format!("<rect id='r{i}' width='10' height='10' fill='red'/>"));
        uses.push_str(&format!("<use href='a.svg#r{i}' x='20'/>"));
    }
    icon.push_str("</svg>");
    let page = format!("<!doctype html><style>body{{margin:0}}</style><svg width='30' height='10'>{uses}</svg>");
    let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", icon)]);
    let pic = shot(&load(&server, "/"));
    let last = if count == 0 { [255; 3] } else { [255, 0, 0] };
    assert_eq!([5, 15, 25].map(|x| pixel(&pic, x, 5)), [[255; 3], [0, 0, 255], last]);
}

#[test]
fn svg_direct_child_hidden_parent_first() {
    check_svg_direct_child(true, "<g id='g' style='display:none'>", "", 0);
}

#[test]
fn svg_direct_child_hidden_parent_last() {
    check_svg_direct_child(false, "<g id='g' style='display:none'>", "", 0);
}

#[test]
fn svg_direct_child_last_slot() {
    check_svg_direct_child(true, "<g id='g'><use href='#q'/>", "", 199);
}

#[test]
fn svg_direct_child_omitted_ancestor() {
    check_svg_direct_child(true, "<g id='g'><metadata>", "</metadata>", 0);
}

fn check_svg_independent_slot(extra: &str) {
    let mut icon = format!("<svg><g id='g'><rect id='p' width='10' height='10' fill='blue'/>
        <use href='#q'/>{extra}</g><rect id='b' width='10' height='10' fill='red'/>
        <rect id='q' width='1' height='1'/><rect id='s' width='1' height='1'/>");
    let mut uses = String::from("<use href='a.svg#g'/><use href='a.svg#b' x='10'/><use href='a.svg#p' x='20'/>");
    for i in 0..198 {
        icon.push_str(&format!("<rect id='r{i}' width='1' height='1'/>"));
        uses.push_str(&format!("<use href='a.svg#r{i}'/>"));
    }
    icon.push_str("</svg>");
    let page = format!("<!doctype html><style>body{{margin:0}}</style><svg width='30' height='10'>{uses}</svg>");
    let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", icon)]);
    let pic = shot(&load(&server, "/"));
    assert_eq!([15, 25, 5].map(|x| pixel(&pic, x, 5)), [[255, 0, 0], [0, 0, 255], [255; 3]]);
}

#[test]
fn svg_independent_slot_before_expensive_group() {
    check_svg_independent_slot("");
}

#[test]
fn svg_independent_slot_before_failed_group() {
    check_svg_independent_slot("<use href='#s'/>");
}

#[test]
fn svg_group_preserves_partial_dependency_pixels() {
    let mut icon = String::from("<svg><g id='g'><rect id='p' width='10' height='10' fill='blue'/>
        <use href='#q'/></g><g id='b'><rect width='10' height='10' fill='red'/>
        <use href='#s' x='10'/></g><rect id='q' width='1' height='1'/>
        <rect id='s' width='10' height='10' fill='lime'/>");
    let mut uses = String::from("<use href='a.svg#g'/><use href='a.svg#b' x='10'/><use href='a.svg#p' x='30'/>");
    for i in 0..197 {
        icon.push_str(&format!("<rect id='r{i}' width='1' height='1'/>"));
        uses.push_str(&format!("<use href='a.svg#r{i}'/>"));
    }
    icon.push_str("</svg>");
    let page = format!("<!doctype html><style>body{{margin:0}}</style><svg width='40' height='10'>{uses}</svg>");
    let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", icon)]);
    let pic = shot(&load(&server, "/"));
    assert_eq!([15, 25, 35, 5].map(|x| pixel(&pic, x, 5)), [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255; 3]]);
}

fn check_svg_partial_group(parent_first: bool, group: &str) {
    let mut icon = format!("<svg>{group}<rect id='p' width='10' height='10' fill='blue'/></g>
        <rect id='q' width='10' height='10' fill='red'/>");
    let parent = "<use href='a.svg#g'/>";
    let child = "<use href='a.svg#p' x='10'/>";
    let mut uses = if parent_first { format!("{parent}{child}") } else { format!("{child}{parent}") };
    for i in 0..199 {
        icon.push_str(&format!("<rect id='r{i}' width='10' height='10' fill='red'/>"));
        uses.push_str(&format!("<use href='a.svg#r{i}' x='20'/>"));
    }
    icon.push_str("</svg>");
    let page = format!("<!doctype html><style>body{{margin:0}}</style><svg width='30' height='10'>{uses}</svg>");
    let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", icon)]);
    let pic = shot(&load(&server, "/"));
    let first = if parent_first { [255; 3] } else { [0, 0, 255] };
    assert_eq!([5, 15, 25].map(|x| pixel(&pic, x, 5)), [first, [0, 0, 255], [255, 0, 0]]);
}

#[test]
fn svg_partial_group_parent_last() {
    check_svg_partial_group(false, "<g id='g'><use href='#q'/>");
}

#[test]
fn svg_partial_group_parent_first() {
    check_svg_partial_group(true, "<g id='g'><use href='#q'/>");
}

#[test]
fn svg_partial_group_data_parent_last() {
    check_svg_partial_group(false, "<g id='g' data-ref='url(#q)'>");
}

#[test]
fn svg_partial_group_data_parent_first() {
    check_svg_partial_group(true, "<g id='g' data-ref='url(#q)'>");
}

#[test]
fn svg_partial_group_reuses_an_import_in_either_order() {
    for refs in ["<use href='#b'/><use href='#q'/>", "<use href='#q'/><use href='#b'/>"] {
        let mut icon = format!("<svg><g id='g'>{refs}</g>
            <rect id='b' width='10' height='10' fill='blue'/>
            <rect id='q' width='10' height='10' fill='red'/>");
        let mut uses = String::from("<use href='a.svg#g'/><use href='a.svg#b' x='10'/>");
        for i in 0..198 {
            icon.push_str(&format!("<rect id='r{i}' width='1' height='1'/>"));
            uses.push_str(&format!("<use href='a.svg#r{i}'/>"));
        }
        icon.push_str("</svg>");
        let page = format!("<!doctype html><style>body{{margin:0}}</style><svg width='20' height='10'>{uses}</svg>");
        let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", icon)]);
        let pic = shot(&load(&server, "/"));
        assert_eq!([5, 15].map(|x| pixel(&pic, x, 5)), [[0, 0, 255]; 2], "{refs}");
    }
}

fn check_svg_host_name(fragment: bool, occupied: bool) {
    let (name, link) = if fragment { ("leanium0-p", "a.svg#p") } else { ("leanium0", "a.svg") };
    let local = if occupied {
        format!("<defs><rect id='{name}' width='8' height='8' fill='red'/></defs>")
    } else {
        String::new()
    };
    let page = format!("<!doctype html><style>body{{margin:0}}</style><svg width='40' height='10'>
        {local}<use href='#{name}'/><use href='{link}' x='20'/></svg>");
    let icon = "<svg width='8' height='8'><rect id='p' width='8' height='8' fill='blue'/></svg>";
    let server = Server::start(vec![route("/", "text/html", page), route("/a.svg", "image/svg+xml", icon)]);
    let pic = shot(&load(&server, "/"));
    let expected = if occupied { [255, 0, 0] } else { [255; 3] };
    assert_eq!([4, 24].map(|x| pixel(&pic, x, 4)), [expected, [0, 0, 255]]);
}

#[test]
fn svg_host_name_missing_whole() {
    check_svg_host_name(false, false);
}

#[test]
fn svg_host_name_occupied_whole() {
    check_svg_host_name(false, true);
}

#[test]
fn svg_host_name_missing_fragment() {
    check_svg_host_name(true, false);
}

#[test]
fn svg_host_name_occupied_fragment() {
    check_svg_host_name(true, true);
}
