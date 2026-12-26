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
use lean_shell::{LoadOptions, PageLoader, Viewport};

/// What the server was asked for, as `host/path`.
type Asked = Arc<Mutex<Vec<String>>>;

/// A document that does what it is told, and tells the page who it is.
const OBEYS: &str = "<script>const tell = (t) => top.postMessage(location.pathname + ' ' + t, '*');
    onmessage = (e) => { try { eval(e.data) } catch (x) { tell('threw ' + x) } }; tell('here')</script>";
/// A policy that a document sets for itself.
const META: &str = "<meta http-equiv=content-security-policy content=\"connect-src 'none'\">";
/// A worker that makes documents of what it is sent, and says where they are.
const MAKES: &str = "onmessage = (e) => postMessage(URL.createObjectURL(new Blob([e.data], { type: 'text/html' })))";
const HEAR: &str = "<script>const heard = []; onmessage = (e) => heard.push(e.origin + ' ' + e.data)</script>";

/// Serves `page` at `/`, something that may not be framed at `/refuses`, a
/// document that may not connect to anything at `/strict` and `/meta`, and one that
/// [`OBEYS`] at any other path, as that does too. The scripts are for workers.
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
                let meta = format!("{META}{OBEYS}");
                let (status, extra, body) = match path.as_str() {
                    "/" => ("200 OK", "", page.as_str()),
                    "/strict" => ("200 OK", "content-security-policy: connect-src 'none'\r\n", OBEYS),
                    "/meta" => ("200 OK", "", meta.as_str()),
                    "/free.js" => ("200 OK", "", MAKES),
                    "/strict.js" => ("200 OK", "content-security-policy: connect-src 'none'\r\n", MAKES),
                    "/other.js" => ("200 OK", "content-security-policy: img-src 'none'\r\n", MAKES),
                    "/refuses" => ("200 OK", "x-frame-options: DENY\r\n", OBEYS),
                    _ => ("200 OK", "", OBEYS),
                };
                let kind = if path.ends_with(".js") { "javascript" } else { "html" };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-type: text/{kind}\r\ncache-control: no-store\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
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
    visit_at(client, "http://a.test/", f);
}

