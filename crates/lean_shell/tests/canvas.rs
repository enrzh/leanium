//! What scripts draw on a `<canvas>`, in captures and in live pages. Pages come
//! from a local HTTP server on 127.0.0.1; another port is another origin.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_paint::{encode_png, Color, FontContext, Pixmap, Rect};
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions, Update};
use lean_shell::{capture, default_renderer, style, CaptureOptions, LoadOptions, LoadedPage, PageLoader, Viewport};

/// Path, headers, body.
type Route = (&'static str, &'static str, Vec<u8>);
type Hits = Arc<Mutex<HashMap<String, usize>>>;

const PNG: &str = "Content-Type: image/png";
const OPEN: &str = "Content-Type: image/png\r\nAccess-Control-Allow-Origin: *";

fn serve(routes: Vec<Route>) -> (String, Hits) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let hits = Hits::default();
    let counter = hits.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            let head = String::from_utf8_lossy(&buf).into_owned();
            let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
            *counter.lock().unwrap().entry(path.clone()).or_default() += 1;
            let (status, headers, body) = match routes.iter().find(|r| r.0 == path) {
                Some(r) => ("200 OK", r.1, &r.2[..]),
                None => ("404 Not Found", "Content-Type: text/plain", &b"no"[..]),
            };
            let _ = write!(stream, "HTTP/1.1 {status}\r\n{headers}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(body);
        }
    });
    (origin, hits)
}

/// A picture of one color.
fn png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut p = Pixmap::new(w, h).unwrap();
    for c in p.data_mut().chunks_exact_mut(4) {
        c.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    encode_png(&p)
}

fn options() -> LoadOptions {
    LoadOptions { viewport: Viewport { width: 400.0, height: 300.0, device_pixel_ratio: 1.0 }, ..LoadOptions::default() }
}

const HEAD: &str = "<!doctype html><style>body{margin:0}canvas{display:block}</style>";

struct Shot {
    page: LoadedPage,
    pixels: Pixmap,
    hits: Hits,
}

impl Shot {
    fn at(&self, x: u32, y: u32) -> (u8, u8, u8) {
        let p = self.pixels.pixel(x, y).unwrap();
        (p.red(), p.green(), p.blue())
    }
    fn text(&self) -> String {
        let doc = &self.page.document;
        let p = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("p")).unwrap();
        doc.text_content(p)
    }
    fn hits(&self, path: &str) -> usize {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }
}

fn shot(html: &str, mut routes: Vec<Route>) -> Shot {
    routes.push(("/", "Content-Type: text/html; charset=utf-8", format!("{HEAD}{html}").into_bytes()));
    let (origin, hits) = serve(routes);
    let page = PageLoader::new().load(&format!("{origin}/"), &options()).unwrap();
    let mut fonts = FontContext::new();
    let mut styles = style(&page, options().viewport);
    let opts = CaptureOptions { viewport: options().viewport, full_page: false, background: Color::WHITE };
    let c = capture(&page, &mut styles, default_renderer(), &mut fonts, &opts).unwrap();
    Shot { pixels: Pixmap::decode_png(&c.png).unwrap(), page, hits }
}

#[test]
fn shapes_gradients_and_text_are_in_the_picture() {
    let s = shot(
        "<canvas id=c width=200 height=100></canvas><canvas id=d width=100 height=50 style='width:200px;height:100px'></canvas>\
         <script>
         const g = c.getContext('2d');
         g.fillStyle = 'red'; g.fillRect(0, 0, 50, 50);
         g.beginPath(); g.arc(75, 25, 20, 0, 7); g.fillStyle = '#00f'; g.fill();
         const l = g.createLinearGradient(100, 0, 200, 0); l.addColorStop(0, 'black'); l.addColorStop(1, 'white');
         g.fillStyle = l; g.fillRect(100, 0, 100, 50);
         g.fillStyle = 'black'; g.font = '40px sans-serif'; g.textBaseline = 'top'; g.fillText('HHHH', 0, 55);
         const h = d.getContext('2d'); h.filter = 'invert(1)'; h.fillStyle = 'white'; h.fillRect(0, 0, 50, 50);
         h.filter = 'none'; h.drawImage(c, 0, 0, 50, 50, 50, 0, 50, 50);
         </script>",
        vec![],
    );
    assert_eq!(s.at(10, 10), (255, 0, 0));
    assert_eq!((s.at(75, 25), s.at(52, 2)), ((0, 0, 255), (255, 255, 255)));
    let (dark, light) = (s.at(110, 25).0, s.at(190, 25).0);
    assert!(dark < 40 && light > 215, "{dark} {light}");
    let ink = (0..100).filter(|x| s.at(*x, 75).0 < 80).count();
    assert!((10..80).contains(&ink), "{ink} dark pixels of text");
    // Scaled to twice its size, with a filter and a copy of the other.
    assert_eq!((s.at(40, 150), s.at(150, 150)), ((0, 0, 0), (255, 0, 0)));
}

