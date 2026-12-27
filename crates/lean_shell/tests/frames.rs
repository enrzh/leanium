//! `<iframe>`: documents in documents, in captures and in live pages. Who may
//! frame what is in `live_security.rs`. Pages come from a local HTTP server.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_paint::{render, Color, FontContext, Pixmap, Rect};
use lean_shell::session::{
    Arrived, Cancel, Command, Key, Mods, MouseKind, Navigation, PageSession, SessionOptions, Update,
};
use lean_shell::{capture, default_renderer, style, CaptureOptions, LoadOptions, PageLoader, Viewport};

type Routes = Vec<(&'static str, String)>;
type Hits = Arc<Mutex<HashMap<String, usize>>>;

/// HTML by path; `/` has no margins and `heard`, the messages it got.
fn serve(top: &str, mut routes: Routes) -> (String, Hits) {
    let head = "<!doctype html><style>body{margin:0}iframe{display:block;border:0}</style>
        <script>const heard = []; onmessage = e => heard.push(typeof e.data === 'string' ? e.data : JSON.stringify(e.data))</script>";
    routes.push(("/", format!("{head}{top}")));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let hits = Hits::default();
    let counter = hits.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            let head = String::from_utf8_lossy(&buf).into_owned();
            let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
            *counter.lock().unwrap().entry(path.clone()).or_default() += 1;
            let body = routes.iter().find(|r| r.0 == path).map_or("", |r| r.1.as_str());
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close";
            let _ = write!(stream, "{head}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        }
    });
    (origin, hits)
}

const VIEWPORT: Viewport = Viewport { width: 400.0, height: 300.0, device_pixel_ratio: 1.0 };
const RED: (u8, u8, u8) = (255, 0, 0);
const LIME: (u8, u8, u8) = (0, 255, 0);
const BLUE: (u8, u8, u8) = (0, 0, 255);
const WHITE: (u8, u8, u8) = (255, 255, 255);

fn color(p: &Pixmap, x: u32, y: u32) -> (u8, u8, u8) {
    let p = p.pixel(x, y).unwrap();
    (p.red(), p.green(), p.blue())
}

fn shot(top: &str, routes: Routes, scripts: bool) -> (Pixmap, Hits) {
    let (origin, hits) = serve(top, routes);
    let mut o = LoadOptions { viewport: VIEWPORT, ..LoadOptions::default() };
    o.scripts.enabled = scripts;
    let page = PageLoader::new().load(&format!("{origin}/"), &o).unwrap();
    let (mut fonts, mut styles) = (FontContext::new(), style(&page, VIEWPORT));
    let opts = CaptureOptions { viewport: VIEWPORT, full_page: false, background: Color::WHITE };
    let c = capture(&page, &mut styles, default_renderer(), &mut fonts, &opts).unwrap();
    (Pixmap::decode_png(&c.png).unwrap(), hits)
}

const TWO: &str = "<iframe src=/a width=200 height=100 style='border:10px solid blue;padding:5px'></iframe>
    <iframe srcdoc='<body style=\"margin:0;background:red\"><iframe src=/b style=\"border:0;margin:20px\" width=50 height=20></iframe>' height=80></iframe>
    <iframe src=/far loading=lazy style='margin-top:9000px'></iframe>";

#[test]
fn captures_show_frames() {
    for scripts in [true, false] {
        let routes = vec![
            ("/a", "<body bgcolor=lime><script>document.body.style.background = innerWidth == 200 && innerHeight == 100 ? 'red' : 'black'</script>".into()),
            ("/b", "<body bgcolor=blue>".into()),
            ("/far", "far".into()),
        ];
        let (p, hits) = shot(TWO, routes, scripts);
        let inside = if scripts { RED } else { LIME };
        let first = [(5, 5), (12, 12), (17, 17), (212, 112), (217, 117)].map(|(x, y)| color(&p, x, y));
        assert_eq!(first, [BLUE, WHITE, inside, inside, WHITE], "scripts: {scripts}");
        // The second one starts at 130, and has one in it.
        assert_eq!([(5, 135), (25, 155), (65, 165), (75, 165)].map(|(x, y)| color(&p, x, y)), [RED, BLUE, BLUE, RED]);
        assert_eq!(hits.lock().unwrap().get("/far"), None, "it is lazy");
    }
}

struct Page<'a>(PageSession<'a>, Vec<Update>);

