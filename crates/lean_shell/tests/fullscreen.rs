//! Elements that fill the screen: who may ask, what the browser hears, and what
//! happens when it agrees, refuses or ends it. The browser is played by the
//! tests here; what the real one decides is tested in `lean_window`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{Client, ClientConfig};
use lean_shell::session::{
    Arrived, Cancel, Command, FullscreenAnswer, FullscreenAsk, FullscreenName, Mods, MouseKind, Navigation, PageSession, SessionOptions, Update,
};
use lean_shell::Viewport;

/// Serves pages by `host/path`, each with more headers.
fn serve(pages: Vec<(&'static str, &'static str, String)>) -> Arc<Client> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let pages = Arc::new(pages);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let pages = pages.clone();
            std::thread::spawn(move || {
                let (mut buf, mut chunk) = (Vec::new(), [0u8; 2048]);
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&buf).into_owned();
                let path = head.split(' ').nth(1).unwrap_or("/");
                let host = head.lines().find_map(|l| l.strip_prefix("Host: ").or(l.strip_prefix("host: "))).unwrap_or("");
                let url = format!("{host}{path}");
                if path == "/slow" {
                    std::thread::sleep(Duration::from_secs(5));
                }
                let (extra, body) = pages.iter().find(|p| p.0 == url).map_or(("", ""), |p| (p.1, p.2.as_str()));
                let body = format!("<!doctype html><style>*{{margin:0;border:0}}</style>{body}");
                let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    Arc::new(Client::new(ClientConfig {
        cache_budget_bytes: 0,
        test_resolver: Some(Arc::new(move |host, _| host.ends_with(".test").then(|| vec![addr]))),
        ..ClientConfig::default()
    }))
}

struct Page<'a> {
    s: PageSession<'a>,
    updates: Vec<Update>,
}

fn visit(client: &Arc<Client>, f: impl FnOnce(&mut Page)) {
    let mut options = SessionOptions::default();
    options.load.viewport = Viewport { width: 600.0, height: 400.0, device_pixel_ratio: 1.0 };
    let mut arrived = Arrived::fetch(client, &Navigation::to("http://a.test/"), options).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut page = Page { s, updates: Vec::new() };
    page.settle();
    f(&mut page);
    page.s.close();
}

/// Lets the document in a frame say what it hears, and ask at a click.
const INNER: &str = "<body id=b style='height:100vh' onclick='go()'><script>
    const tell = (t) => top.postMessage(t, '*');
    const go = () => b.requestFullscreen().then(() => tell('yes'), () => tell('no'));
    document.onfullscreenchange = () => tell(document.fullscreenElement ? 'fills' : 'left');
    tell(document.fullscreenEnabled ? 'may' : 'may not');
</script>";

/// Keeps what frames say.
const HEAR: &str = "<script>const heard = []; onmessage = (e) => heard.push(e.data)</script>";