#[test]
fn animations_and_sizes() {
    let s = shot(
        "<canvas id=c width=10 height=10></canvas><p></p><script>
         const g = c.getContext('2d'); let n = 0;
         const step = () => { if (++n === 5) c.width = c.height = 120; g.fillStyle = n < 10 ? 'red' : 'lime';
           g.fillRect(0, 0, 120, 120); if (n < 10) requestAnimationFrame(step); else document.querySelector('p').textContent = c.getBoundingClientRect().width; };
         requestAnimationFrame(step);
         </script>",
        vec![],
    );
    assert_eq!((s.at(110, 110), s.text().as_str()), ((0, 255, 0), "120"));
}

#[test]
fn pictures_of_every_kind_can_be_drawn() {
    let s = shot(
        "<img src=/m.png hidden><canvas id=c width=200 height=100></canvas><p></p><script>
         const g = c.getContext('2d'), note = (t) => { document.querySelector('p').textContent += t + ';' };
         const a = new Image(); a.onload = () => { note('a' + a.naturalWidth + a.complete); g.drawImage(a, 0, 0) };
         a.src = '/a.png'; note(a.complete);
         const b = new Image(); b.src = '/none.png'; b.onerror = () => note('error');
         b.decode().catch((e) => note(e.name));
         onload = () => { g.drawImage(document.querySelector('img'), 50, 0);
           g.fillStyle = g.createPattern(a, 'repeat'); g.fillRect(100, 0, 100, 100);
           const u = c.toDataURL(); note(u.slice(0, 22)); note(g.getImageData(1, 1, 1, 1).data.join());
           const i = new Image(); i.onload = () => { g.drawImage(i, 0, 50, 100, 50); note('round') }; i.src = u; };
         </script>",
        vec![("/a.png", PNG, png(20, 20, [0, 200, 0])), ("/m.png", PNG, png(30, 30, [0, 0, 200]))],
    );
    let text = s.text();
    for part in ["false;", "a20true;", "error;", "EncodingError;", "data:image/png;base64,;", "0,200,0,255;", "round;"] {
        assert!(text.contains(part), "{part} in {text}");
    }
    assert_eq!((s.at(10, 10), s.at(60, 10), s.at(150, 90)), ((0, 200, 0), (0, 0, 200), (0, 200, 0)));
    // The copy of the canvas, at half its size.
    assert_eq!((s.at(2, 52), s.at(30, 55)), ((0, 200, 0), (0, 0, 200)));
    // The one in the markup was sent for before there was a canvas, and this
    // server does not let anybody keep it.
    assert!(s.hits("/a.png") == 1 && s.hits("/m.png") <= 2);
}

#[test]
fn pages_without_a_canvas_load_pictures_too() {
    let s = shot(
        "<p></p><script>const i = new Image(); i.onload = () => document.querySelector('p').textContent = 'loaded'; i.src = '/a.png';</script>",
        vec![("/a.png", PNG, png(2, 2, [0, 0, 0]))],
    );
    assert_eq!((s.text().as_str(), s.hits("/a.png")), ("loaded", 1));
}

#[test]
fn a_picture_that_was_loaded_before_the_canvas_is_drawn() {
    let s = shot(
        "<p></p><script>const i = new Image(); i.onload = () => { const c = document.createElement('canvas');
         document.body.prepend(c); c.getContext('2d').drawImage(i, 0, 0, 50, 50) }; i.src = '/a.png';</script>",
        vec![("/a.png", PNG, png(2, 2, [1, 2, 3]))],
    );
    assert_eq!((s.at(20, 20), s.hits("/a.png")), ((1, 2, 3), 1));
}

