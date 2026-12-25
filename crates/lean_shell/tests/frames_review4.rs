//! Fourth review: what a frame is led to belongs to an entry of its history and
//! to a document, and both can be gone by the time that somebody looks.
//!
//! All hosts end in `.test` and lead to one local server.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::{Client, ClientConfig};
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions, Update};
use lean_shell::Viewport;

/// What the server was asked for, as `host/path`.
type Asked = Arc<Mutex<Vec<String>>>;

/// A document that does what it is told, and tells the page who it is.
const OBEYS: &str = "<script>const tell = (t) => top.postMessage(location.pathname + ' ' + t, '*');
    onmessage = (e) => { try { eval(e.data) } catch (x) { tell('threw ' + x) } }; tell('here')</script>";
const HEAR: &str = "<script>const heard = []; onmessage = (e) => heard.push(e.origin + ' ' + e.data)</script>";

/// Serves `page` at `/`, and a document that [`OBEYS`] at any other path.
fn serve(page: &str) -> (Arc<Client>, Asked) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (asked, page) = (Asked::default(), Arc::new(page.to_owned()));
    let log = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (log, page) = (log.clone(), page.clone());
            std::thread::spawn(move || {
                let (mut buf, mut chunk) = (Vec::new(), [0u8; 2048]);
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&buf).into_owned();
                let path = head.split(' ').nth(1).unwrap_or("/").to_owned();
                let host = head.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case("host"));
                log.lock().unwrap().push(format!("{}{path}", host.map_or("", |h| h.1.trim())));
                let (status, extra, body) = match path.as_str() {
                    "/" => ("200 OK", "", page.as_str()),
                    _ => ("200 OK", "", OBEYS),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-type: text/html\r\ncache-control: no-store\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    let client = Client::new(ClientConfig {
        cache_budget_bytes: 0,
        test_resolver: Some(Arc::new(move |host, _| host.ends_with(".test").then(|| vec![addr]))),
        ..ClientConfig::default()
    });
    (Arc::new(client), asked)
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
    page.live(50);
    f(&mut page);
    page.s.close();
}

impl Page<'_> {
    /// Runs the page for some time.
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

    /// Asks until the answer is `want`, as frames have threads of their own.
    fn until(&mut self, js: &str, want: &str) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let got = self.eval(js);
            if got == want {
                return;
            }
            assert!(Instant::now() < end, "{js}: {got} instead of {want}");
            self.live(5);
        }
    }

    /// Has the document in the frame `f` run something.
    fn say(&mut self, js: &str) {
        self.eval(&format!("f.contentWindow.postMessage({js:?}, '*'); 0"));
    }
}

fn framed(attrs: &str) -> String {
    format!("{HEAR}<iframe id=f {attrs} style='width:300px;height:200px'></iframe>")
}

// ----- entries of the history -----

/// `history.forward()` is asked for, and `pushState` takes that entry out of the
/// history before the page around has seen to it. What is in its place then is
/// something else.
#[test]
fn an_entry_that_is_gone_before_it_was_granted() {
    const FORWARD: [&str; 2] = [
        "history.forward(); history.pushState(0, '', '/pushed')",
        "history.forward(); setTimeout(() => history.pushState(0, '', '/pushed'), 30)",
    ];
    for (host, how) in ["a.test", "b.test"].into_iter().flat_map(|h| FORWARD.map(|f| (h, f))) {
        let (client, asked) = serve(&framed(&format!("src=http://{host}/old")));
        visit(&client, |p| {
            p.until("heard.join(';')", &format!("http://{host} /old here"));
            p.say("location = '/next'");
            p.until("heard.at(-1)", &format!("http://{host} /next here"));
            p.say("history.back()");
            p.until("heard.at(-1)", &format!("http://{host} /old here"));
            asked.lock().unwrap().clear();
            // The page around is busy, so it grants late.
            let busy = "setTimeout(() => { const end = performance.now() + 300; while (performance.now() < end); })";
            p.eval(&format!("heard.length = 0; f.contentWindow.postMessage({how:?}, '*'); {busy}; 0"));
            p.live(1000);
            p.say("tell('is')");
            p.until("heard.at(-1)", &format!("http://{host} /pushed is"));
            if how == FORWARD[0] {
                assert_eq!((p.eval("heard.length"), asked.lock().unwrap().len()), ("1".to_owned(), 0), "{host}");
            }
            // The entry before is still there.
            p.say("onpopstate = () => tell('back'); history.back()");
            p.until("heard.at(-1)", &format!("http://{host} /old back"));
        });
    }
}
