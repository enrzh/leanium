//! `WebSocket` against a host that plays the network.
#[macro_use]
mod common;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::{check, run};
use lean_js::{
    Activity, JsConfig, JsHost, JsLimits, JsRuntime, LogLevel, SocketClose, SocketMessage,
    SocketRequest, WorkerRequest, WorkerSource,
};

#[derive(Default)]
struct Net {
    log: Vec<String>,
    opened: Vec<SocketRequest>,
    /// `send 1 text`, `close 1 ...`, `drop 1`.
    calls: Vec<String>,
    refuse: Option<&'static str>,
    scripts: Vec<WorkerRequest>,
}

#[derive(Clone, Default)]
struct Host(Rc<RefCell<Net>>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, message: &str) {
        self.0.borrow_mut().log.push(message.to_owned());
    }
    fn open_socket(&mut self, request: SocketRequest) -> Result<(), String> {
        let net = &mut *self.0.borrow_mut();
        net.opened.push(request);
        net.refuse.map_or(Ok(()), |why| Err(why.to_owned()))
    }
    fn send_socket(&mut self, id: u32, message: SocketMessage) {
        let what = match message {
            SocketMessage::Text(text) if text.len() > 100 => format!("{} chars", text.len()),
            SocketMessage::Text(text) => text,
            SocketMessage::Binary(bytes) => format!("{bytes:?}"),
        };
        self.0.borrow_mut().calls.push(format!("send {id} {what}"));
    }
    fn close_socket(&mut self, id: u32, code: Option<u16>, reason: &str) {
        let call = format!("close {id} {code:?} {reason}");
        self.0.borrow_mut().calls.push(call);
    }
    fn drop_socket(&mut self, id: u32) {
        self.0.borrow_mut().calls.push(format!("drop {id}"));
    }
    fn worker_script(&mut self, request: &WorkerRequest) -> Result<(), String> {
        self.0.borrow_mut().scripts.push(request.clone());
        Ok(())
    }
}

impl Host {
    fn calls(&self) -> String {
        std::mem::take(&mut self.0.borrow_mut().calls).join(", ")
    }
}

const LISTEN: &str = "var log = []; var take = () => { const l = log.join(' '); log = []; return l }; var open = (...a) => { const s = new WebSocket(...a); s.onopen = () => log.push('open'); s.onmessage = (e) => log.push(e); s.onerror = () => log.push('error'); s.onclose = (e) => log.push('close', e.code, e.reason, e.wasClean, s.readyState); return s }";

fn page(limits: JsLimits) -> (JsRuntime, Host) {
    let host = Host::default();
    let doc = lean_dom::parse_html(b"<p>", None);
    let config = JsConfig {
        limits,
        ..JsConfig::default()
    };
    let mut js =
        JsRuntime::new(config, Box::new(host.clone()), doc, "https://a.example/x/y").unwrap();
    assert!(js.uses_snapshot());
    run(&mut js, LISTEN);
    (js, host)
}

fn settle(js: &mut JsRuntime) {
    js.run_until_idle(Duration::from_secs(1));
}

fn text(text: &str) -> SocketMessage {
    SocketMessage::Text(text.to_owned())
}