fn visit(top: &str, routes: Routes, f: impl FnOnce(&mut Page, &Hits)) {
    let (origin, hits) = serve(top, routes);
    let mut o = SessionOptions::default();
    o.load.viewport = VIEWPORT;
    let mut arrived = Arrived::fetch(&Arc::new(Client::new(Default::default())), &Navigation::to(format!("{origin}/")), o).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    f(&mut Page(s, Vec::new()), &hits);
}

impl Page<'_> {
    fn run(&mut self) {
        let now = Instant::now();
        if self.0.wake_at(now).is_some_and(|t| t <= now) {
            self.0.run(now);
        }
        self.0.refresh();
        self.1.extend(self.0.take_updates());
    }

    fn eval(&mut self, js: &str) -> String {
        self.0.command(Command::Eval(js.into()), Instant::now());
        self.run();
        let at = self.1.iter().rposition(|u| matches!(u, Update::Evaluated(_))).unwrap();
        let Update::Evaluated(result) = self.1.remove(at) else { unreachable!() };
        result.unwrap_or_else(|e| panic!("{js}: {e}"))
    }

    fn wait(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !done(self) {
            assert!(Instant::now() < end, "{what} does not happen: {}", self.eval("heard.join('; ')"));
            self.run();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn hears(&mut self, what: &str) {
        self.wait(what, |p| p.eval("heard.join('; ')").contains(what));
        self.eval("heard.length = 0");
    }

    fn color(&self, x: u32, y: u32) -> (u8, u8, u8) {
        let area = Rect::new(0.0, 0.0, VIEWPORT.width, VIEWPORT.height);
        let paint = self.0.paint(|l, fonts, images| {
            let mut list = l.display_list(fonts, area);
            self.0.nest_frames(&mut list);
            render(&list, images, fonts, 400, 300, 1.0, Color::WHITE).unwrap()
        });
        paint.map_or((1, 2, 3), |p| color(&p, x, y))
    }

    fn turns(&mut self, x: u32, y: u32, to: (u8, u8, u8)) {
        self.wait(&format!("{to:?} at {x} {y}"), |p| p.color(x, y) == to);
    }

    fn mouse(&mut self, kind: MouseKind, point: (f32, f32)) {
        self.0.command(Command::Mouse { kind, point, mods: Mods::default() }, Instant::now());
        self.run();
    }

    fn click(&mut self, x: f32, y: f32) {
        for kind in [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)] {
            self.mouse(kind, (x, y));
        }
    }

    fn key(&mut self, key: Key) {
        for down in [true, false] {
            self.0.command(Command::Key { key: key.clone(), mods: Mods::default(), down, paste: None }, Instant::now());
        }
        self.run();
    }
}

const TELL: &str = "<!doctype html><style>body{margin:0}</style><script>const tell = t => parent.postMessage(t, '*')</script>";

#[test]
fn what_the_user_does_reaches_the_frame() {
    let a = format!(
        "{TELL}<body style='background:red'><input id=i autofocus style='position:absolute;left:10px;top:40px;width:100px'>
         <a id=l href=/b style='position:absolute;left:150px;top:0'>link</a><div style='height:500px'></div>
         <script>onclick = e => {{ if (e.target !== l) {{ tell('click ' + e.clientX + ' ' + e.clientY); document.body.style.background = 'lime' }} }};
         onscroll = () => tell('at ' + scrollY); i.oninput = () => tell('value ' + i.value); i.onblur = () => tell('blur');
         onmousemove = e => tell('move ' + e.clientX); document.documentElement.onmouseleave = () => tell('leave');</script>"
    );
    let routes = vec![("/a", a), ("/b", format!("{TELL}<body style='background:blue'><script>tell('second')</script>"))];
    let top = "<div style='height:50px'></div><iframe id=f src=/a width=200 height=100></iframe><input id=after><div style='height:2000px'></div>";
    visit(top, routes, |p, _| {
        p.turns(5, 55, RED);
        p.click(20.0, 60.0);
        p.hears("click 20 10");
        p.turns(5, 55, LIME);
        p.mouse(MouseKind::Move, (300.0, 10.0));
        p.hears("leave");
        // Keys go where the frame has its focus, and Tab leads out again.
        p.click(20.0, 100.0);
        p.key(Key::Text("x".into()));
        p.hears("value x");
        assert_eq!(p.eval("document.activeElement.id"), "f");
        p.key(Key::Tab);
        p.key(Key::Tab);
        p.wait("Tab", |p| p.eval("document.activeElement.id") == "after");
        // The wheel: first the frame, at its end the page.
        p.mouse(MouseKind::Move, (100.0, 100.0));
        let wheel = |p: &mut Page| {
            let c = Command::Wheel { point: (100.0, 100.0), delta: (0.0, 1000.0), mods: Mods::default(), notched: true };
            p.0.command(c, Instant::now());
            p.run();
        };
        wheel(p);
        p.hears("at 400");
        assert!(!p.1.iter().any(|u| matches!(u, Update::WheelDefault { .. })));
        std::thread::sleep(Duration::from_millis(250));
        p.run();
        wheel(p);
        assert!(p.1.iter().any(|u| matches!(u, Update::WheelDefault { .. })), "{:?}", p.1);
    });
}