impl Page<'_> {
    fn settle(&mut self) {
        let end = Instant::now() + Duration::from_millis(400);
        while Instant::now() < end {
            let now = Instant::now();
            if self.s.wants_animation() {
                self.s.animate();
            }
            match self.s.wake_at(now) {
                Some(t) if t <= now => self.s.run(now),
                Some(t) if t <= now + Duration::from_millis(30) || self.s.is_fetching() => std::thread::sleep(Duration::from_millis(1)),
                _ if self.s.wants_animation() => std::thread::sleep(Duration::from_millis(8)),
                _ => break,
            }
            self.s.refresh();
        }
        self.s.refresh();
        self.updates.extend(self.s.take_updates());
    }

    fn eval(&mut self, js: &str) -> String {
        self.s.command(Command::Eval(js.into()), Instant::now());
        self.settle();
        let at = self.updates.iter().rposition(|u| matches!(u, Update::Evaluated(_))).unwrap();
        let Update::Evaluated(result) = self.updates.remove(at) else { unreachable!() };
        result.unwrap_or_else(|e| panic!("{js}: {e}"))
    }

    fn until(&mut self, js: &str, want: &str) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let got = self.eval(js);
            if got == want {
                return;
            }
            assert!(Instant::now() < end, "{js}: {got} instead of {want}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn linger(&mut self) {
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(10));
            self.settle();
        }
    }

    fn click(&mut self, x: f32, y: f32) {
        for kind in [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)] {
            self.s.command(Command::Mouse { kind, point: (x, y), mods: Mods::default() }, Instant::now());
        }
        self.settle();
    }

    /// The questions and withdrawals since the last call.
    fn asks(&mut self) -> Vec<Option<FullscreenAsk>> {
        let mut asks = Vec::new();
        self.updates.retain(|u| match u {
            Update::Fullscreen(ask) => {
                asks.push(ask.clone());
                false
            }
            _ => true,
        });
        asks
    }

    /// Waits for one question.
    fn ask(&mut self) -> FullscreenAsk {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            match &self.asks()[..] {
                [] => {}
                [Some(ask)] => return ask.clone(),
                other => panic!("{other:?}"),
            }
            assert!(Instant::now() < end, "no question");
            std::thread::sleep(Duration::from_millis(5));
            self.settle();
        }
    }

    /// Waits until the page says that nothing of it fills the screen any more.
    fn withdrawn(&mut self) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            match &self.asks()[..] {
                [] => {}
                [None] => return,
                other => panic!("{other:?}"),
            }
            assert!(Instant::now() < end, "it was not withdrawn");
            std::thread::sleep(Duration::from_millis(5));
            self.settle();
        }
    }

    fn answer(&mut self, answer: FullscreenAnswer) {
        self.s.command(Command::Fullscreen(answer), Instant::now());
        self.settle();
    }

    fn grant(&mut self) -> String {
        let ask = self.ask();
        self.answer(FullscreenAnswer::Granted(ask.number));
        said(&ask.name)
    }
}

/// The page, and a frame of somebody else in it.
fn said(name: &FullscreenName) -> String {
    let mut all = vec![name.page.as_str()];
    all.extend(name.frame.as_deref());
    if !all.contains(&name.asker.as_str()) {
        all.push(&name.asker);
    }
    all.join("+")
}

const NOW: &str = "(document.fullscreenElement?.id ?? '-') + ' ' + [...document.querySelectorAll(':fullscreen')].map(e => e.id).join()";

fn alone(body: &str) -> Arc<Client> {
    serve(vec![("a.test/", "", body.to_owned())])
}

/// A box that asks at a click and writes down what comes of it.
const BOX: &str = "<div id=a style='width:100px;height:50px'>a</div><script>
    const log = [];
    a.onclick = () => a.requestFullscreen().then(() => log.push('yes'), () => log.push('no'));
    document.addEventListener('fullscreenchange', (e) => log.push('change ' + e.target.id));
    document.addEventListener('fullscreenerror', (e) => log.push('error ' + e.target.id));
</script>";

#[test]
fn nothing_happens_until_the_browser_agrees() {
    visit(&alone(BOX), |p| {
        assert_eq!(p.eval("document.fullscreenEnabled"), "true");
        p.eval("a.onclick()");
        assert_eq!(p.eval("log.join()"), "no,error a", "nobody has clicked");
        assert!(p.asks().is_empty());

        p.eval("log.length = 0");
        p.click(10.0, 10.0);
        let ask = p.ask();
        assert_eq!(said(&ask.name), "a.test");
        assert_eq!(p.eval(NOW), "- ");
        // An answer to somebody else.
        p.answer(FullscreenAnswer::Granted(ask.number + 1000));
        assert_eq!(p.eval(NOW), "- ");
        p.answer(FullscreenAnswer::Granted(ask.number));
        assert_eq!(p.eval(NOW), "a a");
        assert_eq!(p.eval("log.join()"), "change a,yes");
        assert_eq!(p.eval("const r = a.getBoundingClientRect(); [r.x, r.y, r.width, r.height].join()"), "0,0,600,400");
        assert!(p.asks().is_empty());

        p.eval("log.length = 0; document.exitFullscreen().then(() => log.push('out')); 1");
        assert_eq!(p.asks(), [None], "the browser hears of it once");
        assert_eq!((p.eval(NOW), p.eval("log.join()")), ("- ".into(), "change a,out".into()));
        assert_eq!(p.eval("a.getBoundingClientRect().width"), "100");
    });
}

