//! Pages that script has made: a tab is led to a `blob:` URL.
//!
//! All hosts end in `.test` and lead to one local server.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{Client, ClientConfig};
use lean_shell::session::{Arrived, Cancel, Command, Mods, MouseKind, Navigation, PageSession, Reply, SessionOptions, Update};
use lean_shell::Viewport;

/// Serves `page` with these headers at every path.
fn serve(page: &str, headers: &str) -> Arc<Client> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let answer = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncache-control: no-store\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{page}",
        page.len()
    );
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut got, mut chunk) = (Vec::new(), [0u8; 2048]);
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    let client = Client::new(ClientConfig {
        cache_budget_bytes: 0,
        test_resolver: Some(Arc::new(move |host, _| host.ends_with(".test").then(|| vec![addr]))),
        ..ClientConfig::default()
    });
    Arc::new(client)
}

fn options() -> SessionOptions {
    let mut options = SessionOptions::default();
    options.load.viewport = Viewport { width: 600.0, height: 400.0, device_pixel_ratio: 1.0 };
    options
}

struct Page<'a> {
    s: PageSession<'a>,
    updates: Vec<Update>,
}

fn visit<R>(client: &Arc<Client>, to: &Navigation, f: impl FnOnce(&mut Page) -> R) -> R {
    let mut arrived = Arrived::fetch(client, to, options()).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut page = Page { s, updates: Vec::new() };
    page.live(50);
    let result = f(&mut page);
    page.s.close();
    result
}

impl Page<'_> {
    fn live(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        loop {
            let now = Instant::now();
            if self.s.wants_animation() {
                self.s.animate();
            }
            if self.s.wake_at(now).is_some_and(|t| t <= now) {
                self.s.run(now);
            }
            self.s.refresh();
            self.updates.extend(self.s.take_updates());
            if now >= end {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn eval(&mut self, js: &str) -> String {
        self.s.command(Command::Eval(js.into()), Instant::now());
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            self.live(1);
            if let Some(at) = self.updates.iter().rposition(|u| matches!(u, Update::Evaluated(_))) {
                let Update::Evaluated(result) = self.updates.remove(at) else { unreachable!() };
                return result.unwrap_or_else(|e| panic!("{js}: {e}"));
            }
            assert!(Instant::now() < end, "no answer to {js}");
        }
    }

    /// How often a page, which may be one without scripts, has this text.
    fn count(&mut self, text: &str) -> usize {
        self.s.command(Command::Find(text.into()), Instant::now());
        self.live(300);
        self.updates.iter().rev().find_map(|u| if let Update::Found(f) = u { Some(f.count) } else { None }).unwrap()
    }

    fn click(&mut self) {
        for kind in [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)] {
            self.s.command(Command::Mouse { kind, point: (20.0, 20.0), mods: Mods::default() }, Instant::now());
        }
        self.live(100);
    }

    /// Where the page has led, and whether in a new tab.
    fn led(&mut self) -> Option<(Navigation, bool)> {
        self.live(20);
        std::mem::take(&mut self.updates).into_iter().find_map(|u| match u {
            Update::Navigate { to, new_tab, .. } => Some((to, new_tab)),
            _ => None,
        })
    }
}