fn visit_at(client: &Arc<Client>, url: &str, f: impl FnOnce(&mut Page)) {
    let mut options = SessionOptions::default();
    options.load.viewport = Viewport { width: 600.0, height: 400.0, device_pixel_ratio: 1.0 };
    let mut arrived = Arrived::fetch(client, &Navigation::to(url), options).unwrap();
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

// ----- documents that are gone -----

/// The page empties a frame while script of the document in it, or of one in
/// that, still runs, or says its last words. Whatever that asks for then, the
/// frame stays empty, and belongs to the page.
#[test]
fn a_document_that_was_removed_does_not_come_back() {
    // `/inner` obeys as well, and tells who it is once it is there.
    const INNER: &str = "const i = document.createElement('iframe'); i.src = '/inner'; document.body.append(i);
        onmessage = () => i.contentWindow.postMessage(`for (;;) parent.location = '/again?' + Math.random()`, '*')";
    let ways = [
        ("", "for (;;) location = '/again?' + Math.random()"),
        ("", "for (;;) location.replace('/again?' + Math.random())"),
        ("", "location = '/again'; for (;;);"),
        ("", "addEventListener('pagehide', () => { location = '/again' }); tell('set')"),
        ("sandbox=allow-scripts", "for (;;) location = '/again?' + Math.random()"),
        (INNER, "go"),
    ];
    for (before, how) in ways {
        for host in ["b.test", "a.test"] {
            // Script of a guest runs on the thread of the page, which would wait
            // for it.
            let boxed = before.starts_with("sandbox");
            if host == "a.test" && how.contains("for") && !boxed || host == "a.test" && how == "go" {
                continue;
            }
            for empty in ["f.src = 'about:blank'", "f.removeAttribute('src')"] {
                let what = format!("{host} {before} / {how} / {empty}");
                let (client, asked) = serve(&framed(&format!("{} src=http://{host}/old", if boxed { before } else { "" })));
                visit(&client, |p| {
                    p.until("heard.length", "1");
                    if before == INNER {
                        p.say(before);
                        p.until("heard.at(-1)", &format!("http://{host} /inner here"));
                    }
                    p.say(how);
                    p.live(150);
                    // What is loaded from now on is not in a sandbox, or the empty
                    // document would have an origin of its own.
                    p.eval(&format!("f.removeAttribute('sandbox'); {empty}; 0"));
                    p.until("f.contentDocument ? 'mine' : 'not mine'", "mine");
                    // What was asked for before that may have been sent for.
                    asked.lock().unwrap().clear();
                    p.eval("heard.length = 0; f.contentDocument.body.append('mine'); 0");
                    p.live(700);
                    assert_eq!(p.eval("f.contentDocument ? f.contentDocument.body.textContent : 'not mine'"), "mine", "{what}");
                    assert_eq!((p.eval("heard.join(';')"), asked.lock().unwrap().join(" ")), (String::new(), String::new()), "{what}");
                });
            }
        }
    }
}

/// As long as it is there, its word counts, also against the page if it comes
/// later.
#[test]
fn a_document_that_is_there_leads_its_frame() {
    for host in ["a.test", "b.test"] {
        let (client, _) = serve(&framed(&format!("src=http://{host}/old")));
        visit(&client, |p| {
            p.until("heard.at(-1)", &format!("http://{host} /old here"));
            p.eval("f.contentWindow.location = 'http://b.test/page'; 0");
            p.until("heard.at(-1)", "http://b.test /page here");
            p.say("location = '/own'");
            p.until("heard.at(-1)", "http://b.test /own here");
            p.say("const i = document.createElement('iframe'); i.src = '/inner'; document.body.append(i)");
            p.until("heard.at(-1)", "http://b.test /inner here");
            p.eval("f.contentWindow[0].postMessage(`parent.location = '/up'`, '*'); 0");
            p.until("heard.at(-1)", "http://b.test /up here");
        });
    }
}

// ----- frames that show nothing -----

/// What could not be loaded has the origin of nobody, neither its own nor that
/// of the document that was there before.
#[test]
fn a_frame_that_failed_has_no_origin() {
    for host in ["a.test", "b.test"] {
        let (client, _) = serve(&framed(&format!("onload='window.loads = (window.loads ?? 0) + 1' src=http://{host}/refuses")));
        visit(&client, |p| {
            p.until("window.loads", "1");
            p.until("String(f.contentDocument)", "null");
            p.eval(&format!("f.src = 'http://{host}/old'; 0"));
            p.until("heard.join(';')", &format!("http://{host} /old here"));
            p.until("window.loads", "2");
            p.until("String(f.contentDocument === null)", if host == "a.test" { "false" } else { "true" });
            p.eval(&format!("f.src = 'http://{host}/refuses'; 0"));
            p.until("window.loads", "3");
            p.until("String(f.contentDocument)", "null");
            // It is no dead end.
            p.eval(&format!("heard.length = 0; f.src = 'http://{host}/new'; 0"));
            p.until("heard.join(';')", &format!("http://{host} /new here"));
            // An empty one belongs to the page.
            p.eval("f.src = 'about:blank'; 0");
            p.until("f.contentDocument?.URL", "about:blank");
        });
    }
}

/// Letters to a frame that shows nothing are lost, and a page that has written
/// some still comes to rest.
#[test]
fn nobody_waits_for_letters_to_a_frame_that_failed() {
    let page = "<!doctype html><script>let asked = false;
        onmessage = () => { if (!asked) { asked = true; f.src = 'http://b.test/refuses' } };
        const loaded = () => { for (let i = 0; asked && i < 9; i++) f.contentWindow.postMessage('0', '*') }</script>
        <iframe id=f onload=loaded() src=http://b.test/old width=100 height=100></iframe>";
    let (client, asked) = serve(page);
    let mut options = LoadOptions::default();
    options.scripts.budget = Duration::from_secs(12);
    let began = Instant::now();
    PageLoader::with_client(client).load("http://a.test/", &options).unwrap();
    assert!(asked.lock().unwrap().iter().any(|u| u == "b.test/refuses"));
    assert!(began.elapsed() < Duration::from_secs(8), "{:?}", began.elapsed());
}

// ----- blobs -----

/// What a frame makes for itself. It obeys too, and tells whose it is and
/// whether the page is within its reach.
const MADE: &str = "<script>const tell = (t) => top.postMessage('blob ' + t, '*');
    onmessage = (e) => { try { eval(e.data) } catch (x) { tell('threw ' + x) } };
    let reach; try { reach = top.document.URL } catch (e) { reach = e.name }
    tell([origin, location.protocol, reach].join(' '))</script>";

/// Leads the document it runs in to a blob with this text.
fn to_blob(text: &str) -> String {
    format!("location = URL.createObjectURL(new Blob([{text:?}], {{ type: 'text/html' }}))")
}

/// By the standard, the document has the origin of the one that has made the
/// URL, and not that of the page around the frame. It can be loaded again as
/// long as it is in the history.
#[test]
fn a_frame_leads_itself_to_its_own_blob() {
    let boxed = "sandbox=allow-scripts";
    for (attrs, host, origin, reach) in [
        ("", "b.test", "http://b.test", "SecurityError"),
        ("", "a.test", "http://a.test", "http://a.test/"),
        (boxed, "b.test", "null", "SecurityError"),
        (boxed, "a.test", "null", "SecurityError"),
    ] {
        let (client, _) = serve(&framed(&format!("{attrs} src=http://{host}/old")));
        visit(&client, |p| {
            p.until("heard.join(';')", &format!("{origin} /old here"));
            let made = format!("{origin} blob {origin} blob: {reach}");
            p.say(&to_blob(MADE));
            p.until("heard.at(-1)", &made);
            assert_eq!(p.eval("f.contentDocument === null"), (reach == "SecurityError").to_string(), "{attrs} {host}");
            p.eval("heard.length = 0; 0");
            p.say("location.reload()");
            p.until("heard.at(-1)", &made);
            p.say(&format!("location = 'http://{host}/next'"));
            p.until("heard.at(-1)", &format!("{origin} /next here"));
            p.say("history.back()");
            p.until("heard.at(-1)", &made);
        });
    }
}

/// The policies of the document that has made the blob hold in it, and so do
/// those of the page about what is in its frames.
#[test]
fn a_blob_in_a_frame_escapes_no_policy() {
    let made = MADE.replace("tell([", "fetch('http://b.test/secret').then(() => tell('got'), () => tell('refused')); tell([");
    for (path, what) in [("/old", "got"), ("/strict", "refused")] {
        let (client, asked) = serve(&framed(&format!("src=http://b.test{path}")));
        visit(&client, |p| {
            p.until("heard.join(';')", &format!("http://b.test {path} here"));
            p.say(&to_blob(&made));
            p.until("heard.at(-1)", &format!("http://b.test blob {what}"));
            assert_eq!(asked.lock().unwrap().iter().any(|u| u == "b.test/secret"), what == "got", "{path}");
        });
    }
    let policy = "<meta http-equiv=content-security-policy content='frame-src http:'>";
    for host in ["a.test", "b.test"] {
        let (client, _) = serve(&format!("{policy}{}", framed(&format!("src=http://{host}/old"))));
        visit(&client, |p| {
            p.until("heard.join(';')", &format!("http://{host} /old here"));
            p.say(&to_blob(MADE));
            p.live(500);
            assert_eq!(p.eval("heard.join(';')"), format!("http://{host} /old here"));
        });
    }
}

/// Who knows the URL of a blob has not got it, nor can anyone be led to one of
/// somebody else.
#[test]
fn blobs_of_others_stay_closed() {
    let (client, _) = serve(&framed("src=http://b.test/old"));
    visit(&client, |p| {
        p.until("heard.length", "1");
        p.eval(&format!("var url = URL.createObjectURL(new Blob([{MADE:?}], {{ type: 'text/html' }})); f.contentWindow.location = url; 0"));
        p.live(300);
        p.say("tell('is')");
        p.until("heard.at(-1)", "http://b.test /old is");
        p.eval("f.contentWindow.postMessage(`location = '${url}'`, '*'); 0");
        p.live(500);
        assert_eq!(p.eval("heard.some((h) => h.includes('blob'))"), "false");
    });
}

/// A worker from a `data:` URL has an origin of its own, and so has what it
/// makes, whoever shows that. Others have the origin of their document.
#[test]
fn a_blob_has_the_origin_of_the_worker_that_made_it() {
    let made = "<script>const got = (f) => { try { return f() } catch (e) { return e.name } };
        const cookie = got(() => { document.cookie = 'k=1'; return document.cookie });
        top.postMessage(['made', origin, got(() => top.document.URL), cookie].join(' '), '*');
        fetch('http://HOST/data').then(() => 'read', () => 'refused').then((t) => top.postMessage('made fetch ' + t, '*'))</script>";
    for host in ["a.test", "b.test"] {
        // The text of a script must not end the one it is in.
        let make = format!("postMessage(URL.createObjectURL(new Blob([{:?}], {{ type: 'text/html' }})))", made.replace("HOST", host));
        let worker = |url: &str| format!("self.w = new Worker({url}); w.onmessage = (e) => {{ GO }}; 0").replace("CODE", &format!("{make:?}"));
        let opaque = worker("'data:text/javascript,' + encodeURIComponent(CODE)");
        let own = worker("URL.createObjectURL(new Blob([CODE], { type: 'text/javascript' }))");
        let (client, _) = serve(&framed(&format!("src=http://{host}/old")));
        visit(&client, |p| {
            p.until("heard.length", "1");
            p.say(&opaque.replace("GO", "location = e.data"));
            p.until("heard.at(-1)", "null made fetch refused");
            let first = p.eval("heard.at(-2)");
            assert!(first.starts_with("null made null SecurityError") && !first.contains("k=1"), "{host}: {first}");
            p.eval("heard.length = 0; f.src = f.src + '?again'; 0");
            p.until("heard.length", "1");
            p.say(&own.replace("GO", "location = e.data"));
            p.until("heard.at(-1)", &format!("http://{host} made fetch read"));
        });
    }
    // The page shows it itself.
    let make = format!("postMessage(URL.createObjectURL(new Blob([{made:?}], {{ type: 'text/html' }})))");
    let (client, _) = serve(&framed(""));
    visit(&client, |p| {
        p.eval(&format!("var w = new Worker('data:text/javascript,' + encodeURIComponent({make:?})); w.onmessage = (e) => {{ f.src = e.data }}; 0"));
        p.until("heard[0]?.split(' ').slice(0, 4).join(' ') ?? ''", "null made null SecurityError");
    });
}

/// The element says anew for each document whether it may fill the screen. A
/// path is the control.
#[test]
fn a_blob_does_not_keep_the_right_to_fill_the_screen() {
    for to in ["location = '/next'".to_owned(), to_blob(MADE)] {
        let (client, _) = serve(&framed("allowfullscreen src=http://b.test/old"));
        visit(&client, |p| {
            let may = |p: &mut Page, want: &str| {
                p.eval("heard.length = 0; 0");
                p.say("tell('full ' + document.fullscreenEnabled)");
                p.until("heard.at(-1)?.split(' full ')[1] ?? ''", want);
            };
            p.until("heard.length", "1");
            may(p, "true");
            p.eval("heard.length = 0; 0");
            p.say(&to);
            p.until("heard.length", "1");
            may(p, "true");
            // It stays with the document that is there, and ends with it.
            p.eval("f.removeAttribute('allowfullscreen'); 0");
            may(p, "true");
            p.eval("heard.length = 0; 0");
            p.say("location.reload()");
            p.until("heard.length", "1");
            may(p, "false");
            p.eval("f.allow = 'fullscreen \\'self\\''; heard.length = 0; 0");
            p.say("location.reload()");
            p.until("heard.length", "1");
            may(p, "false");
        });
    }
}

/// The other way round: a right that is given later is there with the next load.
#[test]
fn a_blob_gets_the_right_to_fill_the_screen() {
    let (client, _) = serve(&framed("src=http://b.test/old"));
    visit(&client, |p| {
        p.until("heard.length", "1");
        p.eval("f.setAttribute('allowfullscreen', ''); 0");
        p.say(&to_blob(MADE));
        p.until("heard.length", "2");
        p.say("tell('full ' + document.fullscreenEnabled)");
        p.until("heard.at(-1)", "http://b.test blob full true");
    });
}

/// The document that leaves is still in `pagehide` when the page empties the
/// frame. Its thread was about to begin the next one, which is not there then:
/// the frame has the origin of the page.
#[test]
fn a_thread_that_ends_does_not_enter_an_empty_frame() {
    let leaves = "addEventListener('pagehide', () => { const e = performance.now() + 45; while (performance.now() < e); }); location = '/next'";
    let mut late = Vec::new();
    for wait in (0..=100).step_by(4) {
        let (client, _) = serve(&framed("src=http://b.test/old"));
        visit(&client, |p| {
            p.until("heard.length", "1");
            p.say(leaves);
            p.live(wait);
            p.eval("f.src = 'about:blank'; 0");
            p.live(400);
            if p.eval("f.contentDocument ? 'mine' : 'not mine'") != "mine" {
                late.push(wait);
            }
        });
    }
    assert!(late.is_empty(), "the empty frame is that of b.test after waits of {late:?} ms");
}

/// A document in a removed frame still runs, and has led the page elsewhere
/// before that; or it does so while it says its last words.
#[test]
fn a_document_that_was_removed_does_not_lead_the_page() {
    let leaves = |p: &mut Page| p.updates.iter().any(|u| matches!(u, Update::Navigate { .. }));
    for how in ["top.location = '/led'; for (;;);", "addEventListener('pagehide', () => { top.location = '/led' }); tell('set')"] {
        let (client, _) = serve(&framed("src=http://b.test/old"));
        visit(&client, |p| {
            p.until("heard.length", "1");
            // One of the page's origin, which may lead it without a click.
            p.say("const i = document.createElement('iframe'); i.src = 'http://a.test/inner'; document.body.append(i)");
            p.until("heard.at(-1)", "http://a.test /inner here");
            p.eval(&format!("f.contentWindow[0].postMessage({how:?}, '*'); 0"));
            p.live(150);
            assert!(!leaves(p), "{how}");
            p.eval("f.remove(); 0");
            p.live(500);
            assert!(!leaves(p), "{how}");
        });
    }
    // One that is there may.
    let (client, _) = serve(&framed("src=http://a.test/old"));
    visit(&client, |p| {
        p.until("heard.length", "1");
        p.say("top.location = '/led'");
        p.live(500);
        assert!(leaves(p));
    });
}

/// A blob that cannot be had leaves the document alone: one that is gone by the
/// time that somebody looks, and one of another document of the same origin.
#[test]
fn a_blob_that_is_not_there_changes_nothing() {
    for host in ["a.test", "b.test"] {
        let (client, _) = serve(&framed(&format!("src=http://{host}/old")));
        visit(&client, |p| {
            p.until("heard.length", "1");
            p.say(&format!("{}; URL.revokeObjectURL(u)", to_blob(MADE).replace("location = ", "const u = location = ")));
            p.live(400);
            p.say("tell('is')");
            // Shown is as good as not shown; only that nothing is there is wrong.
            p.until("heard.length > 1 && ['/old is', 'blob is'].some((t) => heard.at(-1).endsWith(t))", "true");
            p.eval(&format!("heard.length = 0; f.src = 'http://{host}/two'; 0"));
            p.until("heard.length", "1");
            p.eval(&format!("var url = URL.createObjectURL(new Blob([{MADE:?}], {{ type: 'text/html' }})); 0"));
            p.eval("f.contentWindow.postMessage(`location = '${url}'`, '*'); 0");
            p.live(400);
            p.say("tell('is')");
            p.until("heard.at(-1)", &format!("http://{host} /two is"));
        });
    }
}

/// The URL stands for what it did when script said so.
#[test]
fn a_blob_that_is_revoked_at_once() {
    for host in ["a.test", "b.test"] {
        let (client, _) = serve(&framed(&format!("src=http://{host}/old")));
        visit(&client, |p| {
            p.until("heard.length", "1");
            p.say(&format!("{}; URL.revokeObjectURL(u)", to_blob(MADE).replace("location = ", "const u = location = ")));
            p.until(&format!("heard[1]?.startsWith('http://{host} blob')"), "true");
        });
    }
}

/// What a worker makes goes by the policies that came with its own script, and
/// by those of the document only if there are none.
#[test]
fn a_blob_goes_by_the_policies_of_the_worker_that_made_it() {
    let made = MADE.replace("tell([", "fetch('http://b.test/secret').then(() => tell('got'), () => tell('refused')); tell([");
    for (path, worker, what) in [("/old", "/free.js", "got"), ("/old", "/strict.js", "refused"), ("/strict", "/free.js", "refused"), ("/strict", "/other.js", "got")] {
        for how in ["location = e.data", "const g = document.createElement('iframe'); g.src = e.data; document.body.append(g)"] {
            let (client, asked) = serve(&framed(&format!("src=http://b.test{path}")));
            visit(&client, |p| {
                p.until("heard.join(';')", &format!("http://b.test {path} here"));
                p.say(&format!("self.w = new Worker('{worker}'); w.onmessage = (e) => {{ {how} }}; w.postMessage({made:?})"));
                p.until("heard.at(-1)", &format!("http://b.test blob {what}"));
                assert_eq!(asked.lock().unwrap().iter().any(|u| u == "b.test/secret"), what == "got", "{path} {worker} {how}");
            });
        }
    }
}

/// One blob can be in many frames at the same time.
#[test]
fn a_blob_in_several_frames() {
    let (client, _) = serve(&framed(""));
    visit(&client, |p| {
        p.eval(&format!("const u = URL.createObjectURL(new Blob([{MADE:?}], {{ type: 'text/html' }})); for (let i = 0; i < 4; i++) {{ const g = document.createElement('iframe'); g.src = u + '#' + i; document.body.append(g) }} 0"));
        p.until("heard.join(';')", &["http://a.test blob http://a.test blob: http://a.test/"; 4].join(";"));
        assert_eq!(p.eval("Array.from(frames).slice(1).map((w) => w.location.hash).join()"), "#0,#1,#2,#3");
    });
}

/// The policy of the worker takes the place of that of the document. If what is
/// made sets the same one for itself, that is not the one that went.
#[test]
fn a_blob_sets_the_policy_of_its_document_again() {
    let made = format!("<head>{META}</head>{}", MADE.replace("tell([", "fetch('http://b.test/secret').then(() => tell('got'), () => tell('refused')); tell(["));
    let (client, asked) = serve(&framed("src=http://b.test/meta"));
    visit(&client, |p| {
        p.until("heard.join(';')", "http://b.test /meta here");
        p.say(&format!("self.w = new Worker('/other.js'); w.onmessage = (e) => {{ location = e.data }}; w.postMessage({made:?})"));
        p.until("heard.at(-1)", "http://b.test blob refused");
        assert!(!asked.lock().unwrap().iter().any(|u| u == "b.test/secret"));
    });
}

/// A local page shows what it has made itself as its own, but not what a worker
/// of nobody has made, though both URLs begin with `blob:null/`.
#[test]
fn a_blob_of_a_local_page_is_its_own() {
    let dir = std::env::temp_dir().join(format!("leanium-review4-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("page.html"), format!("<!doctype html>{}", framed(""))).unwrap();
    let (client, _) = serve("");
    let make = format!("URL.createObjectURL(new Blob([{MADE:?}], {{ type: 'text/html' }}))");
    visit_at(&client, &format!("file://{}/page.html", dir.display()), |p| {
        p.eval(&format!("f.src = {make}; 0"));
        p.until("heard[0]?.startsWith('null blob null blob: file:') ?? false", "true");
        assert_eq!(p.eval("f.contentDocument !== null"), "true");
        p.eval(&format!("heard.length = 0; var w = new Worker('data:text/javascript,' + encodeURIComponent({:?})); w.onmessage = (e) => {{ f.src = e.data }}; 0", format!("postMessage({make})")));
        p.until("heard[0] ?? ''", "null blob null blob: SecurityError");
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The page has a frame show something else, and calls a function of the
/// document in it, which leads that itself: the last word counts, whichever it
/// is.
#[test]
fn the_last_word_about_a_frame_counts() {
    let go = "{ const d = f.contentDocument, s = d.createElement('script'); s.textContent = \"function go() { location = '/own' }\"; d.body.append(s) } 0";
    for first in ["f.src = 'about:blank'", "f.removeAttribute('src')", "f.src = '/other'"] {
        let (client, _) = serve(&framed("src=http://a.test/old"));
        visit(&client, |p| {
            p.until("heard.length", "1");
            p.eval(go);
            p.eval(&format!("{first}; f.contentWindow.go(); 0"));
            p.until("heard.at(-1)", "http://a.test /own here");
            p.eval(go);
            p.eval("f.contentWindow.go(); f.src = 'about:blank'; 0");
            p.until("f.contentDocument?.URL ?? ''", "about:blank");
            p.eval("heard.length = 0; 0");
            p.live(300);
            assert_eq!(p.eval("heard.length"), "0", "{first}");
        });
    }
}

/// A link leads where it did when script clicked it, though the script takes back the
/// URL, or the base, right after that.
#[test]
fn a_link_counts_as_it_was_clicked() {
    let (client, _) = serve(&framed("src=http://b.test/old"));
    visit(&client, |p| {
        p.until("heard.length", "1");
        p.say(&format!("const a = document.createElement('a'); a.href = URL.createObjectURL(new Blob([{MADE:?}], {{ type: 'text/html' }}));
            document.body.append(a); a.click(); URL.revokeObjectURL(a.href); a.removeAttribute('href')"));
        p.until("heard.at(-1)", "http://b.test blob http://b.test blob: SecurityError");
    });
    let (client, _) = serve(&framed("src=http://a.test/old"));
    visit(&client, |p| {
        p.until("heard.length", "1");
        p.eval("{ const base = document.createElement('base'), a = document.createElement('a'); base.href = 'http://a.test/in/'; a.href = 'x';
            document.head.append(base); document.body.append(a); a.click(); base.remove() } 0");
        p.live(100);
        let to: Vec<&str> = p.updates.iter().filter_map(|u| match u {
            Update::Navigate { to, .. } => Some(to.url.as_str()),
            _ => None,
        }).collect();
        assert_eq!(to, ["http://a.test/in/x"]);
        // Relative to the URL that script has just given the document.
        p.updates.clear();
        p.eval("{ const a = document.createElement('a'); a.href = 'y'; document.body.append(a); history.pushState(0, '', '/deep/er'); a.click() } 0");
        p.live(100);
        assert!(p.updates.iter().any(|u| matches!(u, Update::Navigate { to, .. } if to.url == "http://a.test/deep/y")));
    });
}

/// A `blob:` URL is a last word too, if it stands for something.
#[test]
fn a_blob_can_be_the_last_word() {
    for (go, want) in [(to_blob(MADE), "http://a.test blob http://a.test blob: http://a.test/"), ("location = 'blob:http://a.test/none'".to_owned(), "")] {
        let (client, _) = serve(&framed("src=http://a.test/old"));
        visit(&client, |p| {
            p.until("heard.length", "1");
            p.eval(&format!("{{ const d = f.contentDocument, s = d.createElement('script'); s.textContent = {:?}; d.body.append(s) }} 0", format!("function go() {{ {go} }}")));
            p.eval("heard.length = 0; f.src = 'about:blank'; f.contentWindow.go(); 0");
            p.live(500);
            p.until("heard.join(';')", want);
            assert_eq!(p.eval("f.contentDocument.URL.split(':')[0]"), if want.is_empty() { "about" } else { "blob" });
        });
    }
}

/// The same if another frame has called the function of the page that does it.
/// Its session may pass on where the first is led before the page looks at that.
#[test]
fn the_last_word_counts_whoever_calls() {
    for first in ["f.src = 'about:blank'", "f.removeAttribute('src')", "f.src = '/other'"] {
        let (client, _) = serve(&framed("src=http://a.test/old"));
        visit(&client, |p| {
            p.until("heard.length", "1");
            p.eval("{ const d = f.contentDocument, s = d.createElement('script'); s.textContent = \"function go() { location = '/own' }\"; d.body.append(s) } 0");
            p.eval("var g = document.createElement('iframe'); g.src = '/guest'; document.body.append(g); 0");
            p.until("heard.at(-1)", "http://a.test /guest here");
            p.eval(&format!("window.both = () => {{ {first}; f.contentWindow.go() }}; g.contentWindow.postMessage('parent.both()', '*'); 0"));
            p.until("heard.at(-1)", "http://a.test /own here");
        });
    }
}

/// The document that is shown can be loaded again, whatever its size.
#[test]
fn a_large_blob_is_loaded_again() {
    let (client, _) = serve(&framed("src=http://b.test/old"));
    visit(&client, |p| {
        p.until("heard.length", "1");
        p.say(&format!("location = URL.createObjectURL(new Blob([{MADE:?}, '<!--', new Uint8Array(33 << 20).fill(32), '-->'], {{ type: 'text/html' }}))"));
        p.until("heard.length", "2");
        p.eval("heard.length = 0; 0");
        p.say("location.reload()");
        p.until("heard[0]?.startsWith('http://b.test blob') ?? false", "true");
        // Once it is left, there is no room for it, and going back changes nothing.
        p.eval("heard.length = 0; 0");
        p.say("location = 'http://b.test/next'");
        p.until("heard.at(-1)", "http://b.test /next here");
        p.say("history.back()");
        p.live(500);
        p.say("tell('is')");
        p.until("heard.at(-1)", "http://b.test /next is");
    });
}

/// A frame of another site fills what all may keep. That of the page still goes
/// back to its own small `srcdoc`.
#[test]
fn nobody_takes_the_history_of_others() {
    let (client, _) = serve(&framed("src=http://a.test/old"));
    visit(&client, |p| {
        p.until("heard.length", "1");
        p.eval("var g = document.createElement('iframe'); g.src = 'http://b.test/hog'; document.body.append(g); 0");
        p.until("heard.at(-1)", "http://b.test /hog here");
        let fill = format!("const m = {MADE:?} + '<!--'; location = URL.createObjectURL(new Blob([m, new Uint8Array((32 << 20) - m.length).fill(32)], {{ type: 'text/html' }}))");
        p.eval(&format!("heard.length = 0; g.contentWindow.postMessage({fill:?}, '*'); 0"));
        p.until("heard[0]?.startsWith('http://b.test blob') ?? false", "true");
        p.eval("g.contentWindow.postMessage(\"location = 'http://b.test/away'\", '*'); 0");
        p.until("heard.at(-1)", "http://b.test /away here");
        p.eval(&format!("heard.length = 0; f.srcdoc = {OBEYS:?}; 0"));
        p.until("heard.length", "1");
        p.say("location = 'http://a.test/next'");
        p.until("heard.at(-1)", "http://a.test /next here");
        p.eval("heard.length = 0; 0");
        p.say("history.back()");
        p.until("heard.length", "1");
        p.until("heard[0].includes('/next')", "false");
    });
}

/// A sandboxed page and its `data:` workers both make URLs that say `null`, so
/// what they stand for is of nobody. It is shown, with the policies of the page.
#[test]
fn a_blob_of_a_page_without_an_origin_is_of_nobody() {
    let shown = "<script>let reach; try { reach = parent.document.URL } catch (e) { reach = e.name }
        parent.postMessage(['shown', origin, reach].join(' '), '*');
        fetch('http://a.test/data').then(() => 'read', () => 'refused').then((t) => parent.postMessage(t, '*'))</script>";
    let make = format!("URL.createObjectURL(new Blob([{shown:?}], {{ type: 'text/html' }}))");
    let worker = format!("self.w = new Worker('data:text/javascript,' + encodeURIComponent({:?})); w.onmessage = (e) => {{ g.src = e.data }}", format!("postMessage({make})"));
    for how in [format!("g.src = {make}"), worker] {
        let (client, _) = serve(&framed("sandbox=allow-scripts src=http://a.test/old"));
        visit(&client, |p| {
            p.until("heard.length", "1");
            p.say(&format!("self.g = document.createElement('iframe'); document.body.append(g); onmessage = (e) => tell(e.origin + ' ' + e.data); {how}"));
            p.until("heard.at(-1)", "null /old null refused");
            assert_eq!(p.eval("heard.at(-2)"), "null /old null shown null SecurityError", "{how}");
        });
    }
}