/// A picture of another origin can be shown but not read, unless it came with
/// CORS.
#[test]
fn pictures_of_others_taint() {
    let (other, _) = serve(vec![("/x.png", OPEN, png(20, 20, [200, 0, 0]))]);
    let page = |attribute: &str| {
        shot(
            &format!(
                "<canvas id=c width=50 height=50></canvas><p></p><script>
                 const g = c.getContext('2d'), out = [], p = document.querySelector('p');
                 const i = new Image(); {attribute}
                 i.onload = () => {{ g.drawImage(i, 0, 0);
                   for (const f of [() => c.toDataURL(), () => g.getImageData(0, 0, 1, 1), () => c.toBlob(() => 0)])
                     try {{ f(); out.push('read') }} catch (e) {{ out.push(e.name) }}
                   const d = document.createElement('canvas'), h = d.getContext('2d'); h.drawImage(c, 0, 0);
                   try {{ d.toDataURL(); out.push('read') }} catch (e) {{ out.push(e.name) }}
                   p.textContent = out.join(); }};
                 i.src = '{other}/x.png';</script>"
            ),
            vec![],
        )
    };
    let closed = page("");
    assert_eq!(closed.text(), "SecurityError,SecurityError,SecurityError,SecurityError");
    assert_eq!(closed.at(10, 10), (200, 0, 0), "it is still shown");
    assert_eq!(page("i.crossOrigin = 'anonymous';").text(), "read,read,read,read");
}

/// `document.fonts` says at once that all is here, so what draws waits.
#[test]
fn text_waits_for_its_web_font() {
    let Ok(impact) = std::fs::read("/System/Library/Fonts/Supplemental/Impact.ttf") else { return };
    let draw = "const g = c.getContext('2d'); g.fillStyle = 'black';
        const width = (f) => { g.font = f; return Math.round(g.measureText('mmmm').width); };
        const p = document.querySelector('p');
        document.fonts.load('40px Web').then(() => {
          p.textContent = [width('40px Web'), width('40px Impact'), width('40px Lost') === width('40px serif')];
          g.font = '40px \"Web\", serif'; g.fillText('mmmm', 0, 40);
        });";
    let page = |style: &str| {
        shot(
            &format!("{style}<p style='font-family:Web'>x</p><canvas id=c width=200 height=60></canvas><script>{draw}</script>"),
            vec![
                ("/web.ttf", "Content-Type: font/ttf", impact.clone()),
                ("/other.ttf", "Content-Type: font/ttf", impact.clone()),
            ],
        )
    };
    let s = page("<style>@font-face{font-family:Web;src:url(gone.ttf),url(web.ttf)}@font-face{font-family:Lost;src:url(gone.ttf)}@font-face{font-family:Other;src:url(other.ttf)}</style>");
    let text = s.text();
    let parts: Vec<&str> = text.split(',').collect();
    assert!(parts[0] == parts[1] && parts[2] == "true", "{text}");
    // Once for the canvas and the paragraph, and not what nobody uses.
    assert_eq!((s.hits("/web.ttf"), s.hits("/other.ttf")), (1, 0));
}