#[test]
fn the_browser_refuses_and_ends_it() {
    visit(&alone(BOX), |p| {
        p.click(10.0, 10.0);
        let ask = p.ask();
        p.answer(FullscreenAnswer::Refused(ask.number));
        assert_eq!((p.eval(NOW), p.eval("log.join()")), ("- ".into(), "no,error a".into()));
        assert_eq!(p.asks(), [None]);
        // Too late.
        p.answer(FullscreenAnswer::Granted(ask.number));
        assert_eq!(p.eval(NOW), "- ");

        p.eval("log.length = 0");
        p.click(10.0, 10.0);
        p.grant();
        p.answer(FullscreenAnswer::Left);
        assert_eq!((p.eval(NOW), p.eval("log.join()")), ("- ".into(), "change a,yes,change a".into()));
        assert!(p.asks().is_empty(), "it knows");
        // A page that asks again at once needs a new click.
        p.eval("document.onfullscreenchange = () => a.onclick(); log.length = 0");
        p.click(10.0, 10.0);
        p.grant();
        p.answer(FullscreenAnswer::Left);
        p.linger();
        assert!(p.asks().is_empty());
        assert_eq!(p.eval(NOW), "- ");
    });
}

#[test]
fn one_click_is_for_one_thing() {
    let body = format!("{BOX}<div id=c style='width:100px;height:50px'>c</div>");
    visit(&alone(&body), |p| {
        let opened = |p: &mut Page| {
            let before = p.updates.len();
            p.updates.retain(|u| !matches!(u, Update::Navigate { new_tab: true, .. }));
            before - p.updates.len()
        };
        p.eval("a.onclick = () => { a.requestFullscreen().catch(() => 0); open('/x') }");
        p.click(10.0, 10.0);
        let ask = p.ask();
        assert_eq!(opened(p), 0);
        p.answer(FullscreenAnswer::Refused(ask.number));
        p.asks();
        p.eval("a.onclick = () => { open('/x'); a.requestFullscreen().catch(() => 0) }");
        p.click(10.0, 10.0);
        assert_eq!(opened(p), 1);
        assert!(p.asks().is_empty());
        p.eval("a.onclick = () => { for (const e of [a, c, document.body]) e.requestFullscreen().catch(() => 0) }");
        p.click(10.0, 10.0);
        p.ask();
        p.linger();
        assert!(p.asks().is_empty());
    });
}

#[test]
fn elements_on_top_of_each_other() {
    let body = format!("{BOX}<div id=out><div id=in>in</div></div><dialog id=d>d</dialog><div id=pop popover=manual style='inset:0;width:300px;height:200px'>p</div>");
    visit(&alone(&body), |p| {
        let fill = |p: &mut Page, id: &str| {
            p.eval(&format!("onmousedown = () => {{ onmousedown = null; {id}.requestFullscreen() }}; a.onclick = null"));
            p.click(500.0, 390.0);
            p.grant();
        };
        fill(p, "out");
        assert_eq!(p.eval(NOW), "out out");
        fill(p, "document.getElementById('in')");
        assert_eq!(p.eval(NOW), "in out,in", "both are :fullscreen, the upper one is the element");
        // A dialog above does not end it.
        p.eval("d.showModal()");
        assert_eq!(p.eval(NOW), "in out,in");
        assert_eq!(p.eval("const r = d.getBoundingClientRect(); document.elementFromPoint(r.x + 1, r.y + 1).id"), "d");
        p.eval("d.close()");
        assert_eq!(p.eval("document.elementFromPoint(300, 200).id"), "in");
        assert_eq!(p.eval("document.exitFullscreen().catch(() => 0); 1"), "1");
        assert_eq!(p.eval(NOW), "out out", "one step at a time");
        assert!(p.asks().is_empty());
        // The element goes away.
        p.eval("out.remove()");
        assert_eq!((p.eval(NOW), p.asks()), ("- ".into(), vec![None]));

        // What was open before stays below.
        p.eval("pop.showPopover()");
        assert_eq!(p.eval("document.elementFromPoint(100, 100).id"), "pop");
        fill(p, "a");
        assert_eq!(p.eval("document.elementFromPoint(100, 100).id"), "a");
        p.eval("d.showModal(); d.close(); pop.matches(':popover-open')");
        assert_eq!(p.eval("document.elementFromPoint(100, 100).id"), "a");
        p.answer(FullscreenAnswer::Left);
        assert_eq!(p.eval("document.elementFromPoint(100, 100).id + ' ' + a.matches(':fullscreen')"), "pop false");
    });
}