/// The page only sees that something in the frame may scroll, not that nothing there can.
#[test]
fn the_wheel_leaves_a_nested_frame_at_its_end() {
    let a = format!("{TELL}<iframe src=/b width=150 height=80 style='display:block'></iframe><div style='height:76px'></div>
         <script>onmessage = e => tell(e.data); onscroll = () => tell('outer ' + scrollY)</script>");
    let b = format!("{TELL}<div style='height:280px'></div><script>onscroll = () => tell('inner ' + scrollY); tell('there')</script>");
    let top = "<iframe src=/a width=200 height=100></iframe><div style='height:2000px'></div>";
    visit(top, vec![("/a", a), ("/b", b)], |p, _| {
        p.hears("there");
        p.turns(5, 5, WHITE);
        let wheel = |p: &mut Page| {
            // Another movement each time.
            std::thread::sleep(Duration::from_millis(300));
            p.mouse(MouseKind::Move, (50.0, 20.0));
            for _ in 0..20 {
                p.run();
                std::thread::sleep(Duration::from_millis(5));
            }
            let c = Command::Wheel { point: (50.0, 20.0), delta: (0.0, 30.0), mods: Mods::default(), notched: false };
            p.0.command(c, Instant::now());
            p.run();
        };
        let left = |p: &Page| p.1.iter().any(|u| matches!(u, Update::WheelDefault { .. } | Update::WheelBack { turn: 0, .. }));
        wheel(p);
        p.hears("inner 30");
        // To the ends of both, one after the other.
        p.eval("frames[0].frames[0].scrollTo(0, 1000); 0");
        p.hears("inner 200");
        assert!(!left(p));
        wheel(p);
        p.hears("outer 30");
        assert!(!left(p));
        // This one's end is at 58, where the nested one is still under the pointer.
        p.eval("frames[0].scrollTo(0, 1000); 0");
        p.hears("outer 58");
        wheel(p);
        p.wait("the page", |p| left(p));
    });
}

#[test]
fn links_lead_the_frame_or_the_page() {
    let a = format!("{TELL}<body><a href=/b style='position:absolute;left:0;top:0;width:50px;height:50px'>a</a>
        <a href=/c target=_top style='position:absolute;left:100px;top:0;width:50px;height:50px'>b</a>");
    let routes = vec![("/a", a), ("/b", "<body style='background:blue'>".into()), ("/c", String::new())];
    let top = "<iframe name=n src=/a width=200 height=100 onload='heard.push(\"load\")'></iframe><a id=l href=/a target=n>l</a>";
    visit(top, routes, |p, hits| {
        p.hears("load");
        p.click(10.0, 10.0);
        p.turns(5, 60, BLUE);
        p.hears("load");
        assert!(!p.1.iter().any(|u| matches!(u, Update::Navigate { .. })));
        // By name, from outside.
        p.eval("l.click(), 0");
        p.hears("load");
        p.eval("n.location = '/b', 0");
        p.turns(5, 60, BLUE);
        assert_eq!(hits.lock().unwrap()["/b"], 2);
        p.eval("document.querySelector('iframe').src = '/a', 0");
        p.turns(5, 60, WHITE);
        p.click(110.0, 10.0);
        p.wait("leaving", |p| {
            p.1.iter().any(|u| matches!(u, Update::Navigate { to, new_tab: false, .. } if to.url.ends_with("/c")))
        });
    });
}

#[test]
fn windows_open_for_the_user_only() {
    let a = format!("{TELL}<script>onclick = () => open('/tab#frame'); open('/tab#early')</script>");
    let top = "<iframe src=/a width=200 height=100></iframe><script>onclick = () => { open('/tab#1'); open('/tab#2') }; open('/tab#0')</script>";
    visit(top, vec![("/a", a)], |p, hits| {
        p.wait("the frame", |p| p.eval("frames.length") == "1");
        p.wait("its load", |_| hits.lock().unwrap().contains_key("/a"));
        std::thread::sleep(Duration::from_millis(200));
        p.run();
        let tabs = |p: &mut Page| -> Vec<String> {
            let tabs = p.1.iter().filter_map(|u| match u {
                Update::Navigate { to, new_tab: true, .. } => Some(to.url.rsplit('#').next().unwrap().to_owned()),
                _ => None,
            });
            tabs.collect()
        };
        assert_eq!(tabs(p), [""; 0]);
        p.click(300.0, 200.0);
        assert_eq!(tabs(p), ["1"], "one for each click");
        p.click(20.0, 20.0);
        p.wait("the one of the frame", |p| tabs(p) == ["1", "frame"]);
    });
}

#[test]
fn windows_and_messages() {
    let a = format!("{TELL}<script>
        onmessage = e => {{
          const [port] = e.ports; port.onmessage = m => {{ port.postMessage(m.data * 2) }};
          const {{ map, date, big, self, bytes, list }} = e.data;
          tell({{ map: map.get('k'), date: date.getTime(), big: String(big), self: self === e.data, bytes: [...bytes], list, un: 'un' in e.data }});
        }};
        tell([parent === top, self === window, frames.length, parent.length, name, frameElement === null, parent.frames.n !== undefined].join());
        </script>");
    visit("<iframe name=n id=f src=/a></iframe><iframe id=blank></iframe>", vec![("/a", a)], |p, _| {
        p.hears("true,true,0,2,n,false,true");
        assert_eq!(p.eval("[frames.length, n === f.contentWindow, n === frames[0], n.parent === window, n.top === window, n.closed].join()"), "2,true,true,true,true,false");
        p.eval("const c = new MessageChannel(); c.port1.onmessage = e => heard.push('port ' + e.data);
            const o = { map: new Map([['k', 1]]), date: new Date(5), big: 7n, bytes: new Uint8Array([1, 2, 255]), list: [, null], un: undefined };
            o.self = o; n.postMessage(o, '*', [c.port2]); c.port1.postMessage(21); 0");
        p.wait("both", |p| p.eval("heard.length") == "2");
        assert_eq!(
            p.eval("heard.sort().join(' ')"),
            "port 42 {\"map\":1,\"date\":5,\"big\":\"7\",\"self\":true,\"bytes\":[1,2,255],\"list\":[null,null],\"un\":true}"
        );
        let failed = p.eval("(() => { try { n.postMessage(() => 0, '*') } catch (e) { return e.name } })()");
        assert_eq!(failed, "DataCloneError");
        // A window that is gone.
        assert_eq!(p.eval("const w = n; f.remove(); [frames.length, w.closed].join()"), "1,true");
    });
}

#[test]
fn frames_are_not_free() {
    let many = "<iframe srcdoc='<script>top.postMessage(1, \"*\")</script>' width=20 height=20></iframe>".repeat(40);
    visit(&many, vec![], |p, _| {
        p.wait("32 frames", |p| p.eval("heard.length") == "32");
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(p.eval("heard.length"), "32");
        p.wait("memory", |p| p.0.memory().frames > 0);
        p.eval("document.body.textContent = '', 0");
        p.wait("the end of all", |p| p.0.memory().frames == 0);
    });
    let nest = format!("{TELL}<script>top.postMessage(1, '*')</script><iframe src=/nest></iframe>");
    visit("<iframe src=/nest></iframe>", vec![("/nest", nest)], |p, hits| {
        std::thread::sleep(Duration::from_millis(300));
        p.run();
        // One that is in itself is not shown again.
        assert!((1..=4).contains(&hits.lock().unwrap()["/nest"]));
    });
}

#[test]
fn far_frames_wait_and_hidden_ones_rest() {
    let spin = format!("{TELL}<body style='background:red'><script>let n = 0; const f = () => {{ n++; requestAnimationFrame(f) }}; f(); onmessage = () => tell('n ' + n);</script>");
    let top = "<iframe id=f src=/spin></iframe><div style='height:3000px'></div><iframe src=/lazy loading=lazy></iframe>";
    visit(top, vec![("/spin", spin), ("/lazy", "lazy".into())], |p, hits| {
        p.turns(5, 5, RED);
        assert_eq!(hits.lock().unwrap().get("/lazy"), None);
        let count = |p: &mut Page| {
            p.eval("heard.length = 0; f.contentWindow.postMessage(1, '*'); 0");
            p.wait("a count", |p| p.eval("heard.length") == "1");
            p.eval("heard[0].slice(2)").parse::<u32>().unwrap()
        };
        let rate = |p: &mut Page| {
            let from = count(p);
            // Of the same origin, it lives where the page does.
            let end = Instant::now() + Duration::from_millis(300);
            while Instant::now() < end {
                p.run();
                std::thread::sleep(Duration::from_millis(2));
            }
            count(p) - from
        };
        assert!(rate(p) > 5);
        let bytes = p.0.memory().canvases;
        p.0.command(Command::Scroll(0.0, 2900.0), Instant::now());
        p.wait("the lazy one", |_| hits.lock().unwrap().contains_key("/lazy"));
        assert!(rate(p) <= 2, "it is out of sight");
        p.0.command(Command::Scroll(0.0, 0.0), Instant::now());
        assert!(rate(p) > 5);
        p.0.command(Command::Visible(false), Instant::now());
        p.0.command(Command::Freeze, Instant::now());
        assert!(p.0.memory().canvases < bytes / 4, "{} of {bytes}", p.0.memory().canvases);
        p.0.command(Command::Visible(true), Instant::now());
        p.turns(5, 5, RED);
        assert!(rate(p) > 5);
    });
}

/// A frame has a history of its own: other documents, and entries that script
/// adds to one.
#[test]
fn frames_go_back() {
    let page = |n: &str| {
        format!(
            "{TELL}<body>{n}<script>onpopstate = e => tell('pop ' + e.state + ' ' + location.hash);
             onmessage = e => {{ if (e.data === 'push') {{ history.pushState(7, '', '#p'); tell('pushed') }} else history.go(e.data) }};
             tell('{n} ' + document.referrer.split('/').slice(3))</script>"
        )
    };
    let routes = vec![("/a", page("a")), ("/b", page("b")), ("/c", page("c"))];
    visit("<iframe id=f name=n src=/a></iframe>", routes, |p, hits| {
        p.hears("a ");
        p.eval("n.location = '/b', 0");
        p.hears("b ");
        p.eval("n.postMessage('push', '*')");
        p.hears("pushed");
        p.eval("n.postMessage(-1, '*')");
        p.hears("pop null ");
        p.eval("n.postMessage(1, '*')");
        p.hears("pop 7 #p");
        assert_eq!(hits.lock().unwrap()["/b"], 1);
        p.eval("n.postMessage(-2, '*')");
        p.hears("a ");
        p.eval("n.postMessage(-1, '*')");
        p.eval("n.postMessage(2, '*')");
        p.hears("b ");
        // A new way forgets the others.
        p.eval("n.postMessage(-2, '*')");
        p.hears("a ");
        p.eval("n.location = '/c', 0");
        p.hears("c ");
        p.eval("n.postMessage(1, '*')");
        std::thread::sleep(Duration::from_millis(100));
        p.run();
        assert_eq!(p.eval("heard.join()"), "");
        assert!(!p.1.iter().any(|u| matches!(u, Update::Navigate { .. } | Update::Travel(_))), "the page stays");
    });
}

#[test]
fn forms_and_referrers_of_frames() {
    let told = format!("{TELL}<script>tell(name + ' ' + location.search + ' ' + new URL(document.referrer).pathname)</script>");
    let routes = vec![("/a", told.clone()), ("/a?q=1&go=2", told)];
    let top = "<iframe name=n src=/a></iframe><iframe srcdoc='<script>parent.postMessage(new URL(document.referrer).pathname + 1, \"*\")</script>'></iframe>
        <form target=n action=/a><input name=q value=1><button id=go name=go value=2>go</button></form><script>heard.push(document.referrer + '.')</script>";
    visit(top, routes, |p, _| {
        p.wait("both", |p| p.eval("heard.length") == "3");
        assert_eq!(p.eval("heard.sort().join('; ')"), ".; /1; n  /");
        p.eval("heard.length = 0; go.click()");
        p.hears("n ?q=1&go=2 /");
        assert!(!p.1.iter().any(|u| matches!(u, Update::Navigate { .. })));
    });
}

/// Frames of the same origin are documents of one engine: script reaches all of
/// what is in them, both ways, and it shows.
#[test]
fn frames_of_the_same_origin_are_one_world() {
    let a = format!(
        "{TELL}<style>p {{ height: 50px; margin: 0 }}</style><body style='background:red'><p id=x>text</p>
         <script>var here = 7; class Own {{}};
         tell([parent.document.title, frameElement.id, parent.heard === undefined, parent.shared, document.defaultView === window].join());
         parent.document.getElementById('mark').textContent = 'from inside'; parent.shared = 2;
         function f() {{ return document.body.style.background }}</script>"
    );
    let top = "<title>outer</title><script>var shared = 1</script><p id=mark style='margin:0;height:20px'></p>
        <iframe id=f name=n src=/a width=200 height=100></iframe>";
    visit(top, vec![("/a", a)], |p, _| {
        p.hears("outer,f,true,1,true");
        assert_eq!(p.eval("[mark.textContent, shared, n.here, n.f()].join()"), "from inside,2,7,red");
        assert_eq!(p.eval("[f.contentDocument === n.document, n.frameElement === f, n.document.referrer.length > 0].join()"), "true,true,true");
        // It has styles and a layout of its own, and shows what is done to it.
        assert_eq!(p.eval("[n.getComputedStyle(n.x).height, n.x.getBoundingClientRect().width, n.innerWidth, n.innerHeight].join()"), "50px,200,200,100");
        p.turns(5, 90, RED);
        p.eval("n.document.body.style.background = 'lime'; 0");
        p.turns(5, 90, LIME);
        p.eval("n.document.body.innerHTML = '<div style=\"height:100px;background:blue\">'; 0");
        p.turns(5, 90, BLUE);
        // Events that script of the page listens for in it.
        p.eval("n.document.addEventListener('click', e => heard.push('at ' + e.clientY)); 0");
        p.click(20.0, 60.0);
        p.hears("at 40");
        assert_eq!(p.eval("const e = f; e.remove(); [e.contentWindow, frames.length].join()"), ",0");
    });
}

/// What a document was doing ends with it, whichever way the frame goes.
#[test]
fn nothing_goes_on_after_a_frame_has_left() {
    let busy = "<!doctype html><script>
        let n = 0; setInterval(() => { parent.ticks = (parent.ticks ?? 0) + 1 }, 1);
        (function f() { parent.framed = (parent.framed ?? 0) + 1; requestAnimationFrame(f) })();
        const again = () => fetch('/data').then(() => { parent.fetched = (parent.fetched ?? 0) + 1; again() }); again();
        const w = new Worker(URL.createObjectURL(new Blob(['setInterval(() => postMessage(1), 1)'])));
        w.onmessage = () => { parent.worked = (parent.worked ?? 0) + 1 };
        const channel = new BroadcastChannel('c'); channel.onmessage = () => parent.note('still there');
        parent.old = { set: (f) => setTimeout(f, 1), doc: document };
        </script>";
    let top = "<iframe id=f src=/busy></iframe><script>var ticks, framed, fetched, worked, old</script>";
    let routes = vec![("/busy", busy.to_owned()), ("/data", "1".into()), ("/b", "<body>b".into())];
    for leave in ["f.src = '/b'", "f.src = 'data:text/html,b'", "f.removeAttribute('src'); f.srcdoc = 'x'", "f.remove()", "f.contentWindow.location = '/b'"] {
        visit(top, routes.clone(), |p, _| {
            p.wait("work", |p| p.eval("[ticks, framed, fetched, worked].every(n => n > 2)") == "true");
            p.eval(&format!("{leave}; 0"));
            p.wait("the end", |p| {
                p.eval("ticks = framed = fetched = worked = 0");
                for _ in 0..30 {
                    p.run();
                    std::thread::sleep(Duration::from_millis(2));
                }
                p.eval("ticks + framed + fetched + worked") == "0"
            });
            p.eval("heard.length = 0; let late = 0; try { old.set(() => late++) } catch {} new BroadcastChannel('c').postMessage(1); 0");
            for _ in 0..30 {
                p.run();
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(p.eval("late + heard.join()"), "0", "{leave}");
        });
    }
}

#[test]
fn a_document_in_an_attribute_takes_after_the_one_around_it() {
    let inner = "<script>parent.postMessage([document.URL, document.baseURI.split('/').pop(), document.compatMode, origin == parent.origin].join())</script>\
                 <img src=y.png>";
    let top = format!("<base href=/deep/x><iframe srcdoc=\"{inner}\"></iframe>");
    visit(&top, vec![("/deep/y.png", String::new())], |p, hits| {
        p.hears("about:srcdoc,x,CSS1Compat,true");
        p.wait("the picture", |_| hits.lock().unwrap().contains_key("/deep/y.png"));
    });
}

/// A picture of one lime pixel.
const LIME_GIF: &str = "R0lGODlhAQABAIAAAAD/AAAAACwAAAAAAQABAAACAkQBADs=";

#[test]
fn blobs_are_shown_wherever_they_are_named() {
    let script = format!(
        "<div id=d style='width:50px;height:50px'></div><div id=h></div><iframe id=f width=50 height=50></iframe>
         <script>const bytes = Uint8Array.from(atob('{LIME_GIF}'), c => c.charCodeAt(0));
         const url = () => URL.createObjectURL(new Blob([bytes], {{ type: 'image/gif' }}));
         d.style.backgroundImage = `url(${{url()}})`;
         h.innerHTML = `<img src=${{url()}} width=50 height=50 style='display:block'>`;
         f.src = URL.createObjectURL(new Blob(['<body style=background:lime><script>parent.postMessage(document.URL.slice(0, 9))</' + 'script>'], {{ type: 'text/html' }}));
         </script>"
    );
    let (p, _) = shot(&script, vec![], true);
    assert_eq!([25, 75, 125].map(|y| color(&p, 25, y)), [LIME; 3]);
    visit(&script, vec![], |p, _| {
        p.hears("blob:http");
        for y in [25, 75, 125] {
            p.turns(25, y, LIME);
        }
        // The same as any other file is not to be had.
        p.eval("h.innerHTML = '<img src=blob:null/x width=50 height=50>', 0");
        p.turns(25, 75, WHITE);
    });
}

#[test]
fn script_can_measure_an_empty_frame() {
    let top = "<iframe id=f width=200 height=100></iframe>";
    let measure = "{ const d = f.contentDocument, e = d.createElement('div'); e.style.cssText = 'height:30px;margin:0 10px';
        d.body.style.margin = 0; d.body.append(e); const r = e.getBoundingClientRect();
        [r.left, r.width, e.offsetHeight, f.contentWindow.getComputedStyle(e).marginLeft, f.contentWindow.innerWidth].join() }";
    visit(top, vec![], |p, _| assert_eq!(p.eval(measure), "10,180,30,10px,200"));
}

/// An empty frame that script fills is a document like others: it is seen, has
/// pictures, scripts, style sheets and forms, and takes input.
#[test]
fn a_frame_that_script_fills_is_a_document() {
    let fill = "<iframe id=f width=200 height=100 onload='heard.push(\"load\")'></iframe><script>
        window.note = (t) => heard.push(t); const inside = `<link rel=stylesheet href=/css><body><img src=/pic width=9 height=9><script src=/js></` + `script>
            <input id=i style='position:absolute;left:10px;top:40px;width:100px' oninput='parent.note(\"value \" + value)'>
            <form action=/sent target=_self><button id=b style='position:absolute;left:150px;top:0;width:40px;height:30px'>b</button></form>`;";
    let write = "f.contentDocument.write(inside); f.contentDocument.close();";
    // Scripts that come with `innerHTML` do not run.
    let append = "f.contentDocument.body.innerHTML = inside;
        f.contentDocument.head.append(Object.assign(f.contentDocument.createElement('script'), { src: '/js' }));";
    let routes = || -> Routes {
        vec![
            ("/css", "body{margin:0;background:lime}".into()),
            ("/js", "parent.note('script ' + (document.defaultView === window))".into()),
            ("/sent?", "<body style='background:blue'>".into()),
        ]
    };
    for (how, loads) in [(write, 2), (append, 1)] {
        let top = format!("{fill}{how}</script>");
        // Style sheets need another type than this server gives.
        let (p, hits) = shot(&format!("{fill}{how}f.contentDocument.body.style.background = 'red'</script>"), routes(), true);
        assert_eq!((color(&p, 100, 80), color(&p, 250, 80)), (RED, WHITE), "{how}");
        let asked = |hits: &Hits, path| hits.lock().unwrap().get(path).copied().unwrap_or(0);
        assert_eq!(["/pic", "/js", "/css"].map(|path| asked(&hits, path)), [1; 3], "{how}");
        visit(&top, routes(), |p, hits| {
            p.wait("the script", |p| p.eval("heard.join()").contains("script true"));
            p.wait("the picture", |_| asked(hits, "/pic") == 1);
            for _ in 0..20 {
                p.run();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(p.eval("heard.filter(h => h === 'load').length"), loads.to_string(), "{how}");
            assert_eq!((asked(hits, "/js"), asked(hits, "/css")), (1, 1));
            p.eval("f.contentDocument.body.style.background = 'red', 0");
            p.turns(100, 80, RED);
            p.click(20.0, 50.0);
            p.key(Key::Text("x".into()));
            p.hears("value x");
            p.click(160.0, 10.0);
            p.turns(100, 80, BLUE);
            p.hears("load");
            assert!(!p.1.iter().any(|u| matches!(u, Update::Navigate { .. })));
            // Another one, and it is gone again while it is filled.
            p.eval("{ const g = document.createElement('iframe'); document.body.append(g); g.contentDocument.body.innerHTML = '<img src=/late>'; g.contentWindow.setTimeout(() => g.remove(), 30) } 0");
            for _ in 0..30 {
                p.run();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(p.eval("frames.length"), "1");
        });
    }
}

/// `load` of an empty frame comes at once.
#[test]
fn an_empty_frame_is_loaded_when_it_is_inserted() {
    visit("<p>", Vec::new(), |p, _| {
        let js = "{ const g = document.createElement('iframe'); g.onload = () => heard.push('now'); document.body.append(g); heard.push('then') } heard.join()";
        assert_eq!(p.eval(js), "now,then");
        for _ in 0..10 {
            p.run();
        }
        assert_eq!(p.eval("heard.join()"), "now,then");
    });
}

/// Animations of script belong to one document: they move and end in a frame,
/// also in one with an origin of its own, and nobody else sees them.
#[test]
fn frames_animate_only_themselves() {
    let a = format!(
        "{TELL}<body style='background:red'><script>
         const x = document.body.animate({{backgroundColor:['rgb(255,0,0)','rgb(0,255,0)']}}, {{duration:200, fill:'forwards'}});
         let out; try {{ out = parent.document.getAnimations().length }} catch (e) {{ out = e.name }}
         x.onfinish = () => tell('end ' + document.getAnimations().length + ' ' + out);</script>"
    );
    for (sandbox, heard) in [("sandbox=allow-scripts", "end 1 SecurityError"), ("", "end 1 1")] {
        let top = format!("<script>const own = document.documentElement.animate({{opacity:[1,1]}}, 100000)</script><iframe {sandbox} src=/a width=200 height=100></iframe>");
        visit(&top, vec![("/a", a.clone())], |p, _| {
            p.hears(heard);
            p.turns(5, 5, LIME);
            assert_eq!(p.eval("document.getAnimations().length + own.playState"), "1running");
        });
    }
}

/// `document.fonts` says when fonts are on their way, also those that are none.
#[test]
fn pages_know_that_fonts_load() {
    let top = "<style>@font-face{font-family:x;src:url(/f)}p{font-family:x}</style><p>text</p><script>
        for(const t of ['loading','loadingdone'])document.fonts.addEventListener(t,()=>heard.push(t));
        document.fonts.ready.then(()=>heard.push('ready '+document.fonts.status))</script>";
    visit(top, vec![("/f", "no font".into())], |p, hits| {
        p.wait("loadingdone", |p| p.eval("heard.join('; ')").contains("loadingdone"));
        assert_eq!(p.eval("heard.join()"), "loading,ready loaded,loadingdone");
        assert_eq!(hits.lock().unwrap()["/f"], 1);
    });
}

#[test]
fn css_face_failure_reaches_the_live_set() {
    let top = "<style>@font-face{font-family:Unused;src:url(/bad);unicode-range:U+E001}</style>
      <script>onload = async () => {
        const f = document.fonts;
        await f.ready;
        const face = [...f][0], before = f.ready;
        f.addEventListener('loading', () => heard.push('start'));
        f.addEventListener('loadingdone', e => heard.push('done'+e.fontfaces.length));
        f.addEventListener('loadingerror', e => heard.push('error'+(e.fontfaces[0] === face)));
        const p = face.load();
        heard.push(face.status,f.status,before !== f.ready);
        await p.catch(e => heard.push(e.name));
        await f.ready;
        heard.push(face.status,f.status);
      }</script>";
    visit(top, vec![("/bad", "invalid".into())], |p, hits| {
        p.wait("font error", |p| p.eval("heard.join()").contains("errortrue"));
        assert_eq!(p.eval("heard.slice(0,3).join()"), "loading,loading,true");
        assert_eq!(p.eval("heard.slice(3).sort().join()"), "NetworkError,done0,error,errortrue,loaded,start");
        assert_eq!(hits.lock().unwrap()["/bad"], 1);
    });
}