#[test]
fn a_conversation() {
    let (mut js, host) = page(JsLimits::default());
    run(
        &mut js,
        "var s = open('wss://b.example/chat?q', ['one', 'two'])",
    );
    assert_eq!(
        host.0.borrow().opened,
        [SocketRequest {
            id: 1,
            url: "wss://b.example/chat?q".into(),
            protocols: vec!["one".into(), "two".into()],
            worker: None,
        }]
    );
    check(
        &mut js,
        &[
            ("[s.readyState, s.url, s.protocol, s.extensions, s.binaryType, s.bufferedAmount, String(s)].join()", "0,wss://b.example/chat?q,,,blob,0,[object WebSocket]"),
            ("try { s.send('early') } catch (e) { e.name }", "InvalidStateError"),
            ("[WebSocket.OPEN, s.CLOSED, WebSocket.CONNECTING].join()", "1,3,0"),
        ],
    );
    assert_eq!(js.pending(Duration::ZERO).sockets, 1);
    assert!(!js.pending(Duration::ZERO).can_freeze());
    js.socket_opened(1, "two", "permessage-deflate");
    js.socket_message(1, text("hi \u{1f600}"));
    settle(&mut js);
    check(
        &mut js,
        &[
            ("[log.length, log[0], log[1].data, log[1].origin, log[1].isTrusted, s.readyState, s.protocol, s.extensions].join()", "2,open,hi \u{1f600},wss://b.example,true,1,two,permessage-deflate"),
            ("log = []; s.send('\u{e4}'); s.send(new Uint8Array([1, 2, 3]).subarray(1)); s.send(new Uint8Array([4]).buffer); s.send(new Blob(['ab'])); s.send(5); s.bufferedAmount", "8"),
        ],
    );
    assert_eq!(
        host.calls(),
        "send 1 \u{e4}, send 1 [2, 3], send 1 [4], send 1 [97, 98], send 1 5"
    );
    js.socket_sent(1, 2);
    assert_eq!(run(&mut js, "s.bufferedAmount"), "4");
    js.socket_sent(1, 99);
    assert_eq!(run(&mut js, "s.bufferedAmount"), "0");
    // Binary messages, both ways to get them.
    js.socket_message(1, SocketMessage::Binary(vec![7, 8]));
    settle(&mut js);
    run(
        &mut js,
        "s.binaryType = 'arraybuffer'; s.binaryType = 'nonsense'",
    );
    js.socket_message(1, SocketMessage::Binary(vec![9]));
    js.socket_message(1, SocketMessage::Binary(vec![]));
    settle(&mut js);
    assert_eq!(
        run(&mut js, "[log[0].data instanceof Blob, log[0].data.size, new Uint8Array(log[1].data)[0], log[2].data.byteLength].join()"),
        "true,2,9,0"
    );
    // Script closes; what is on its way still comes.
    check(
        &mut js,
        &[
            ("log = []; [1, 1001, 5000].map((c) => { try { s.close(c) } catch (e) { return e.name } }).join()", "InvalidAccessError,InvalidAccessError,InvalidAccessError"),
            ("try { s.close(3000, '\u{e4}'.repeat(62)) } catch (e) { e.name }", "SyntaxError"),
            ("s.close(3000, 'bye'); s.close(); s.send('late'); [s.readyState, s.bufferedAmount].join()", "2,4"),
        ],
    );
    assert_eq!(host.calls(), "close 1 Some(3000) bye");
    js.socket_message(1, text("last"));
    js.socket_closed(
        1,
        SocketClose {
            code: Some(3000),
            reason: "bye".into(),
        },
    );
    js.socket_message(1, text("never"));
    settle(&mut js);
    assert_eq!(
        run(
            &mut js,
            "log[0] = log[0].data; [take(), s.bufferedAmount].join()"
        ),
        "last close 3000 bye true 3,4"
    );
    assert_eq!(js.pending(Duration::ZERO).sockets, 0);
    assert_eq!(host.calls(), "");
    assert!(host.0.borrow().log.is_empty());
}

#[test]
fn addresses_and_protocols() {
    let (mut js, host) = page(JsLimits::default());
    check(
        &mut js,
        &[
            ("[new WebSocket('/chat').url, new WebSocket('http://b.example:81/').url, new WebSocket('ws://b.example:80').url].join()", "wss://a.example/chat,ws://b.example:81/,ws://b.example/"),
            ("['ftp://x/', 'wss://x/#f', 'wss://['].map((u) => { try { new WebSocket(u) } catch (e) { return e.name } }).join()", "SyntaxError,SyntaxError,SyntaxError"),
            ("['', 'a b', ['x', 'x'], ['x', 'X'], ['\u{fc}']].map((p) => { try { new WebSocket('/', p); return 'ok' } catch (e) { return e.name } }).join()", "SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError"),
            ("try { WebSocket('/') } catch (e) { e.name }", "TypeError"),
            ("new WebSocket('/', 'solo').readyState", "0"),
        ],
    );
    let opened = &host.0.borrow().opened;
    assert_eq!(opened.len(), 4);
    assert_eq!(opened[3].protocols, ["solo"]);
}

