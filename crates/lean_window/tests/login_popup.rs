//! Signing in through a window of its own, as most sites do it with the account
//! of another: synthetic pages on loopback only, no real service.
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_window::input::{Key, Mods};
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 400);

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
}

impl Bench {
    fn new(page_processes: bool) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let page_program = page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into());
        let options = Options { page_processes, page_program, ..Options::default() };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake }
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Browser) -> bool) {
        let start = Instant::now();
        while !done(&mut self.b) {
            let (title, url, tabs) = (self.b.title().to_owned(), self.b.url().to_owned(), self.b.tab_count());
            assert!(start.elapsed() < Duration::from_secs(10), "waiting for: {what}; {title:?} at {url:?}, tabs {tabs:?}");
            self.step();
        }
    }

    fn titled(&mut self, title: &str) {
        self.until(title, |b| b.title() == title && b.complete() && !b.loading());
    }

    fn shop(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.titled("shop");
        self.until("settled", |b| b.settled());
    }

    fn click(&mut self) {
        self.click_at(20.0);
    }

    fn click_at(&mut self, y: f32) {
        self.b.pointer_moved(20.0, HEIGHT + y);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }
}

impl Bench {
    fn press(&mut self, key: Key) {
        self.b.key(&key, Mods::default(), Instant::now());
        self.b.key_up(&key, Mods::default());
    }

    fn write(&mut self, text: &str) {
        for c in text.chars() {
            self.press(Key::Text(c.to_string()));
        }
    }
}

/// Status line with header fields, and the body.
type Answer = (String, String);

struct Site {
    at: SocketAddr,
    running: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Site {
    fn listen() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        (listener, origin)
    }

    fn serve(listener: TcpListener, answer: impl Fn(&str) -> Answer + Send + 'static) -> Site {
        let (running, seen) = (Arc::new(AtomicBool::new(true)), Arc::new(Mutex::new(Vec::new())));
        let (on, log, at) = (running.clone(), seen.clone(), listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                if !on.load(Ordering::Acquire) {
                    break;
                }
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let (mut head, mut byte) = (Vec::new(), [0; 1]);
                while !head.ends_with(b"\r\n\r\n") && s.read(&mut byte).is_ok_and(|n| n > 0) {
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let length = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:")?.trim().parse().ok());
                let mut body = vec![0; length.unwrap_or(0)];
                let _ = s.read_exact(&mut body);
                let path = head.split_whitespace().nth(1).unwrap_or("").to_owned();
                log.lock().unwrap().push(format!("{head}{}", String::from_utf8_lossy(&body)));
                let (status, page) = answer(&path);
                if path == "/endless" {
                    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
                    let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: 9999\r\n\r\n<title>");
                    let _ = s.read(&mut byte);
                    continue;
                }
                let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
            }
        });
        Site { at, running, seen, thread: Some(thread) }
    }

    /// The request for this path, in lower case.
    fn request(&self, path: &str) -> String {
        let seen = self.seen.lock().unwrap();
        seen.iter().find(|r| r.split_whitespace().nth(1) == Some(path)).unwrap_or_else(|| panic!("no {path} in {seen:?}")).to_lowercase()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        let _ = TcpStream::connect(self.at);
        let _ = self.thread.take().map(|t| t.join());
    }
}

fn ok(page: impl Into<String>) -> Answer {
    ("200 OK".into(), page.into())
}

/// A page whose upper part is a button that runs `click`. What comes by message is in its title,
/// and so is a window that says it is closed before that.
fn shop(provider: &str, click: &str) -> String {
    format!(
        "<!doctype html><title>shop</title><style>*{{margin:0}}</style><div id=p style='height:80px'>sign in</div><script>
        let h, done = false;
        onmessage = (e) => {{
          if (done) return;
          done = true;
          document.title = e.source === h ? 'token ' + e.data.code + ' from ' + (e.origin === '{provider}' ? 'provider' : e.origin === origin ? 'own' : e.origin) : 'stranger';
        }};
        document.getElementById('p').onclick = () => {{
          try {{ {click} }} catch (e) {{ document.title = 'threw ' + e.message; done = true; }}
          if (h === null) {{ document.title = 'blocked'; done = true; }}
          setInterval(() => {{ if (!done && h.closed) {{ done = true; document.title = 'cancelled'; }} }}, 20);
        }};
        </script>"
    )
}