#[test]
fn an_element_in_a_shadow_tree() {
    visit(&alone("<div id=h></div><script>
        const root = h.attachShadow({ mode: 'open' });
        root.innerHTML = '<div id=i style=\"height:100px\">x</div>';
        root.firstChild.onclick = () => root.firstChild.requestFullscreen()</script>"), |p| {
        p.click(10.0, 10.0);
        p.grant();
        assert_eq!(p.eval(NOW), "h h");
        assert_eq!(p.eval("root.fullscreenElement.id + ' ' + root.firstChild.matches(':fullscreen')"), "i true");
        assert_eq!(p.eval("getComputedStyle(root.firstChild).position"), "fixed");
        p.answer(FullscreenAnswer::Left);
        assert_eq!(p.eval(NOW), "- ");
        assert_eq!(p.eval("h.matches(':fullscreen') + ' ' + root.firstChild.matches(':fullscreen')"), "false false");
    });
}

/// A page with one frame of 600x400 px, whose tag has these attributes.
fn with_frame(attrs: &str, headers: &'static str, inner: &'static str) -> Arc<Client> {
    serve(vec![
        ("a.test/", headers, format!("{HEAR}<iframe id=f {attrs} style='width:600px;height:400px;display:block'></iframe>")),
        ("a.test/in", inner, INNER.to_owned()),
        ("b.test/in", inner, INNER.to_owned()),
        ("b.test/mid", "", "<iframe allow='fullscreen *' src=http://a.test/in style='width:600px;height:400px;display:block'></iframe>".into()),
        ("b.test/plain", "", "x".into()),
    ])
}

#[test]
fn which_frames_may() {
    let quoted = INNER.replace('"', "&quot;");
    let srcdoc = format!("srcdoc=\"{quoted}\"");
    let data = format!("src=\"data:text/html,{}\"", quoted.replace('\n', " "));
    let boxed = "sandbox=allow-scripts";
    let not = "Permissions-Policy: fullscreen=()\r\n";
    let own = "Permissions-Policy: fullscreen=(self)\r\n";
    let (a, b) = ("src=http://a.test/in", "src=http://b.test/in");
    let cases: Vec<(String, &'static str, &'static str, Option<&str>)> = vec![
        (a.into(), "", "", Some("a.test")),
        (b.into(), "", "", None),
        (format!("{b} allow=fullscreen"), "", "", Some("a.test+b.test")),
        (format!("{b} allowfullscreen"), "", "", Some("a.test+b.test")),
        (format!("{b} allow=\"fullscreen http://a.test\""), "", "", None),
        // Said, so it holds for the same origin too.
        (format!("{a} allow=\"fullscreen 'none'\""), "", "", None),
        (a.into(), not, "", None),
        (a.into(), "", not, None),
        (format!("{b} allow=fullscreen"), own, "", None),
        (a.into(), own, own, Some("a.test")),
        // No origin of their own.
        (format!("{a} {boxed}"), "", "", None),
        (format!("{a} {boxed} allow=fullscreen"), "", "", None),
        (format!("{srcdoc} {boxed}"), "", "", None),
        (srcdoc, "", "", Some("a.test")),
        (data.clone(), "", "", None),
        (format!("{data} allow=fullscreen"), "", "", None),
        (format!("{data} allow=\"fullscreen *\""), "", "", Some("a.test")),
        // The same origin again, but below another one.
        ("src=http://b.test/mid".into(), "", "", None),
        ("src=http://b.test/mid allow=fullscreen".into(), "", "", Some("a.test+b.test")),
    ];
    for (attrs, outer, inner, name) in cases {
        let attrs: &str = &attrs;
        visit(&with_frame(attrs, outer, inner), |p| {
            println!("{} {outer:?} {inner:?}", &attrs[..attrs.len().min(60)]);
            p.until("heard.join()", if name.is_some() { "may" } else { "may not" });
            p.eval("heard.length = 0");
            p.click(300.0, 200.0);
            match name {
                Some(name) => {
                    assert_eq!(p.grant(), name);
                    p.until("heard.join()", "fills,yes");
                    assert_eq!(p.eval(NOW), "f f");
                }
                None => {
                    p.until("heard.join()", "no");
                    assert!(p.asks().is_empty());
                }
            }
        });
    }
}