#[test]
fn failures() {
    let (mut js, host) = page(JsLimits::default());
    // Refused by the host, for example by the content policy.
    host.0.borrow_mut().refuse = Some("connect-src forbids it");
    run(&mut js, "var s = open('/')");
    assert_eq!(run(&mut js, "take()"), "");
    settle(&mut js);
    assert_eq!(run(&mut js, "take()"), "error close 1006  false 3");
    assert_eq!(
        host.0.borrow_mut().log.pop().unwrap(),
        "the WebSocket connection to 'wss://a.example/' failed: connect-src forbids it"
    );
    host.0.borrow_mut().refuse = None;
    // While it connects.
    run(&mut js, "s = open('/')");
    js.socket_failed(2, "refused");
    settle(&mut js);
    assert_eq!(run(&mut js, "take()"), "error close 1006  false 3");
    // Script gives up first; then nothing counts any more.
    run(&mut js, "s = open('/'); s.close()");
    js.socket_opened(3, "", "");
    settle(&mut js);
    assert_eq!(run(&mut js, "take()"), "error close 1006  false 3");
    assert_eq!(host.calls(), "drop 3");
    // The server chose a protocol nobody asked for.
    run(&mut js, "s = open('/', 'mine')");
    js.socket_opened(4, "other", "");
    settle(&mut js);
    assert_eq!(run(&mut js, "take()"), "error close 1006  false 3");
    assert_eq!(host.calls(), "drop 4");
    // It closes without a word, and breaks down.
    run(&mut js, "s = open('/')");
    js.socket_opened(5, "", "");
    js.socket_closed(5, SocketClose::default());
    settle(&mut js);
    assert_eq!(run(&mut js, "take()"), "open close 1005  true 3");
    // Nonsense from the host.
    for id in [0, 5, 77, u32::MAX] {
        js.socket_opened(id, "", "");
        js.socket_message(id, text("x"));
        js.socket_sent(id, usize::MAX);
        js.socket_failed(id, "");
        assert_eq!(js.socket_backlog(id), 0);
    }
    settle(&mut js);
    assert_eq!(run(&mut js, "take()"), "");
}

#[test]
fn limits_hold() {
    let limits = JsLimits {
        sockets: 2,
        socket_message: 1000,
        socket_queue: 5000,
        ..JsLimits::default()
    };
    let (mut js, host) = page(limits);
    run(&mut js, "var s = open('/'), t = open('/'), u = open('/')");
    settle(&mut js);
    assert_eq!(
        run(&mut js, "take() + u.readyState"),
        "error close 1006  false 33"
    );
    js.socket_opened(1, "", "");
    js.socket_opened(2, "", "");
    settle(&mut js);
    run(&mut js, "take()");
    // Too long, in either direction.
    js.socket_message(1, text(&"x".repeat(1000)));
    settle(&mut js);
    assert_eq!(run(&mut js, "const n = log.length; take(); n"), "1");
    js.socket_message(1, text(&"x".repeat(1001)));
    settle(&mut js);
    assert_eq!(run(&mut js, "take()"), "error close 1006  false 3");
    assert_eq!(host.calls(), "drop 1");
    run(&mut js, "t.send('x'.repeat(1001))");
    settle(&mut js);
    assert_eq!(
        run(&mut js, "take() + t.bufferedAmount"),
        "error close 1006  false 31001"
    );
    assert_eq!(host.calls(), "drop 2");
    // More than the host sends.
    run(&mut js, "s = open('/')");
    js.socket_opened(3, "", "");
    settle(&mut js);
    run(
        &mut js,
        "take(); for (let i = 0; i < 9; i++) s.send('x'.repeat(900))",
    );
    settle(&mut js);
    assert_eq!(run(&mut js, "take()"), "error close 1006  false 3");
    assert_eq!(host.calls().matches("send").count(), 5);
    // More than script takes. Until it runs, nothing goes away.
    run(&mut js, "s = open('/')");
    js.socket_opened(4, "", "");
    settle(&mut js);
    let mut backlog = 0;
    for _ in 0..4 {
        let now = js.socket_message(4, text(&"x".repeat(900)));
        assert!(now >= backlog + 900);
        backlog = now;
    }
    settle(&mut js);
    assert_eq!(js.socket_backlog(4), 0);
    assert_eq!(run(&mut js, "const k = log.length; take(); k"), "5");
    for _ in 0..9 {
        js.socket_message(4, text(&"x".repeat(900)));
    }
    settle(&mut js);
    assert_eq!(
        run(
            &mut js,
            "log.filter((e) => e.data).length + log.slice(-6).join()"
        ),
        "5error,close,1006,,false,3"
    );
}