/// The whole way: provider, password form with POST, redirect to the site's own callback.
fn code_flow(remote: bool, coop: &'static str) {
    let (a, site) = Site::listen();
    let (b, provider) = Site::listen();
    let open = format!("h = window.open('{provider}/authorize', 'login', 'width=500,height=600'); h.focus();");
    let page = shop(&provider, &open);
    let own = Site::serve(a, move |path| match path {
        "/shop" => (format!("200 OK{coop}"), page.clone()),
        _ => ok("<title>callback</title><script>
            if (!opener) document.title = 'orphan';
            else { opener.postMessage({ code: new URLSearchParams(location.search).get('code') }, location.origin); window.close(); }
            </script>"),
    });
    let back = format!("303 See Other\r\nSet-Cookie: session=1; HttpOnly; SameSite=Lax\r\nLocation: {site}/callback?code=42");
    let other = Site::serve(b, move |path| match path {
        "/login" => (back.clone(), String::new()),
        _ => ok("<title>provider</title><form method=post action=/login><input name=user value=u><input type=password name=pass value='p w'></form>
            <script>setTimeout(() => document.forms[0].requestSubmit(), 200)</script>"),
    });
    let mut t = Bench::new(remote);
    t.shop(&format!("{site}/shop"));
    t.click();
    t.until("token", |b| b.tab_count().0 == 1 && b.title().starts_with("token") || matches!(b.title(), "cancelled" | "blocked" | "orphan") || b.title().starts_with("threw"));
    assert_eq!(t.b.title(), "token 42 from own");
    assert!(other.request("/login").ends_with("user=u&pass=p+w"));
    assert!(own.request("/callback?code=42").contains("sec-fetch-site: same-site"));
    t.b.close();
}

#[test]
fn the_opener_hears_the_callback_after_a_form_and_a_redirect() {
    for remote in [false, true] {
        code_flow(remote, "");
    }
}

/// What the guides of the providers tell a site to send, so that its popups work.
#[test]
fn a_policy_that_allows_popups_does() {
    for remote in [false, true] {
        code_flow(remote, "\r\nCross-Origin-Opener-Policy: same-origin-allow-popups");
        code_flow(remote, "\r\nCross-Origin-Opener-Policy: unsafe-none; report-to=\"x\"");
    }
}

/// Opened empty at once, for the click counts, and sent to its address when that is known.
#[test]
fn an_empty_window_can_be_sent_to_the_provider() {
    for remote in [false, true] {
        for (first, go) in [("''", "h.location.href = to"), ("'about:blank'", "h.location = to"), ("", "h.location.replace(to)")] {
            let (a, site) = Site::listen();
            let (b, provider) = Site::listen();
            let click = format!("h = window.open({first}{} 'width=500'); const to = '{provider}/authorize'; setTimeout(() => {{ {go}; }}, 200);", if first.is_empty() { "undefined, '_blank'," } else { ", 'auth'," });
            let page = shop(&provider, &click);
            let _own = Site::serve(a, move |_| ok(page.clone()));
            let _other = Site::serve(b, move |_| ok(format!("<title>provider</title><script>opener.postMessage({{ code: 7 }}, '{site}')</script>")));
            let mut t = Bench::new(remote);
            t.shop(&format!("http://{}/shop", _own.at));
            t.click();
            t.until("popup", |b| b.tab_count().0 == 2);
            t.titled("provider");
            t.b.select_tab(0, Instant::now());
            t.titled("token 7 from provider");
            t.b.close();
        }
    }
}

/// Libraries of Microsoft read the answer out of the address of the popup once it is their own.
#[test]
fn the_address_of_a_popup_is_for_its_own_origin_only() {
    for remote in [false, true] {
        let (a, site) = Site::listen();
        let (b, provider) = Site::listen();
        let click = format!("h = window.open('about:blank', 'auth', 'width=500'); h.location.assign('{provider}/authorize');
            let refused = 0;
            const look = setInterval(() => {{
              let href;
              try {{ href = h.location.href; }} catch (e) {{ refused += e.name === 'SecurityError'; return; }}
              if (href === 'about:blank') return;
              clearInterval(look);
              done = true;
              document.title = [refused > 0, href === '{site}/callback#code=9', h.location.hash].join();
              h.close();
            }}, 20);");
        let page = shop(&provider, &click);
        let _own = Site::serve(a, move |path| ok(if path == "/shop" { page.as_str() } else { "<title>callback</title>" }));
        let _other = Site::serve(b, move |_| ok(format!("<title>provider</title><script>setTimeout(() => location.replace('{site}/callback#code=9'), 2500)</script>")));
        let mut t = Bench::new(remote);
        t.shop(&format!("http://{}/shop", _own.at));
        t.click();
        t.until("answer", |b| b.tab_count().0 == 1 && b.title() != "shop");
        assert_eq!(t.b.title(), "true,true,#code=9");
        t.b.close();
    }
}

/// The oldest way: the popup of the same site has the page load again, and goes.
#[test]
fn a_popup_of_the_same_origin_moves_its_opener() {
    for remote in [false, true] {
        for (host, script, lands) in [
            (true, "opener.location.reload()", "/shop"),
            (true, "opener.location.href = '/account'", "/account"),
            (false, "try { opener.location.href = 'http://127.0.0.1:1/' } catch {}", ""),
        ] {
            let (a, site) = Site::listen();
            let (b, provider) = Site::listen();
            let end = if host { &site } else { &provider };
            let page = shop(&provider, &format!("h = window.open('{end}/done', '', 'popup')"));
            let count = Mutex::new(0);
            let done = format!("<title>done</title><script>{script}; window.close()</script>");
            let other_done = done.clone();
            let _own = Site::serve(a, move |path| match path {
                "/shop" => {
                    let mut n = count.lock().unwrap();
                    *n += 1;
                    ok(if *n == 1 { page.clone() } else { "<title>signed in</title>".into() })
                }
                "/account" => ok("<title>signed in</title>"),
                _ => ok(done.clone()),
            });
            let _other = Site::serve(b, move |_| ok(other_done.clone()));
            let mut t = Bench::new(remote);
            t.shop(&format!("{site}/shop"));
            t.click();
            t.until("closed", |b| b.tab_count().0 == 1 && !matches!(b.title(), "shop" | "done"));
            t.titled(if host { "signed in" } else { "cancelled" });
            assert_eq!(t.b.url(), format!("{site}{}", if host { lands } else { "/shop" }));
            t.b.close();
        }
    }
}

/// The opener answers at once, while the popup may not have been shown yet.
#[test]
fn a_popup_that_still_loads_gets_the_answer() {
    for remote in [false, true] {
        let (a, site) = Site::listen();
        let (b, provider) = Site::listen();
        let page = format!(
            "<!doctype html><title>shop</title><style>*{{margin:0}}</style><div style='height:80px' onclick=\"window.open('{provider}/x', 'x', 'width=300')\">x</div><script>
            onmessage = (e) => {{ if (e.data === 'hello') e.source.postMessage('welcome', e.origin); else document.title = e.data; }}</script>"
        );
        let _own = Site::serve(a, move |_| ok(page.clone()));
        let child = format!("<title>child</title><script>onmessage = (e) => {{ opener.postMessage('got ' + e.data, e.origin); close(); }}; opener.postMessage('hello', '{site}');</script>{}", "<p>text".repeat(2000));
        let _other = Site::serve(b, move |_| ok(child.clone()));
        let mut t = Bench::new(remote);
        t.shop(&format!("http://{}/shop", _own.at));
        t.click();
        t.titled("got welcome");
        t.b.close();
    }
}

/// A window with a size is one to look at. When it goes, the page that has opened it is back,
/// whatever is beside it.
#[test]
fn a_popup_comes_to_the_front_and_gives_way_to_its_opener() {
    for remote in [false, true] {
        let (a, site) = Site::listen();
        let page = shop("", "h = window.open('/child', 'x', 'width=300,height=300')");
        let _own = Site::serve(a, move |path| ok(if path == "/shop" { page.as_str() } else { "<title>child</title><script>0</script>" }));
        let mut t = Bench::new(remote);
        t.shop(&format!("{site}/shop"));
        t.b.open_tab(&format!("{site}/other"), true, Instant::now());
        t.click();
        t.until("popup", |b| b.tab_count().0 == 3);
        t.titled("child");
        t.b.eval("window.close()");
        t.until("closed", |b| b.tab_count().0 == 2);
        assert_eq!(t.b.tab_count(), (2, 0));
        t.titled("cancelled");
        t.b.close();
    }
}

/// A page on the way that isolates itself is out of reach for good, also for what follows.
#[test]
fn isolation_on_the_way_cuts_the_link() {
    for policy in ["same-origin", "same-origin-allow-popups"] {
        for remote in [false, true] {
            let (a, site) = Site::listen();
            let (b, provider) = Site::listen();
            let page = shop(&provider, &format!("h = window.open('{provider}/first', 'x', 'width=300')"));
            let _own = Site::serve(a, move |_| ok(page.clone()));
            let _other = Site::serve(b, move |path| match path {
                "/first" => ok("<title>first</title><script>setTimeout(() => location.href = '/second', 100)</script>"),
                "/second" => (format!("200 OK\r\nCross-Origin-Opener-Policy: {policy}"), "<title>second</title><script>setTimeout(() => location.href = '/third', 100)</script>".into()),
                _ => ok("<script>document.title = opener === null ? 'alone' : 'linked'</script>"),
            });
            let mut t = Bench::new(remote);
            t.shop(&format!("{site}/shop"));
            t.click();
            t.titled("alone");
            t.b.select_tab(0, Instant::now());
            t.titled("cancelled");
            t.b.close();
        }
    }
}

/// A page that has begun to arrive and is stopped leaves the popup with the one it had.
#[test]
fn a_page_that_is_stopped_leaves_the_link() {
    for remote in [false, true] {
        let (a, site) = Site::listen();
        let (b, provider) = Site::listen();
        let page = shop(&provider, &format!("h = window.open('{provider}/form', 'x', 'width=300')"));
        let _own = Site::serve(a, move |_| ok(page.clone()));
        let _other = Site::serve(b, move |_| ok("<title>form</title><script>0</script>"));
        let mut t = Bench::new(remote);
        t.shop(&format!("{site}/shop"));
        t.click();
        t.until("popup", |b| b.tab_count().0 == 2);
        t.titled("form");
        t.b.eval("location.href = '/endless'");
        t.until("on its way", |b| b.loading());
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(500) {
            t.step();
        }
        assert!(t.b.loading());
        t.b.stop();
        t.b.eval(&format!("opener.postMessage({{ code: 3 }}, '{site}')"));
        t.b.select_tab(0, Instant::now());
        t.titled("token 3 from provider");
        t.b.close();
    }
}

impl Bench {
    fn wait(&mut self, millis: u64) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(millis) {
            self.step();
        }
    }

    /// The page shown in this tab goes to one that arrives and never ends.
    fn lead_on(&mut self, tab: usize) {
        self.b.select_tab(tab, Instant::now());
        self.b.eval("location.href = '/endless'");
        self.until("on its way", |b| b.loading());
        self.wait(500);
        assert!(self.b.loading());
    }
}

/// What ends the link while a page is on its way in one of the two windows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// The user enters an address at the opener, where the page is on its way.
    AtOpener,
    /// The same, with the page on its way in the popup.
    AtOpenerOfBusyPopup,
    /// The user enters an address at the popup, where the page is on its way.
    AtPopup,
    /// The page on its way in the popup isolates itself.
    PopupIsolated,
    /// The same with a policy that allows popups.
    PopupAllowsPopups,
    /// The page on its way at the opener does.
    OpenerIsolated,
}

/// Nothing comes of the load, so both documents stay. They are strangers nevertheless. Returns what
/// went wrong.
fn strangers(end: End, remote: bool, empty: bool) -> Vec<String> {
    let (a, site) = Site::listen();
    let (b, provider) = Site::listen();
    let page = format!(
        "<!doctype html><title>shop</title><style>*{{margin:0}}</style><div style='height:80px' onclick=\"h = window.open('{provider}/form', 'x', 'width=300')\">x</div>
        <script>let h; onmessage = (e) => {{ document.title = 'shop heard ' + e.data; }}</script>"
    );
    let form = "<title>form</title><script>const kept = opener; onmessage = (e) => { document.title = 'form heard ' + e.data; }</script>";
    let serve = |listener, page: String, isolated: Option<&'static str>| {
        Site::serve(listener, move |path| match path {
            "/none" => ("204 No Content".into(), String::new()),
            "/endless" if isolated.is_some() => (format!("200 OK\r\nCross-Origin-Opener-Policy: {}", isolated.unwrap_or("")), String::new()),
            _ => ok(page.clone()),
        })
    };
    let _own = serve(a, page, (end == End::OpenerIsolated).then_some("same-origin"));
    let _other = serve(b, form.into(), match end {
        End::PopupIsolated => Some("same-origin"),
        End::PopupAllowsPopups => Some("same-origin-allow-popups"),
        _ => None,
    });
    let mut t = Bench::new(remote);
    t.shop(&format!("{site}/shop"));
    t.click();
    t.until("popup", |b| b.tab_count().0 == 2);
    t.titled("form");
    // They hear each other before.
    t.b.eval(&format!("kept.postMessage('hello', '{site}')"));
    t.b.select_tab(0, Instant::now());
    t.titled("shop heard hello");
    t.b.eval("document.title = 'shop'");
    t.titled("shop");

    let busy = usize::from(!matches!(end, End::AtOpener | End::OpenerIsolated));
    t.lead_on(busy);
    let typed = match end {
        End::AtOpener | End::AtOpenerOfBusyPopup => Some((0, &site)),
        End::AtPopup => Some((1, &provider)),
        End::PopupIsolated | End::PopupAllowsPopups | End::OpenerIsolated => None,
    };
    let (tab, origin) = typed.unwrap_or((busy, if busy == 0 { &site } else { &provider }));
    t.b.select_tab(tab, Instant::now());
    match (typed.is_some(), empty) {
        (true, true) => t.b.navigate(&format!("{origin}/none"), Instant::now()),
        (true, false) => {
            t.b.navigate(&format!("{origin}/endless"), Instant::now());
            t.wait(500);
            t.b.stop();
        }
        (false, true) => t.b.eval("location.href = '/none'"),
        (false, false) => t.b.stop(),
    }
    t.until("nothing came", |b| !b.loading());
    if tab != busy {
        t.b.select_tab(busy, Instant::now());
        t.b.stop();
    }

    let mut wrong = Vec::new();
    let mut look = |t: &mut Bench, tab: usize, script: String, heard: &str, want: &str| {
        t.b.select_tab(tab, Instant::now());
        t.b.eval(&script);
        t.until("an answer", |b| b.title().starts_with("is "));
        if t.b.title() != want {
            wrong.push(format!("{end:?} remote={remote} empty={empty}: {} instead of {want}", t.b.title()));
        }
        // What was sent is to be heard over there, or not.
        t.b.select_tab(1 - tab, Instant::now());
        t.wait(300);
        if t.b.title().contains("heard") {
            wrong.push(format!("{end:?} remote={remote} empty={empty}: {heard} {:?}", t.b.title()));
        }
    };
    look(&mut t, 1, format!("kept.postMessage('leak', '{site}'); document.title = opener === null ? 'is alone' : 'is linked'"), "opener", "is alone");
    look(&mut t, 0, format!("h.postMessage('leak', '{provider}'); document.title = h.closed ? 'is closed' : 'is open'"), "popup", "is closed");
    t.b.close();
    wrong
}