#[test]
fn a_frame_and_the_page_around_it() {
    visit(&with_frame("src=http://b.test/in allow=fullscreen", "", ""), |p| {
        p.until("heard.join()", "may");
        let fill = |p: &mut Page| {
            p.eval("heard.length = 0");
            p.click(300.0, 200.0);
            assert_eq!(p.grant(), "a.test+b.test");
            p.until("heard.join()", "fills,yes");
            p.eval("heard.length = 0");
        };
        fill(p);
        // The user leaves.
        p.answer(FullscreenAnswer::Left);
        p.until("heard.join()", "left");
        assert_eq!(p.eval(NOW), "- ");
        p.linger();
        assert!(p.asks().is_empty());
        // The page around it does.
        fill(p);
        p.eval("document.exitFullscreen()");
        p.withdrawn();
        p.until("heard.join()", "left");
        // Its document goes away, or it does.
        fill(p);
        p.eval("f.src = 'http://b.test/plain'");
        p.withdrawn();
        assert_eq!(p.eval(NOW), "- ");
        p.eval("f.src = 'http://b.test/in'; heard.length = 0");
        p.until("heard.join()", "may");
        fill(p);
        p.eval("f.remove()");
        p.withdrawn();
        assert_eq!(p.eval(NOW), "- ");
    });
}

/// A page without any script, as with a film in a frame. The frame gets the
/// whole window, and its place back.
#[test]
fn a_frame_in_a_page_without_script() {
    let inner = "<body id=b style='height:100vh' onclick='b.requestFullscreen()'><script>
        onresize = () => console.log('size ' + innerWidth + 'x' + innerHeight)</script>";
    let client = serve(vec![
        ("a.test/", "", "<iframe allowfullscreen src=http://b.test/in style='width:300px;height:150px;display:block'></iframe><p>text</p>".into()),
        ("b.test/in", "", inner.into()),
    ]);
    visit(&client, |p| {
        p.linger();
        p.click(150.0, 75.0);
        assert_eq!(p.grant(), "a.test+b.test");
        let sized = |p: &mut Page, want: &str| {
            let end = Instant::now() + Duration::from_secs(10);
            while !p.updates.iter().any(|u| matches!(u, Update::Console(t) if t.contains(want))) {
                assert!(Instant::now() < end, "{want}: {:?}", p.updates);
                p.linger();
            }
            p.updates.clear();
        };
        sized(p, "size 600x400");
        p.answer(FullscreenAnswer::Left);
        sized(p, "size 300x150");
    });
}