#[test]
fn a_frozen_page_and_the_end() {
    let (mut js, host) = page(JsLimits::default());
    run(&mut js, "var s = open('/'), t = open('/')");
    js.set_activity(Activity::Frozen);
    js.socket_opened(1, "", "");
    js.socket_message(1, text("a"));
    settle(&mut js);
    assert_eq!(run(&mut js, "log.length"), "0");
    assert!(js.socket_backlog(1) > 0);
    js.set_activity(Activity::Active);
    settle(&mut js);
    assert_eq!(run(&mut js, "log.length"), "2");
    // Another page.
    js.socket_message(1, text("b"));
    let doc = lean_dom::parse_html(b"<p>", None);
    js.replace_document(doc, "https://a.example/z").unwrap();
    let mut calls: Vec<String> = host.calls().split(", ").map(String::from).collect();
    calls.sort();
    assert_eq!(calls, ["drop 1", "drop 2"]);
    js.socket_message(1, text("c"));
    settle(&mut js);
    run(&mut js, LISTEN);
    run(&mut js, "s = open('/')");
    assert_eq!(host.0.borrow().opened.last().unwrap().id, 3);
    drop(js);
    assert_eq!(host.calls(), "drop 3");
}

/// Runs until `done`.
fn until(js: &mut JsRuntime, done: &str) {
    let start = Instant::now();
    while run(js, done) != "true" {
        js.run_until_idle(Duration::from_millis(50));
        js.wait_for_messages(Duration::from_millis(2));
        assert!(start.elapsed() < Duration::from_secs(20), "{done}");
    }
}

#[test]
fn workers_have_them_too() {
    let (mut js, host) = page(JsLimits::default());
    let source = "const s = new WebSocket('/in', 'p'); s.onopen = () => { postMessage('open ' + s.protocol); s.send('from inside'); postMessage(s.bufferedAmount) }; s.onmessage = (e) => { postMessage(e.data); if (e.data === 'end') { s.close(4000, 'x') } else postMessage(s.bufferedAmount) }; s.onclose = (e) => postMessage('close ' + e.code); s.onerror = () => postMessage('error')";
    let start = |js: &mut JsRuntime, url: &str| {
        run(js, &format!("var seen = []; var w = new Worker({url:?}); w.onmessage = (e) => seen.push(e.data)"));
        let request = host.0.borrow_mut().scripts.pop().unwrap();
        let source = WorkerSource {
            mime: String::new(),
            url: request.url.clone(),
            source: source.replace("/in", "wss://a.example/in"),
            allow_eval: true,
        };
        js.complete_worker_script(request.id, Ok(source));
    };
    start(&mut js, "/w.js");
    let asked = |js: &mut JsRuntime| {
        let start = Instant::now();
        while host.0.borrow().opened.is_empty() {
            js.run_until_idle(Duration::from_millis(50));
            js.wait_for_messages(Duration::from_millis(2));
            assert!(start.elapsed() < Duration::from_secs(20));
        }
        host.0.borrow_mut().opened.pop().unwrap()
    };
    let request = asked(&mut js);
    let worker = request.worker.unwrap();
    assert_eq!(
        (&*worker.url, &*worker.origin),
        ("https://a.example/w.js", "https://a.example")
    );
    assert_eq!(request.protocols, ["p"]);
    let id = request.id;
    js.socket_opened(id, "p", "");
    until(&mut js, "seen.length === 2");
    assert_eq!(run(&mut js, "seen.join()"), "open p,11");
    until(&mut js, "true");
    assert_eq!(host.calls(), format!("send {id} from inside"));
    js.socket_sent(id, 1);
    js.socket_message(id, text("back"));
    until(&mut js, "seen.length === 4");
    assert_eq!(run(&mut js, "seen.slice(2).join()"), "back,0");
    assert_eq!(js.socket_backlog(id), 0);
    js.socket_message(id, text("end"));
    let begin = Instant::now();
    while host.0.borrow().calls.is_empty() {
        js.run_until_idle(Duration::from_millis(50));
        js.wait_for_messages(Duration::from_millis(2));
        assert!(begin.elapsed() < Duration::from_secs(20));
    }
    assert_eq!(host.calls(), format!("close {id} Some(4000) x"));
    let close = SocketClose {
        code: Some(4000),
        reason: String::new(),
    };
    js.socket_closed(id, close);
    until(&mut js, "seen.length === 6");
    assert_eq!(run(&mut js, "seen[5]"), "close 4000");
    // It ends with the worker.
    start(&mut js, "/w2.js");
    let id = asked(&mut js).id;
    assert_eq!(js.pending(Duration::ZERO).sockets, 1);
    run(&mut js, "w.terminate()");
    assert_eq!(host.calls(), format!("drop {id}"));
    assert_eq!(js.pending(Duration::ZERO).sockets, 0);
    // A worker that is not the page does not connect as if it was.
    start(&mut js, "data:text/javascript,1");
    until(&mut js, "seen.length === 2");
    assert_eq!(run(&mut js, "seen.join()"), "error,close 1006");
    assert!(host.0.borrow().opened.is_empty());
}