fn stays_cut(end: End) {
    let mut wrong = Vec::new();
    for remote in [false, true] {
        for empty in [false, true] {
            wrong.extend(strangers(end, remote, empty));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn an_address_at_a_busy_opener_ends_the_link_for_good() {
    stays_cut(End::AtOpener);
}

#[test]
fn an_address_at_the_opener_ends_the_link_of_a_busy_popup_for_good() {
    stays_cut(End::AtOpenerOfBusyPopup);
}

#[test]
fn an_address_at_a_busy_popup_ends_the_link_for_good() {
    stays_cut(End::AtPopup);
}

#[test]
fn isolation_of_a_popup_that_is_given_up_ends_the_link_for_good() {
    stays_cut(End::PopupIsolated);
}

#[test]
fn isolation_of_an_opener_that_is_given_up_ends_the_link_for_good() {
    stays_cut(End::OpenerIsolated);
}

/// A page that allows popups but wants no opener, with a popup that signs in, leads on to a page
/// that arrives with `policy`, at the other origin if `away`. Nothing comes of it: it is stopped, or
/// gives way to an empty answer. Returns what is wrong if the popup is then not linked as `kept` says.
fn given_up(shown: &str, policy: &str, away: bool, remote: bool, empty: bool, kept: bool) -> Option<String> {
    let (a, site) = Site::listen();
    let (b, provider) = Site::listen();
    let page = format!(
        "<!doctype html><title>shop</title><style>*{{margin:0}}</style><div style='height:80px' onclick=\"h = window.open('{provider}/form', 'x', 'width=300')\">x</div>
        <script>let h; onmessage = (e) => {{ document.title = 'shop heard ' + e.data; }}</script>"
    );
    let form = "<title>form</title><script>const kept = opener; onmessage = (e) => { document.title = 'form heard ' + e.data; }</script>";
    let serve = |listener, page: String, shown: &str| {
        let (shown, policy) = (shown.to_owned(), policy.to_owned());
        Site::serve(listener, move |path| match path {
            "/none" => ("204 No Content".into(), String::new()),
            "/endless" => (format!("200 OK\r\nCross-Origin-Opener-Policy: {policy}"), String::new()),
            _ => (format!("200 OK\r\nCross-Origin-Opener-Policy: {shown}"), page.clone()),
        })
    };
    let _own = serve(a, page, shown);
    let _other = serve(b, form.into(), "unsafe-none");
    let mut t = Bench::new(remote);
    t.shop(&format!("{site}/shop"));
    t.click();
    t.until("popup", |b| b.tab_count().0 == 2);
    t.titled("form");
    t.b.select_tab(0, Instant::now());
    t.b.eval(&format!("location.href = '{}/endless'", if away { &provider } else { &site }));
    t.until("on its way", |b| b.loading());
    t.wait(500);
    assert!(t.b.loading());
    if empty {
        t.b.eval("location.href = '/none'");
    } else {
        t.b.stop();
    }
    t.until("nothing came", |b| !b.loading());

    t.b.eval(&format!("h.postMessage('hello', '{provider}'); document.title = h.closed ? 'is closed' : 'is open'"));
    t.until("an answer", |b| b.title().starts_with("is "));
    let open = t.b.title().to_owned();
    t.b.select_tab(1, Instant::now());
    t.wait(300);
    let popup = t.b.title().to_owned();
    t.b.eval(&format!("kept.postMessage('token', '{site}'); document.title = opener === null ? 'is alone' : 'is linked'"));
    t.until("an answer", |b| b.title().starts_with("is "));
    let linked = t.b.title().to_owned();
    t.b.select_tab(0, Instant::now());
    t.wait(300);
    let found = [open.as_str(), &popup, &linked, t.b.title()].join(", ");
    t.b.close();
    let want = if kept { "is open, form heard hello, is linked, shop heard token" } else { "is closed, form, is alone, is closed" };
    (found != want).then(|| format!("{shown} to {policy} away={away} remote={remote} empty={empty}: {found}"))
}

fn all_given_up(cases: &[(&str, &str, bool)], kept: bool) {
    let mut wrong = Vec::new();
    for (shown, policy, away) in cases {
        for (remote, empty) in [(false, false), (false, true), (true, false), (true, true)] {
            wrong.extend(given_up(shown, policy, *away, remote, empty, kept));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// `same-origin-allow-popups` is about who has opened the page, not about what it has opened.
#[test]
fn a_page_that_allows_popups_keeps_its_own_if_the_next_is_given_up() {
    all_given_up(&["same-origin-allow-popups", "noopener-allow-popups"].map(|p| (p, p, false)), true);
}

/// Another policy or another origin is isolation, whatever the page itself allows.
#[test]
fn isolation_after_a_page_that_allows_popups_ends_its_links() {
    let allows = "same-origin-allow-popups";
    all_given_up(&[(allows, "same-origin", false), (allows, allows, true), ("unsafe-none", allows, false)], false);
}

/// A page that says nothing of openers does not share popups with one that does.
#[test]
fn giving_up_the_policy_that_allows_popups_ends_its_links() {
    let allows = "same-origin-allow-popups";
    all_given_up(&[(allows, "unsafe-none", false), (allows, "unsafe-none", true)], false);
}

/// Both allow popups, but they are two policies.
#[test]
fn the_two_policies_that_allow_popups_are_not_the_same() {
    let (allows, never) = ("same-origin-allow-popups", "noopener-allow-popups");
    all_given_up(&[(allows, never, false), (never, allows, false), (never, "unsafe-none", false)], false);
}

/// The page keeps the popups of its own, but not who has opened it.
#[test]
fn a_popup_that_allows_popups_loses_its_opener_also_if_it_is_given_up() {
    stays_cut(End::PopupAllowsPopups);
}

/// Without a popup: typed in, Enter in the password, and either the form goes to another origin and
/// comes back over redirects, or script sends it, as pages do that keep the fields in their state.
#[test]
fn a_typed_login_arrives_and_its_cookies_come_back() {
    for remote in [false, true] {
        for script in [false, true] {
            let (a, site) = Site::listen();
            let (b, provider) = Site::listen();
            let handler = if script {
                format!("const state = {{}};
                    for (const i of document.querySelectorAll('input')) i.addEventListener('input', (e) => {{ state[e.target.name] = e.target.value; }});
                    document.forms[0].addEventListener('submit', async (e) => {{
                      e.preventDefault();
                      const r = await fetch('/session', {{ method: 'POST', credentials: 'include', headers: {{ 'content-type': 'application/json' }}, body: JSON.stringify(state) }});
                      if ((await r.json()).ok) location.assign('/home');
                    }});")
            } else {
                "0".into()
            };
            let page = format!("<!doctype html><title>shop</title><style>*{{margin:0}}input{{display:block;height:40px;width:300px}}</style>
                <form method=post action='{provider}/login'><input name=user type=email autocomplete=username><input name=pass type=password autocomplete=current-password><button>go</button></form><script>{handler}</script>");
            let own = Site::serve(a, move |path| match path {
                "/shop" => ("200 OK\r\nSet-Cookie: csrf=c; Path=/; SameSite=Strict".into(), page.clone()),
                "/session" => ("200 OK\r\nSet-Cookie: sid=s; Path=/; HttpOnly; SameSite=Lax".into(), "{\"ok\":true}".into()),
                "/callback" => ("302 Found\r\nSet-Cookie: sid=s; Path=/; HttpOnly; SameSite=Lax\r\nLocation: /home".into(), String::new()),
                _ => ok("<title>home</title>"),
            });
            let back = format!("303 See Other\r\nLocation: {site}/callback");
            let other = Site::serve(b, move |_| (back.clone(), String::new()));
            let mut t = Bench::new(remote);
            t.shop(&format!("{site}/shop"));
            t.click_at(20.0);
            t.write("me@a.test");
            t.press(Key::Tab);
            t.write("p&w");
            t.press(Key::Enter);
            t.titled("home");
            let home = own.request("/home");
            assert!(home.contains("sid=s") && home.contains("csrf=c"), "{home}");
            if script {
                let sent = own.request("/session");
                assert!(sent.contains("cookie: csrf=c") && sent.contains(&format!("origin: {site}")), "{sent}");
                assert!(sent.ends_with("{\"user\":\"me@a.test\",\"pass\":\"p&w\"}"), "{sent}");
            } else {
                let sent = other.request("/login");
                assert!(sent.contains(&format!("origin: {site}")) && sent.ends_with("user=me%40a.test&pass=p%26w"), "{sent}");
            }
            t.b.close();
        }
    }
}