/// The browser is told whose document is on top, also when one below comes back.
#[test]
fn the_name_goes_with_the_document() {
    visit(&with_frame("src=http://b.test/in allow=fullscreen", "", ""), |p| {
        let names = |p: &mut Page| -> Vec<String> {
            p.updates.extract_if(.., |u| matches!(u, Update::FullscreenName(_))).map(|u| match u { Update::FullscreenName(n) => said(&n), _ => unreachable!() }).collect()
        };
        p.until("heard.join()", "may");
        // The page itself, with the frame in it.
        p.eval("heard.length = 0; onkeydown = () => document.body.requestFullscreen(); 1");
        p.s.command(Command::Key { key: lean_shell::session::Key::Text("x".into()), mods: Mods::default(), down: true, paste: None }, Instant::now());
        p.settle();
        assert_eq!(p.grant(), "a.test");
        p.click(300.0, 200.0);
        assert_eq!(p.grant(), "a.test+b.test");
        p.until("heard.join()", "fills,yes");
        assert!(names(p).is_empty(), "it is that of the question");
        // The frame leaves.
        p.eval("f.src = 'http://b.test/plain'");
        p.linger();
        assert_eq!(p.eval("document.fullscreenElement.localName"), "body");
        assert_eq!((names(p), p.asks()), (vec!["a.test".to_owned()], vec![]));
        // An answer for somebody who is gone: the name was changed for nothing.
        p.eval("f.src = 'http://b.test/in'; heard.length = 0");
        p.until("heard.join()", "may");
        p.click(300.0, 200.0);
        let ask = p.ask();
        p.eval("f.remove()");
        p.answer(FullscreenAnswer::Granted(ask.number));
        assert_eq!((names(p), p.asks()), (vec!["a.test".to_owned()], vec![]));
    });
}

/// Script asks an empty document that it has just made, too.
#[test]
fn empty_frames_say_whether_they_may() {
    let made = "globalThis.made = (allow) => { const f = document.createElement('iframe'); if (allow) f.allow = allow; document.body.append(f); return f.contentDocument.fullscreenEnabled }";
    let both = "made() + ' ' + made(\"fullscreen 'none'\")";
    visit(&alone(&format!("<script>{made}</script>")), |p| assert_eq!(p.eval(both), "true false"));
    let refused = serve(vec![("a.test/", "permissions-policy: fullscreen=()\r\n", format!("<body><script>{made}</script>"))]);
    visit(&refused, |p| assert_eq!(p.eval(both), "false false"));
}

/// Whoever leaves has what was wanted, also if there is an element below.
#[test]
fn leaving_one_of_two() {
    let body = format!("{BOX}<div id=c>c</div>");
    visit(&alone(&body), |p| {
        p.click(10.0, 10.0);
        p.grant();
        p.eval("a.onclick = () => c.requestFullscreen(); a.append(c); 1");
        p.click(10.0, 10.0);
        p.grant();
        p.eval("log.length = 0; document.exitFullscreen().then(() => log.push('out'), () => log.push('refused')); 1");
        assert_eq!((p.eval(NOW), p.eval("log.join()")), ("a a".into(), "change a,out".into()));
    });
}

/// A frame that is led elsewhere still shows its document, but that one does not
/// fill the screen any more, and may not ask.
#[test]
fn a_frame_that_is_about_to_go() {
    for granted in ["before", "late"] {
        visit(&with_frame("src=http://b.test/in allow=fullscreen", "", ""), |p| {
            p.until("heard.join()", "may");
            p.click(300.0, 200.0);
            let ask = p.ask();
            if granted == "before" {
                p.answer(FullscreenAnswer::Granted(ask.number));
                p.until("heard.includes('fills')", "true");
            }
            p.eval("f.src = 'http://b.test/slow'");
            p.withdrawn();
            p.answer(FullscreenAnswer::Granted(ask.number));
            p.linger();
            let want = if granted == "before" { "may,fills,yes,left" } else { "may,no" };
            assert_eq!(p.eval("heard.join()"), want);
            assert_eq!(p.eval(NOW), "- ", "{granted}");
            p.eval("heard.length = 0");
            p.click(300.0, 200.0);
            p.until("heard.join()", "no");
            p.linger();
            assert_eq!((p.asks(), p.eval(NOW)), (Vec::new(), "- ".to_owned()), "{granted}");
        });
    }
}

/// The frame is gone, or something else is in it, before the browser answers.
#[test]
fn an_answer_that_comes_too_late() {
    for change in ["f.remove()", "f.src = 'http://b.test/plain'"] {
        visit(&with_frame("src=http://b.test/in allow=fullscreen", "", ""), |p| {
            p.until("heard.join()", "may");
            p.click(300.0, 200.0);
            let ask = p.ask();
            p.eval(change);
            p.linger();
            p.answer(FullscreenAnswer::Granted(ask.number));
            p.linger();
            assert_eq!(p.eval(NOW), "- ", "{change}");
            assert_eq!(p.asks(), [None], "{change}: the browser does not keep it open");
        });
    }
}