/// A box to click that does this.
fn does(js: &str) -> String {
    format!("<body style='margin:0'><div id=go style='height:100px'>go</div><script>
        const make = (text, type = 'text/html') => URL.createObjectURL(new Blob([text], {{ type }}));
        go.onclick = () => {{ {js} }}</script>")
}

const MADE: &str = "<title>made</title><p id=p>bill</p><script>window.ran = 1</script>";

/// What the page leads to after a click.
fn after_click(js: &str, headers: &str) -> (Arc<Client>, Option<(Navigation, bool)>) {
    let client = serve(&does(&js.replace("MADE", &format!("`{}`", MADE.replace("</script>", "<\\/script>")))), headers);
    let led = visit(&client, &Navigation::to("http://a.test/shop"), |p| {
        p.click();
        p.led()
    });
    (client, led)
}

#[test]
fn every_way_leads_to_what_was_made() {
    let ways = [
        ("location = make(MADE)", false),
        ("const u = make(MADE); location.assign(u); URL.revokeObjectURL(u)", false),
        ("const u = make(MADE); window.open(u); URL.revokeObjectURL(u)", true),
        ("const a = document.createElement('a'); a.href = make(MADE); a.click(); URL.revokeObjectURL(a.href)", false),
        ("const a = document.createElement('a'); a.href = make(MADE); a.target = '_blank'; a.click(); URL.revokeObjectURL(a.href)", true),
    ];
    for (js, in_new_tab) in ways {
        let (client, led) = after_click(js, "");
        let (to, new_tab) = led.unwrap_or_else(|| panic!("nowhere: {js}"));
        assert_eq!(new_tab, in_new_tab, "{js}");
        assert!(to.url.starts_with("blob:http://a.test/"), "{js}: {}", to.url);
        // Twice, as when it is loaded again.
        for _ in 0..2 {
            visit(&client, &to, |p| {
                assert_eq!(p.eval("p.textContent + ran + origin + (location.href === document.URL)"), "bill1http://a.testtrue", "{js}");
                assert_eq!(p.eval("location.href"), to.url);
                // It is at this address, and nowhere else.
                assert_eq!(p.eval("try { history.pushState(0, '', 'http://a.test/bank'); 'moved' } catch (e) { e.name }"), "SecurityError");
            });
        }
    }
}

#[test]
fn an_address_alone_leads_nowhere() {
    let (client, led) = after_click("location = make(MADE)", "");
    let (to, _) = led.unwrap();
    assert!(Arrived::fetch(&client, &Navigation::to(to.url.clone()), options()).is_err());
    // Nor does what was made count for another address.
    let other = Navigation { url: "blob:http://bank.test/1".into(), ..to };
    assert!(Arrived::fetch(&client, &other, options()).is_err());
    let (_, led) = after_click("location = 'blob:http://bank.test/1'", "");
    assert!(led.is_none(), "{led:?}");
    let (_, led) = after_click("const u = make(MADE); URL.revokeObjectURL(u); location = u", "");
    assert!(led.is_none(), "{led:?}");
}

#[test]
fn a_window_needs_a_click() {
    let client = serve(&does(""), "");
    visit(&client, &Navigation::to("http://a.test/"), |p| {
        p.eval("window.open(make('x')); 0");
        assert!(p.led().is_none());
    });
}

#[test]
fn the_rules_of_the_maker_hold() {
    let policy = "content-security-policy: script-src 'unsafe-inline'; img-src 'none'\r\nreferrer-policy: no-referrer\r\n";
    let (client, led) = after_click("location = make('<p id=p>x</p><img src=/a.png onerror=\"window.bad = 1\">')", policy);
    visit(&client, &led.unwrap().0, |p| {
        assert_eq!(p.eval("try { eval('1') } catch (e) { e.name }"), "EvalError");
    });
    // Its origin stays one like no other.
    let boxed = "content-security-policy: sandbox allow-scripts\r\n";
    let (client, led) = after_click("location = make('<p id=p>x</p><script>0<\\/script>')", boxed);
    let (to, _) = led.unwrap();
    visit(&client, &to, |p| {
        assert_eq!(p.eval("origin"), "null");
        assert_eq!(p.eval("try { localStorage.length; 'open' } catch (e) { e.name }"), "SecurityError");
    });
    let (_, led) = after_click("window.open(make('x'))", boxed);
    assert!(led.is_none(), "without allow-popups");
}

#[test]
fn text_and_pictures_are_shown_and_other_files_are_saved() {
    let (client, led) = after_click("location = make('<b>1</b>', 'text/plain;charset=utf-8')", "");
    visit(&client, &led.unwrap().0, |p| assert_eq!(p.count("<b>1</b>"), 1));
    let picture = "location = URL.createObjectURL(new Blob([Uint8Array.from(atob('R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7'), c => c.charCodeAt(0))], { type: 'image/gif' }))";
    let (client, led) = after_click(picture, "");
    visit(&client, &led.unwrap().0, |p| {
        // Nothing of it is read as text.
        assert_eq!(p.count("GIF89a"), 0);
        let size = p.s.paint(|layout, _, _| layout.content_size().height).unwrap();
        assert!(size > 0.0);
    });
    let (client, led) = after_click("window.open(make('PK', 'application/zip'))", "");
    match Arrived::ask(&client, &led.unwrap().0, options(), lean_net::CancelHandle::new()).unwrap() {
        Reply::File(file) => assert!(file.name().ends_with(".zip"), "{}", file.name()),
        _ => panic!("not a file"),
    }
}

#[test]
fn a_place_in_it_is_no_load() {
    let (client, led) = after_click("location = make('<a id=a href=\"#p\" style=\"display:block;height:50px\">x</a><p id=p>x</p><script>0<\\/script>')", "");
    let (to, _) = led.unwrap();
    visit(&client, &to, |p| {
        p.eval("a.click(); 0");
        p.live(20);
        assert_eq!(p.eval("location.hash"), "#p");
        p.eval("location.hash = 'q'; 0");
        assert!(p.led().is_none());
        assert_eq!(p.eval("location.href"), format!("{}#q", to.url));
    });
}