#[test]
fn a_live_canvas_reports_what_changed() {
    let html = format!(
        "{HEAD}<canvas id=c width=100 height=100></canvas><script>const g = c.getContext('2d');
         g.fillStyle = 'red'; g.fillRect(0, 0, 100, 100); const draw = (x) => g.fillRect(x, 20, 10, 10);
         const i = new Image(); i.src = '/a.png'; let there = 0; i.onload = () => there = i.naturalWidth;</script>"
    );
    let (origin, _) = serve(vec![
        ("/", "Content-Type: text/html", html.into_bytes()),
        ("/a.png", PNG, png(20, 20, [0, 200, 0])),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    let mut o = SessionOptions::default();
    o.load.viewport = options().viewport;
    let mut arrived = Arrived::fetch(&client, &Navigation::to(format!("{origin}/")), o).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let eval = |s: &mut PageSession, js: &str| {
        s.command(Command::Eval(js.into()), Instant::now());
        s.refresh();
        let done = s.take_updates().into_iter().find_map(|u| match u {
            Update::Evaluated(r) => Some(r.unwrap()),
            _ => None,
        });
        done.unwrap()
    };
    let start = Instant::now();
    while eval(&mut s, "there") != "20" {
        assert!(start.elapsed() < Duration::from_secs(10));
        s.run(Instant::now());
        std::thread::sleep(Duration::from_millis(2));
    }
    s.take_canvas_damage();
    let shown = |s: &PageSession| s.paint(|l, fonts, _| l.display_list(fonts, Rect::new(0.0, 0.0, 400.0, 300.0)).images().len()).unwrap();
    assert_eq!(shown(&s), 1);
    let layouts = s.generation();
    eval(&mut s, "draw(30)");
    let damage = s.take_canvas_damage();
    assert_eq!(damage.len(), 1);
    let d = damage[0].1;
    assert!((25..=30).contains(&d.x) && d.width <= 16 && d.height <= 16, "{d:?}");
    assert_eq!(s.generation(), layouts, "drawing is no reason for a layout");
    assert!(!s.has_drawn() && s.take_canvas_damage().is_empty());
    eval(&mut s, "g.drawImage(i, 0, 0)");
    assert_eq!(eval(&mut s, "g.getImageData(5, 5, 1, 1).data.join()"), "0,200,0,255");
    // Hidden, frozen and shown again.
    let bytes = s.memory().canvases;
    assert_eq!(bytes, 100 * 100 * 4);
    s.command(Command::Visible(false), Instant::now());
    s.command(Command::Freeze, Instant::now());
    assert!(s.memory().canvases < bytes / 4, "{}", s.memory().canvases);
    s.command(Command::Visible(true), Instant::now());
    s.refresh();
    assert_eq!(eval(&mut s, "g.getImageData(5, 5, 1, 1).data.join()"), "0,200,0,255");
    // A canvas that is gone gives everything back.
    eval(&mut s, "c.width = 50, 0");
    assert_eq!(eval(&mut s, "c.getBoundingClientRect().width"), "50");
    assert!(s.generation() > layouts);
}

/// Nobody waits in a page that a user sees: the first text has another font,
/// and once the right one is here, it is used.
#[test]
fn a_live_canvas_fetches_its_font() {
    let Ok(impact) = std::fs::read("/System/Library/Fonts/Supplemental/Impact.ttf") else { return };
    let html = format!(
        "{HEAD}<style>@font-face{{font-family:Web;src:url(web.ttf)}}@font-face{{font-family:Drawn;src:url(drawn.ttf)}}
         @font-face{{font-family:Other;src:url(other.ttf)}}</style><canvas id=c width=200 height=60></canvas>
         <script>const g = c.getContext('2d'); const width = (f) => {{ g.font = f; return Math.round(g.measureText('mmmm').width); }};
         const first = width('40px Web'); g.font = '40px Drawn'; g.fillText('m', 0, 40);</script>"
    );
    let font = "Content-Type: font/ttf";
    let (origin, hits) = serve(vec![
        ("/", "Content-Type: text/html", html.into_bytes()),
        ("/web.ttf", font, impact.clone()),
        ("/drawn.ttf", font, impact.clone()),
        ("/other.ttf", font, impact),
    ]);
    let client = Arc::new(Client::new(Default::default()));
    let mut arrived = Arrived::fetch(&client, &Navigation::to(format!("{origin}/")), SessionOptions::default()).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let start = Instant::now();
    loop {
        s.command(Command::Eval("[width('40px Web') === width('40px Impact'), width('40px Drawn') === width('40px Impact')].join()".into()), Instant::now());
        s.refresh();
        let same = s.take_updates().into_iter().any(|u| matches!(u, Update::Evaluated(Ok(r)) if r == "true,true"));
        if same {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", hits.lock().unwrap());
        s.run(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
    }
    let hits = hits.lock().unwrap();
    let count = |path: &str| hits.get(path).copied().unwrap_or(0);
    assert_eq!((count("/web.ttf"), count("/drawn.ttf"), count("/other.ttf")), (1, 1, 0));
}

/// After `load`, or if it waits for `document.fonts`, script measures with the
/// pictures and fonts of the page, each fetched once.
#[test]
fn script_measures_what_is_shown() {
    let Ok(impact) = std::fs::read("/System/Library/Fonts/Supplemental/Impact.ttf") else { return };
    let head = "<!doctype html><link rel=preload as=image href=a.png><style>@font-face{font-family:Web;src:url(web.ttf)}@font-face{font-family:Lost;src:url(gone.ttf)}
        @font-face{font-family:Unused;src:url(unused.ttf)}span{font:40px serif;display:inline-block}.w{font-family:Web}.l{font-family:Lost,Web}</style>
        <span id=a>Wide word</span><span id=b class=w>Wide word</span><span id=l class=l>Wide word</span><br>
        <img id=i src=a.png><img id=s src=b.png width=5 height=6><img id=g src=gone.png><img loading=lazy src=c.png><p>-</p>
        <script>const out = [], w = (id) => document.getElementById(id).offsetWidth,
        look = () => out.push(w('a') == w('b'), w('b') == w('l'), w('i'), w('s')), say = () => document.querySelector('p').textContent = out;";
    let routes = || {
        let font = "Content-Type: font/ttf";
        vec![
            ("/web.ttf", font, impact.clone()),
            ("/unused.ttf", font, impact.clone()),
            ("/a.png", PNG, png(30, 20, [255, 0, 0])),
            ("/b.png", PNG, png(30, 20, [255, 0, 0])),
            ("/c.png", PNG, png(30, 20, [255, 0, 0])),
            ("/d.png", PNG, png(44, 20, [255, 0, 0])),
        ]
    };
    for (script, want) in [
        ("look(); onload = () => { look(); say() }", "true,true,0,5,false,true,30,5"),
        // Whether the picture is there by then is open.
        ("document.fonts.ready.then(() => { look(); out[2] = '?'; say() })", "false,true,?,5"),
        // Also what comes later.
        (
            "onload = () => { look(); i.src = 'd.png'; look(); const n = new Image; n.id = 'n'; n.src = 'a.png'; document.body.append(n);
              out.push(w('n')); a.className = 'w'; out.push(w('a') == w('b')); say() }",
            "false,true,30,5,false,true,44,5,30,true",
        ),
    ] {
        let s = shot(&format!("{head}{script}</script>"), routes());
        assert_eq!(s.text(), want, "{script}");
        let hits = ["/web.ttf", "/gone.ttf", "/unused.ttf", "/a.png", "/b.png", "/gone.png"].map(|p| s.hits(p));
        assert_eq!(hits, [1, 1, 0, 1, 1, 1], "{script}");
        assert_eq!(s.page.errors.len(), 2, "{:?}", s.page.errors);
    }
}

/// What arrives after script has asked for a layout does not have it made from
/// scratch, unless it is a font.
#[test]
fn script_has_one_full_layout() {
    let Ok(impact) = std::fs::read("/System/Library/Fonts/Supplemental/Impact.ttf") else { return };
    let head = "<!doctype html><style>@font-face{font-family:Web;src:url(web.ttf)}.w{font:20px Web}#r{width:60px;height:auto}</style>
        <div>text</div><div>more text</div><div><img id=i src=a.png></div><img id=r src=b.png width=30 height=20><p id=p>-</p>
        <script>const out = [], look = () => out.push(i.offsetWidth, r.offsetHeight), say = () => p.textContent = out;";
    for (class, script, want, full) in [
        ("", "look(); onload = () => { look(); say() }", "0,40,30,40", 1),
        ("w", "look(); say()", "0,40", 1),
        // It changes every line.
        ("w", "look(); onload = () => { look(); look(); say() }", "0,40,30,40,30,40", 2),
    ] {
        let routes = vec![
            ("/web.ttf", "Content-Type: font/ttf", impact.clone()),
            ("/a.png", PNG, png(30, 20, [255, 0, 0])),
            ("/b.png", PNG, png(30, 20, [255, 0, 0])),
        ];
        let s = shot(&format!("{}{script}</script>", head.replace("<div>text", &format!("<div class='{class}'>text"))), routes);
        assert_eq!(s.text(), want, "{script}");
        let rebuilt = &s.page.scripts.as_ref().unwrap().rebuilt;
        assert_eq!(rebuilt.iter().map(|r| r.1).sum::<usize>(), full, "{class} {script}: {rebuilt:?}");
        assert_eq!((s.hits("/a.png"), s.hits("/b.png")), (1, 1));
    }
}

/// Fonts of script: of a URL and of bytes, in the layout and on a canvas, and gone again.
#[test]
fn script_brings_fonts() {
    let Ok(impact) = std::fs::read("/System/Library/Fonts/Supplemental/Impact.ttf") else { return };
    let html = "<!doctype html><style>span{font:40px serif;display:inline-block}</style><span id=a style='font-family:Impact'>mmmm</span><span id=b style='font-family:Mine,serif'>mmmm</span>
        <span id=s>mmmm</span><canvas id=c></canvas><p>-</p><script>
        const w = (e) => e.offsetWidth, out = [w(b) === w(s)], g = c.getContext('2d');
        const drawn = (f) => { g.font = f; return Math.round(g.measureText('mmmm').width); };
        (async () => {
          const f = new FontFace('Mine', 'url(gone.ttf), url(mine.ttf)');
          await f.load();
          out.push(w(b) === w(s), document.fonts.check('40px Mine'));
          document.fonts.add(f);
          out.push(w(b) === w(a), drawn('40px Mine') === drawn('40px Impact'), f.status);
          out.push((await document.fonts.load('40px Mine'))[0] === f);
          document.fonts.delete(f);
          out.push(w(b) === w(s));
          const bytes = await (await fetch('mine.ttf')).arrayBuffer();
          document.fonts.add(new FontFace('Mine', bytes, { unicodeRange: 'U+61' }));
          out.push(w(b) === w(s));
          document.fonts.add(new FontFace('Mine', bytes, { unicodeRange: 'U+6d' }));
          out.push(w(b) === w(a));
          await new FontFace('Mine', 'url(gone.ttf)').load().catch((e) => out.push(e.name));
          const damaged = new FontFace('Mine', new TextEncoder().encode('OTTO and rubbish after it, more than a header has'));
          await damaged.loaded.catch((e) => out.push(e.name, damaged.status));
          document.querySelector('p').textContent = out;
        })();</script>";
    let s = shot(html, vec![("/mine.ttf", "Content-Type: font/ttf", impact)]);
    assert_eq!(s.text(), "true,true,true,true,true,loaded,true,true,true,true,NetworkError,SyntaxError,error");
}

#[test]
fn sheet_faces_in_rule_order_and_individual_loads() {
    let Ok(data) = std::fs::read("/System/Library/Fonts/Supplemental/Impact.ttf") else { return };
    let html = r#"<!doctype html><style>
      @font-face {font-family: Icons; src:url(a.ttf); font-weight:700; font-style:italic; unicode-range:U+41}
      @font-face {font-family: Icons; src:url(b.ttf); font-weight:700; font-style:italic; unicode-range:U+42}
      </style><p></p><script>
      (async () => {
        const f = document.fonts, all = [];
        f.forEach((face, key, set) => { if (key === face && set === f) all.push(face); });
        const [a,b] = all, spec = 'italic 700 16px Icons';
        const out = [f.size,a.family,a.weight,a.style,a.unicodeRange,b.unicodeRange,a.status,
          f.check(spec,'A'),f.check(spec,'C'),f.delete(a)];
        try { f.add(b); } catch (e) { out.push(e.name); }
        f.clear();
        out.push(f.size, (await f.load(spec,'A'))[0] === a, a.status, f.check(spec,'A'), b.status);
        await b.load().catch(e => out.push(e.name,b.status));
        document.querySelector('p').textContent = out;
      })()</script>"#;
    let s = shot(html, vec![("/a.ttf", "Content-Type: font/ttf", data), ("/b.ttf", "Content-Type: font/ttf", vec![0])]);
    assert_eq!(s.text(), "2,Icons,700,italic,U+41,U+42,unloaded,false,true,false,InvalidModificationError,2,true,loaded,true,unloaded,NetworkError,error");
    assert_eq!((s.hits("/a.ttf"), s.hits("/b.ttf")), (1, 1));
}