#[test]
fn a_page_with_many_elements() {
    let body = format!("{BOX}<div>{}</div>", "<p><b>x</b></p>".repeat(5000));
    visit(&alone(&body), |p| {
        p.click(10.0, 10.0);
        let t = Instant::now();
        p.grant();
        println!("entered in {:?}", t.elapsed());
        assert_eq!(p.eval("a.getBoundingClientRect().height"), "400");
        let t = Instant::now();
        p.answer(FullscreenAnswer::Left);
        println!("left in {:?}", t.elapsed());
        // Many changes of the top layer, with and without an element below them.
        let raise = |p: &mut Page| {
            let t = Instant::now();
            // In parts, as each script has a budget.
            for at in (0..1000).step_by(100) {
                p.eval(&format!("window.all ??= [...document.querySelectorAll('p')].slice(0, 1000); for (const e of all.slice({at}, {at} + 100)) {{ e.popover = 'manual'; e.showPopover() }} 1"));
            }
            let took = t.elapsed();
            assert_eq!(p.eval("all.filter(e => e.matches(':popover-open')).length"), "1000");
            took
        };
        let without = raise(p);
        for at in (0..1000).step_by(100) {
            p.eval(&format!("for (const e of all.slice({at}, {at} + 100)) e.hidePopover()"));
        }
        p.eval("a.scrollIntoView()");
        p.click(10.0, 10.0);
        p.grant();
        let with = raise(p);
        println!("1000 popovers in {without:?}, and in {with:?} above an element");
        assert_eq!(p.eval("document.fullscreenElement.id"), "a");
        assert!(with < without * 2 + Duration::from_millis(500), "{with:?} and {without:?}");
    });
}

/// The page empties the frame that fills the screen, and could write its own
/// text there.
#[test]
fn an_emptied_frame_is_over() {
    let deep = "<iframe id=g allow='fullscreen *' src=http://c.test/in style='width:600px;height:400px;display:block'></iframe><script>onmessage = () => g.removeAttribute('src')</script>";
    let client = |src: &str| {
        let (inner, frame) = (INNER.to_owned(), format!("{HEAR}<iframe id=f src={src} allow=fullscreen style='width:600px;height:400px;display:block'></iframe>"));
        serve(vec![("a.test/", "", frame), ("a.test/in", "", inner.clone()), ("b.test/in", "", inner.clone()), ("c.test/in", "", inner), ("b.test/mid", "", deep.into()), ("b.test/plain", "", "x".into())])
    };
    for (src, name) in [("http://b.test/in", "a.test+b.test"), ("http://a.test/in", "a.test"), ("http://b.test/mid", "a.test+b.test+c.test")] {
        let ways = ["f.src = 'about:blank'", "f.removeAttribute('src')", "f.srcdoc = '<p>x'", "f.src = 'http://b.test/plain'", "f.remove()", "f.src = 'about:blank'; f.src = 'http://b.test/plain'", "f.contentWindow.postMessage(1, '*')"];
        for how in ways.into_iter().take(if src.ends_with("mid") { 7 } else { 6 }) {
            visit(&client(src), |p| {
                p.until("heard.join()", "may");
                p.click(300.0, 200.0);
                assert_eq!(p.grant(), name);
                p.until("heard.join()", "may,fills,yes");
                p.eval(how);
                p.linger();
                assert_eq!(p.asks(), [None], "{src} {how}");
                assert_eq!(p.eval("document.fullscreenElement === null && !document.querySelector(':fullscreen')"), "true", "{src} {how}");
            });
            // The same before the browser has answered.
            visit(&client(src), |p| {
                p.until("heard.join()", "may");
                p.click(300.0, 200.0);
                let ask = p.ask();
                p.eval(how);
                p.linger();
                p.answer(FullscreenAnswer::Granted(ask.number));
                p.linger();
                assert_eq!(p.asks().last(), Some(&None), "{src} {how}");
                assert_eq!(p.eval("document.fullscreenElement === null"), "true", "{src} {how}");
            });
        }
    }
}
