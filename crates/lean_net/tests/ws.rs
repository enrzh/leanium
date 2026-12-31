//! WebSocket client against local servers written here, including hostile ones.
//! Everything is on 127.0.0.1 with ephemeral ports.

mod proxy_support;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use lean_net::{AddressPolicy, AddressSpace, Client, ClientConfig, CookieContext, NetError, RequestCookies, WebSocket, WsBudget, WsEvent, WsLimits, WsRequest, WsSendError, WsState};

// ---------------------------------------------------------------- helpers

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, b) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn accept_of(key: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(sha1(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()))
}

/// Reads a request head; returns it (without the blank line).
fn read_head(s: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if s.read(&mut b).ok()? == 0 || buf.len() > 65_536 {
            return None;
        }
        buf.push(b[0]);
    }
    Some(String::from_utf8_lossy(&buf[..buf.len() - 4]).to_string())
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// Accepts the upgrade with extra response headers; returns the request head.
fn accept(s: &mut TcpStream, extra: &str) -> String {
    let head = read_head(s).expect("request head");
    let key = header(&head, "sec-websocket-key").expect("key").to_string();
    let resp = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n{extra}\r\n", accept_of(&key));
    s.write_all(resp.as_bytes()).unwrap();
    head
}

fn frame(fin: bool, rsv1: bool, op: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = vec![u8::from(fin) << 7 | u8::from(rsv1) << 6 | op];
    match payload.len() {
        0..=125 => f.push(payload.len() as u8),
        126..=65_535 => {
            f.push(126);
            f.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        n => {
            f.push(127);
            f.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    f.extend_from_slice(payload);
    f
}

fn send(s: &mut TcpStream, op: u8, payload: &[u8]) {
    let _ = s.write_all(&frame(true, false, op, payload));
}

/// A client frame as the server sees it.
#[derive(Debug)]
struct CFrame {
    fin: bool,
    rsv1: bool,
    op: u8,
    masked: bool,
    mask: [u8; 4],
    payload: Vec<u8>,
}

fn read_cframe(s: &mut TcpStream) -> Option<CFrame> {
    let mut h = [0u8; 2];
    s.read_exact(&mut h).ok()?;
    let mut len = u64::from(h[1] & 0x7f);
    if len == 126 {
        let mut b = [0u8; 2];
        s.read_exact(&mut b).ok()?;
        len = u64::from(u16::from_be_bytes(b));
    } else if len == 127 {
        let mut b = [0u8; 8];
        s.read_exact(&mut b).ok()?;
        len = u64::from_be_bytes(b);
    }
    let masked = h[1] & 0x80 != 0;
    let mut mask = [0u8; 4];
    if masked {
        s.read_exact(&mut mask).ok()?;
    }
    let mut payload = vec![0u8; len as usize];
    s.read_exact(&mut payload).ok()?;
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    Some(CFrame { fin: h[0] & 0x80 != 0, rsv1: h[0] & 0x40 != 0, op: h[0] & 0x0f, masked, mask, payload })
}

/// Starts a server for one connection; `f` gets the accepted socket.
fn serve1(f: impl FnOnce(TcpStream) + Send + 'static) -> (SocketAddr, thread::JoinHandle<()>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let h = thread::spawn(move || {
        if let Ok((s, _)) = l.accept() {
            s.set_read_timeout(Some(Duration::from_secs(20))).ok();
            f(s);
        }
    });
    (addr, h)
}

fn client() -> Client {
    Client::new(ClientConfig::default())
}

fn open(c: &Client, addr: SocketAddr) -> WebSocket {
    c.websocket(WsRequest::new(format!("ws://{addr}/chat")), None).unwrap()
}

fn next(ws: &WebSocket) -> WsEvent {
    ws.recv_timeout(Duration::from_secs(10)).expect("an event within 10 s")
}

/// Waits for Open.
fn expect_open(ws: &WebSocket) -> (String, String) {
    match next(ws) {
        WsEvent::Open { protocol, extensions, .. } => (protocol, extensions),
        e => panic!("expected Open, got {e:?}"),
    }
}

/// Reads events until `Closed`; returns them all.
fn until_closed(ws: &WebSocket) -> Vec<WsEvent> {
    let mut v = Vec::new();
    loop {
        let e = next(ws);
        let done = matches!(e, WsEvent::Closed { .. });
        v.push(e);
        if done {
            return v;
        }
    }
}

/// A failed connection: an Error then Closed(1006, not clean), with nothing after.
fn assert_failed(ws: &WebSocket) -> NetError {
    let ev = until_closed(ws);
    let err = ev.iter().find_map(|e| if let WsEvent::Error(e) = e { Some(e.clone()) } else { None }).unwrap_or_else(|| panic!("no Error in {ev:?}"));
    assert!(matches!(ev.last(), Some(WsEvent::Closed { code: 1006, was_clean: false, .. })), "{ev:?}");
    assert!(ws.recv_timeout(Duration::from_millis(50)).is_none(), "nothing after Closed");
    assert_eq!(ws.ready_state(), WsState::Closed);
    err
}

// ---------------------------------------------------------------- the good path

#[test]
fn echo_text_and_binary_with_masked_frames_and_distinct_keys() {
    let (addr, srv) = serve1(|mut s| {
        let head = accept(&mut s, "");
        assert!(head.starts_with("GET /chat HTTP/1.1\r\n"), "{head}");
        assert_eq!(header(&head, "sec-websocket-version"), Some("13"));
        assert_eq!(header(&head, "upgrade").map(str::to_ascii_lowercase).as_deref(), Some("websocket"));
        let mut masks = Vec::new();
        for _ in 0..8 {
            let f = read_cframe(&mut s).unwrap();
            assert!(f.masked, "client frames are masked");
            masks.push(f.mask);
            send(&mut s, f.op, &f.payload);
        }
        masks.sort();
        masks.dedup();
        assert!(masks.len() >= 6, "masks differ from frame to frame: {masks:?}");
        let f = read_cframe(&mut s).unwrap();
        assert_eq!(f.op, 8);
        assert_eq!(&f.payload[..2], &1000u16.to_be_bytes());
        send(&mut s, 8, &f.payload);
    });
    let c = client();
    let ws = open(&c, addr);
    assert_eq!(ws.ready_state(), WsState::Connecting);
    assert_eq!(ws.send_text("x"), Err(WsSendError::NotOpen));
    expect_open(&ws);
    assert_eq!(ws.ready_state(), WsState::Open);
    for i in 0..4 {
        ws.send_text(&format!("hello {i} \u{e4}\u{1f600}")).unwrap();
        assert_eq!(next(&ws), WsEvent::Text(format!("hello {i} \u{e4}\u{1f600}")));
        ws.send_binary(&[i, 0, 255]).unwrap();
        assert_eq!(next(&ws), WsEvent::Binary(vec![i, 0, 255]));
    }
    ws.close(Some(1000), "bye").unwrap();
    assert_eq!(ws.ready_state(), WsState::Closing);
    assert_eq!(ws.send_text("late"), Err(WsSendError::Closed));
    match next(&ws) {
        WsEvent::Closed { code: 1000, was_clean: true, reason } => assert_eq!(reason, "bye"),
        e => panic!("{e:?}"),
    }
    srv.join().unwrap();
}

#[test]
fn subprotocol_origin_headers_and_cookies() {
    let seen: Arc<Mutex<String>> = Arc::default();
    let s2 = seen.clone();
    let (addr, srv) = serve1(move |mut s| {
        *s2.lock().unwrap() = accept(&mut s, "Sec-WebSocket-Protocol: v2\r\nSet-Cookie: sid=abc; Path=/\r\n");
        let _ = read_cframe(&mut s);
    });
    let profile = lean_net::Profile::ephemeral();
    let c = Client::new(ClientConfig { profile: Some(profile.clone()), cookie_jar: Some(profile.cookie_jar()), ..ClientConfig::default() });
    let u = url::Url::parse(&format!("http://{addr}/")).unwrap();
    profile.cookie_jar().store_at(&u, "pre=1", false, std::time::SystemTime::now());
    let mut req = WsRequest::new(format!("ws://{addr}/chat?room=1"));
    req.protocols = vec!["v1".into(), "v2".into()];
    req.origin = Some("https://page.example".into());
    req.headers = vec![("X-Extra".into(), "yes".into())];
    let ws = c.websocket(req, None).unwrap();
    let (p, ext) = expect_open(&ws);
    assert_eq!((p.as_str(), ext.as_str()), ("v2", ""));
    drop(ws);
    srv.join().unwrap();
    let head = seen.lock().unwrap().clone();
    assert!(head.starts_with("GET /chat?room=1 HTTP/1.1\r\n"));
    assert_eq!(header(&head, "origin"), Some("https://page.example"));
    assert_eq!(header(&head, "sec-websocket-protocol"), Some("v1, v2"));
    assert_eq!(header(&head, "x-extra"), Some("yes"));
    assert_eq!(header(&head, "cookie"), Some("pre=1"));
    assert_eq!(header(&head, "host"), Some(format!("{addr}").as_str()));
    // The Set-Cookie of the handshake response is in the jar.
    assert_eq!(profile.cookie_jar().cookie_header(&u, CookieContext::SameSite), Some("pre=1; sid=abc".to_string()));
}

#[test]
fn cookies_omitted_when_asked() {
    let seen: Arc<Mutex<String>> = Arc::default();
    let s2 = seen.clone();
    let (addr, srv) = serve1(move |mut s| {
        *s2.lock().unwrap() = accept(&mut s, "Set-Cookie: sid=abc\r\n");
        let _ = read_cframe(&mut s);
    });
    let profile = lean_net::Profile::ephemeral();
    let c = Client::new(ClientConfig { profile: Some(profile.clone()), cookie_jar: Some(profile.cookie_jar()), ..ClientConfig::default() });
    let u = url::Url::parse(&format!("http://{addr}/")).unwrap();
    profile.cookie_jar().store_at(&u, "pre=1", false, std::time::SystemTime::now());
    let mut req = WsRequest::new(format!("ws://{addr}/"));
    req.cookies = RequestCookies::Omit;
    let ws = c.websocket(req, None).unwrap();
    expect_open(&ws);
    drop(ws);
    srv.join().unwrap();
    assert_eq!(header(&seen.lock().unwrap(), "cookie"), None);
    assert_eq!(profile.cookie_jar().cookie_header(&u, CookieContext::SameSite), Some("pre=1".to_string()));
}

#[test]
fn an_explicit_cookie_header_replaces_the_jar_and_the_partition_is_respected() {
    let u = |a: &SocketAddr| url::Url::parse(&format!("http://{a}/chat")).unwrap();
    let jar = Arc::new(lean_net::MemoryCookieJar::new());
    let c = Client::new(ClientConfig { cookie_jar: Some(jar.clone()), ..ClientConfig::default() });
    let run = |edit: &dyn Fn(&mut WsRequest)| {
        let seen = Arc::new(Mutex::new(String::new()));
        let s2 = seen.clone();
        let (addr, h) = serve1(move |mut s| {
            *s2.lock().unwrap() = accept(&mut s, "Set-Cookie: made=1\r\n");
        });
        let mut req = WsRequest::new(format!("ws://{addr}/chat"));
        edit(&mut req);
        jar.store_at(&u(&addr), "pre=1", false, std::time::SystemTime::now());
        let ws = c.websocket(req, None).unwrap();
        expect_open(&ws);
        h.join().unwrap();
        let head = seen.lock().unwrap().clone();
        header(&head, "cookie").map(str::to_string)
    };
    assert_eq!(run(&|r| r.cookie_header = Some("mine=2; x=3".into())), Some("mine=2; x=3".into()));
    assert_eq!(run(&|r| r.cookie_header = Some(String::new())), None);
    jar.clear();
    let third = lean_net::CookiePartition::third_party("https://top.example");
    assert_eq!(run(&|r| r.cookie_partition = Some(third.clone())), None, "the ordinary cookie is out of reach");
    assert_eq!(run(&|r| r.cookie_partition = Some(third.clone())), Some("made=1".into()), "what it set itself is not");
    let bad = WsRequest { cookie_header: Some("a=1\r\nX: y".into()), ..WsRequest::new("ws://127.0.0.1:1/") };
    assert!(matches!(c.websocket(bad, None), Err(NetError::InvalidUrl(_))));
}

#[test]
fn wake_callback_fires_on_empty_to_non_empty_and_may_call_try_recv() {
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "");
        for i in 0..5 {
            send(&mut s, 1, format!("m{i}").as_bytes());
        }
        send(&mut s, 8, &1000u16.to_be_bytes());
        let _ = read_cframe(&mut s);
    });
    let c = client();
    let wakes = Arc::new(AtomicUsize::new(0));
    let cell: Arc<Mutex<Option<Arc<WebSocket>>>> = Arc::default();
    let got: Arc<Mutex<Vec<WsEvent>>> = Arc::default();
    let (w2, cell2, got2) = (wakes.clone(), cell.clone(), got.clone());
    let wake: lean_net::WsWake = Arc::new(move || {
        w2.fetch_add(1, Ordering::SeqCst);
        if let Some(ws) = cell2.lock().unwrap().as_ref() {
            while let Some(e) = ws.try_recv() {
                got2.lock().unwrap().push(e);
            }
        }
    });
    let ws = Arc::new(c.websocket(WsRequest::new(format!("ws://{addr}/")), Some(wake)).unwrap());
    *cell.lock().unwrap() = Some(ws.clone());
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        // Events that arrived before the cell was set are drained here.
        while let Some(e) = ws.try_recv() {
            got.lock().unwrap().push(e);
        }
        if matches!(got.lock().unwrap().last(), Some(WsEvent::Closed { .. })) || Instant::now() > end {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let g = got.lock().unwrap();
    assert_eq!(g.len(), 7, "{g:?}"); // Open, 5 texts, Closed
    assert!(matches!(g[0], WsEvent::Open { .. }));
    assert!(matches!(g.last(), Some(WsEvent::Closed { code: 1000, was_clean: true, .. })));
    assert!(wakes.load(Ordering::SeqCst) >= 1);
    *cell.lock().unwrap() = None;
    srv.join().unwrap();
}

#[test]
fn fragmentation_with_interleaved_ping_and_pong_reply() {
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "");
        s.write_all(&frame(false, false, 1, b"Hel")).unwrap();
        s.write_all(&frame(true, false, 9, b"are-you-there")).unwrap();
        s.write_all(&frame(false, false, 0, b"lo ")).unwrap();
        s.write_all(&frame(true, false, 0, b"world")).unwrap();
        s.write_all(&frame(true, false, 10, b"unsolicited pong")).unwrap();
        let pong = read_cframe(&mut s).unwrap();
        assert_eq!((pong.op, pong.payload.as_slice()), (10, &b"are-you-there"[..]));
        send(&mut s, 8, &1000u16.to_be_bytes());
        let _ = read_cframe(&mut s);
    });
    let ws = open(&client(), addr);
    expect_open(&ws);
    assert_eq!(next(&ws), WsEvent::Text("Hello world".into()));
    assert!(matches!(next(&ws), WsEvent::Closed { code: 1000, was_clean: true, .. }));
    srv.join().unwrap();
}

#[test]
fn server_close_is_answered_with_the_same_code_and_reason_is_reported() {
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "");
        send(&mut s, 8, &[&4001u16.to_be_bytes()[..], b"going away"].concat());
        let f = read_cframe(&mut s).unwrap();
        assert_eq!(f.op, 8);
        assert_eq!(&f.payload[..2], &4001u16.to_be_bytes());
    });
    let ws = open(&client(), addr);
    expect_open(&ws);
    match next(&ws) {
        WsEvent::Closed { code: 4001, reason, was_clean: true } => assert_eq!(reason, "going away"),
        e => panic!("{e:?}"),
    }
    srv.join().unwrap();
}

#[test]
fn close_without_status_and_argument_validation() {
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "");
        let f = read_cframe(&mut s).unwrap();
        assert_eq!((f.op, f.payload.len()), (8, 0));
        send(&mut s, 8, b"");
    });
    let ws = open(&client(), addr);
    expect_open(&ws);
    assert_eq!(ws.close(Some(1001), ""), Err(lean_net::WsCloseError::BadCode));
    assert_eq!(ws.close(Some(2999), ""), Err(lean_net::WsCloseError::BadCode));
    assert_eq!(ws.close(Some(1000), &"x".repeat(124)), Err(lean_net::WsCloseError::ReasonTooLong));
    assert_eq!(ws.ready_state(), WsState::Open);
    ws.close(None, "").unwrap();
    assert!(matches!(next(&ws), WsEvent::Closed { code: 1005, was_clean: true, .. }));
    srv.join().unwrap();
}

#[test]
fn closing_while_connecting_fails_the_connection() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let h = thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let _ = read_head(&mut s); // never answers
        thread::sleep(Duration::from_millis(300));
    });
    let ws = open(&client(), addr);
    ws.close(None, "").unwrap();
    let ev = until_closed(&ws);
    assert!(matches!(ev.last(), Some(WsEvent::Closed { code: 1006, was_clean: false, .. })));
    drop(h); // the server may never have been reached
}

#[test]
fn queued_messages_go_out_before_the_closing_frame() {
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "");
        let a = read_cframe(&mut s).unwrap();
        let b = read_cframe(&mut s).unwrap();
        let c = read_cframe(&mut s).unwrap();
        assert_eq!((a.op, a.payload.as_slice()), (1, &b"one"[..]));
        assert_eq!((b.op, b.payload.as_slice()), (2, &b"two"[..]));
        assert_eq!(c.op, 8);
        send(&mut s, 8, &c.payload);
    });
    let ws = open(&client(), addr);
    expect_open(&ws);
    ws.send_text("one").unwrap();
    ws.send_binary(b"two").unwrap();
    ws.close(Some(1000), "").unwrap();
    assert!(matches!(next(&ws), WsEvent::Closed { code: 1000, was_clean: true, .. }));
    srv.join().unwrap();
}

#[test]
fn large_messages_are_fragmented_and_arrive_whole() {
    let msg: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let m2 = msg.clone();
    let (addr, srv) = serve1(move |mut s| {
        accept(&mut s, "");
        let mut got = Vec::new();
        let mut frames = 0;
        loop {
            let f = read_cframe(&mut s).unwrap();
            frames += 1;
            assert!(f.payload.len() <= 64 * 1024);
            got.extend_from_slice(&f.payload);
            assert_eq!(f.op, if frames == 1 { 2 } else { 0 });
            if f.fin {
                break;
            }
        }
        assert!(frames >= 5);
        assert_eq!(got, m2);
        s.write_all(&frame(true, false, 2, &got)).unwrap();
        let _ = read_cframe(&mut s);
    });
    let ws = open(&client(), addr);
    expect_open(&ws);
    ws.send_binary(&msg).unwrap();
    assert!(ws.buffered_amount() <= msg.len());
    assert_eq!(next(&ws), WsEvent::Binary(msg));
    drop(ws);
    srv.join().unwrap();
}

// ---------------------------------------------------------------- handshake attacks

fn expect_handshake_failure(response: impl FnOnce(&mut TcpStream, &str) + Send + 'static) -> NetError {
    let (addr, srv) = serve1(move |mut s| {
        let head = read_head(&mut s).unwrap();
        let key = header(&head, "sec-websocket-key").unwrap().to_string();
        response(&mut s, &key);
    });
    let ws = open(&client(), addr);
    let e = assert_failed(&ws);
    drop(ws);
    srv.join().unwrap();
    e
}

fn upgrade_response(key: &str, extra: &str) -> String {
    format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n{extra}\r\n", accept_of(key))
}

#[test]
fn handshake_rejections() {
    // Wrong accept value.
    let e = expect_handshake_failure(|s, _| {
        s.write_all(upgrade_response("not the key", "").as_bytes()).unwrap();
    });
    assert!(matches!(e, NetError::Protocol(_)), "{e:?}");
    // 200 instead of 101.
    expect_handshake_failure(|s, _| {
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").unwrap();
    });
    // Redirects are not followed.
    expect_handshake_failure(|s, _| {
        s.write_all(b"HTTP/1.1 302 Found\r\nLocation: ws://127.0.0.1:1/\r\nContent-Length: 0\r\n\r\n").unwrap();
    });
    // A subprotocol that was not offered.
    expect_handshake_failure(|s, k| {
        s.write_all(upgrade_response(k, "Sec-WebSocket-Protocol: surprise\r\n").as_bytes()).unwrap();
    });
    // An extension that was not offered.
    expect_handshake_failure(|s, k| {
        s.write_all(upgrade_response(k, "Sec-WebSocket-Extensions: x-unknown\r\n").as_bytes()).unwrap();
    });
    // Missing Upgrade header.
    expect_handshake_failure(|s, k| {
        let r = upgrade_response(k, "").replace("Upgrade: websocket\r\n", "");
        s.write_all(r.as_bytes()).unwrap();
    });
    // The server hangs up.
    expect_handshake_failure(|_, _| {});
    // A head that never ends: bounded at 32 KiB.
    let e = expect_handshake_failure(|s, _| {
        let _ = s.write_all(b"HTTP/1.1 101 Switching Protocols\r\n");
        let junk = vec![b'a'; 1024];
        for _ in 0..200 {
            if s.write_all(b"X-Pad: ").is_err() || s.write_all(&junk).is_err() || s.write_all(b"\r\n").is_err() {
                break;
            }
        }
    });
    assert!(matches!(e, NetError::Protocol(_)), "{e:?}");
}

#[test]
fn handshake_slow_loris_times_out() {
    let (addr, srv) = serve1(|mut s| {
        let _ = read_head(&mut s);
        for b in b"HTTP/1.1 101 Switching Protocols\r\n" {
            if s.write_all(&[*b]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    });
    let c = Client::new(ClientConfig { connect_timeout: Some(Duration::from_millis(600)), ..ClientConfig::default() });
    let t = Instant::now();
    let ws = open(&c, addr);
    let e = assert_failed(&ws);
    assert_eq!(e, NetError::Timeout);
    assert!(t.elapsed() < Duration::from_secs(5));
    drop(ws);
    srv.join().unwrap();
}

#[test]
fn bad_requests_are_refused_at_once() {
    let c = client();
    let bad = |url: &str| c.websocket(WsRequest::new(url), None).err();
    assert!(matches!(bad("ftp://x/"), Some(NetError::UnsupportedScheme(_))));
    assert!(matches!(bad("ws://x/#frag"), Some(NetError::InvalidUrl(_))));
    assert!(matches!(bad("not a url"), Some(NetError::InvalidUrl(_))));
    let mut r = WsRequest::new("ws://127.0.0.1:1/");
    r.protocols = vec!["a b".into()];
    assert!(matches!(c.websocket(r, None).err(), Some(NetError::InvalidUrl(_))));
    let mut r = WsRequest::new("ws://127.0.0.1:1/");
    r.protocols = vec!["a".into(), "a".into()];
    assert!(c.websocket(r, None).is_err());
    for h in [("Host", "evil"), ("Sec-WebSocket-Key", "x"), ("Upgrade", "x"), ("Cookie", "a=b"), ("X-A", "b\r\nInjected: 1"), ("Bad Name", "x")] {
        let mut r = WsRequest::new("ws://127.0.0.1:1/");
        r.headers = vec![(h.0.into(), h.1.into())];
        assert!(c.websocket(r, None).is_err(), "{h:?}");
    }
    let mut r = WsRequest::new("ws://127.0.0.1:1/");
    r.origin = Some("x\r\nInjected: 1".into());
    assert!(c.websocket(r, None).is_err());
}

#[test]
fn connection_refused_is_an_event_not_a_panic() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    let ws = open(&client(), addr);
    let e = assert_failed(&ws);
    assert!(matches!(e, NetError::Connect(_) | NetError::Io(_)), "{e:?}");
}

#[test]
fn address_policy_blocks_a_loopback_target() {
    let (addr, srv) = serve1(|mut s| {
        let _ = read_head(&mut s);
    });
    let mut req = WsRequest::new(format!("ws://{addr}/"));
    req.addresses = AddressPolicy::AtLeast(AddressSpace::Public);
    let ws = client().websocket(req, None).unwrap();
    let e = assert_failed(&ws);
    assert!(matches!(e, NetError::Blocked(_)), "{e:?}");
    drop(ws);
    // The server never saw a connection.
    drop(TcpStream::connect(addr));
    srv.join().unwrap();
}

// ---------------------------------------------------------------- hostile servers

/// Runs a hostile server action after the handshake and checks the client's view.
fn hostile(action: impl FnOnce(&mut TcpStream) + Send + 'static, limits: WsLimits) -> (Vec<WsEvent>, Vec<CFrame>) {
    let seen: Arc<Mutex<Vec<CFrame>>> = Arc::default();
    let s2 = seen.clone();
    let (addr, srv) = serve1(move |mut s| {
        accept(&mut s, "");
        action(&mut s);
        // Collect what the client sends back until it hangs up.
        s.set_read_timeout(Some(Duration::from_secs(3))).ok();
        while let Some(f) = read_cframe(&mut s) {
            let close = f.op == 8;
            s2.lock().unwrap().push(f);
            if close {
                break;
            }
        }
    });
    let mut req = WsRequest::new(format!("ws://{addr}/"));
    req.limits = limits;
    let ws = client().websocket(req, None).unwrap();
    expect_open(&ws);
    let ev = until_closed(&ws);
    drop(ws);
    srv.join().unwrap();
    let frames = std::mem::take(&mut *seen.lock().unwrap());
    (ev, frames)
}

fn assert_protocol_failure(ev: &[WsEvent], frames: &[CFrame], code: u16) {
    assert!(ev.iter().any(|e| matches!(e, WsEvent::Error(NetError::Protocol(_)))), "{ev:?}");
    assert!(matches!(ev.last(), Some(WsEvent::Closed { code: 1006, was_clean: false, .. })), "{ev:?}");
    let close = frames.iter().find(|f| f.op == 8).unwrap_or_else(|| panic!("no closing frame sent; got {frames:?}"));
    assert_eq!(&close.payload[..2], &code.to_be_bytes());
}

fn small_limits() -> WsLimits {
    WsLimits { max_message_bytes: 1 << 20, max_frame_bytes: 1 << 20, frame_timeout: Duration::from_millis(700), close_timeout: Duration::from_millis(700), ..WsLimits::default() }
}

#[test]
fn hostile_masked_server_frame() {
    let (ev, f) = hostile(|s| s.write_all(&[0x81, 0x85, 1, 2, 3, 4, 0, 0, 0, 0, 0]).unwrap(), small_limits());
    assert_protocol_failure(&ev, &f, 1002);
}

#[test]
fn hostile_oversized_declared_frame_is_refused_before_reading_it() {
    let (ev, f) = hostile(|s| s.write_all(&[0x82, 127, 0, 0, 0, 1, 0, 0, 0, 0]).unwrap(), small_limits()); // 4 GiB declared, no body
    assert_protocol_failure(&ev, &f, 1009);
    let (ev, f) = hostile(|s| s.write_all(&[0x82, 127, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).unwrap(), small_limits());
    assert_protocol_failure(&ev, &f, 1009);
}

#[test]
fn hostile_invalid_utf8_text() {
    let (ev, f) = hostile(|s| send(s, 1, &[b'o', b'k', 0xff, 0xfe]), small_limits());
    assert_protocol_failure(&ev, &f, 1007);
    // Split in the middle of a multi-byte character is fine when completed.
    let (ev, _) = hostile(
        |s| {
            s.write_all(&frame(false, false, 1, &[0xe2, 0x82])).unwrap();
            s.write_all(&frame(true, false, 0, &[0xac])).unwrap();
            send(s, 8, &1000u16.to_be_bytes());
        },
        small_limits(),
    );
    assert_eq!(ev[0], WsEvent::Text("\u{20ac}".into()));
    // Cut in the middle of a character and then ended is not.
    let (ev, f) = hostile(|s| send(s, 1, &[0xe2, 0x82]), small_limits());
    assert_protocol_failure(&ev, &f, 1007);
}

#[test]
fn hostile_fragmented_or_long_control_frames_and_bad_opcodes() {
    let (ev, f) = hostile(|s| s.write_all(&frame(false, false, 9, b"x")).unwrap(), small_limits());
    assert_protocol_failure(&ev, &f, 1002);
    let (ev, f) = hostile(|s| s.write_all(&frame(true, false, 9, &[0u8; 126])).unwrap(), small_limits());
    assert_protocol_failure(&ev, &f, 1002);
    let (ev, f) = hostile(|s| s.write_all(&frame(true, false, 8, &[3, 232, 0xff, 0xfe, 0xfd])).unwrap(), small_limits());
    assert!(ev.iter().any(|e| matches!(e, WsEvent::Error(_))), "{ev:?}");
    assert!(f.iter().any(|x| x.op == 8));
    for op in [3u8, 7, 11, 15] {
        let (ev, f) = hostile(move |s| s.write_all(&frame(true, false, op, b"")).unwrap(), small_limits());
        assert_protocol_failure(&ev, &f, 1002);
    }
}

#[test]
fn hostile_reserved_bits_and_bad_sequences() {
    // RSV1 without a negotiated extension.
    let (ev, f) = hostile(|s| s.write_all(&frame(true, true, 1, b"x")).unwrap(), small_limits());
    assert_protocol_failure(&ev, &f, 1002);
    // RSV2.
    let (ev, f) = hostile(|s| s.write_all(&[0xa1, 0]).unwrap(), small_limits());
    assert_protocol_failure(&ev, &f, 1002);
    // Continuation without a start.
    let (ev, f) = hostile(|s| s.write_all(&frame(true, false, 0, b"x")).unwrap(), small_limits());
    assert_protocol_failure(&ev, &f, 1002);
    // A new data frame in the middle of a fragmented message.
    let (ev, f) = hostile(
        |s| {
            s.write_all(&frame(false, false, 1, b"a")).unwrap();
            s.write_all(&frame(true, false, 1, b"b")).unwrap();
        },
        small_limits(),
    );
    assert_protocol_failure(&ev, &f, 1002);
    // Non-minimal lengths.
    let (ev, f) = hostile(|s| s.write_all(&[0x81, 126, 0, 5, 1, 2, 3, 4, 5]).unwrap(), small_limits());
    assert_protocol_failure(&ev, &f, 1002);
}

#[test]
fn hostile_bad_close_payloads() {
    for payload in [vec![3u8], vec![0x03, 0xe7], vec![0x03, 0xec], vec![0x00, 0x00], vec![0x03, 0xe8, 0xc3, 0x28]] {
        let p = payload.clone();
        let (ev, f) = hostile(move |s| send(s, 8, &p), small_limits());
        assert!(ev.iter().any(|e| matches!(e, WsEvent::Error(NetError::Protocol(_)))), "{payload:?} {ev:?}");
        assert!(matches!(ev.last(), Some(WsEvent::Closed { code: 1006, .. })), "{ev:?}");
        assert!(f.iter().any(|x| x.op == 8), "{payload:?}");
    }
}

#[test]
fn hostile_never_ending_fragments_hit_the_message_limit() {
    let limits = WsLimits { max_message_bytes: 256 * 1024, ..small_limits() };
    let (ev, f) = hostile(
        |s| {
            s.write_all(&frame(false, false, 2, &[1u8; 1000])).unwrap();
            let chunk = frame(false, false, 0, &[7u8; 1000]);
            for _ in 0..10_000 {
                if s.write_all(&chunk).is_err() {
                    break;
                }
            }
        },
        limits,
    );
    assert_protocol_failure(&ev, &f, 1009);
    assert!(!ev.iter().any(|e| matches!(e, WsEvent::Binary(_))));
}

#[test]
fn hostile_zero_length_fragment_flood_hits_the_fragment_limit() {
    let limits = WsLimits { max_fragments: 1000, ..small_limits() };
    let (ev, f) = hostile(
        |s| {
            s.write_all(&frame(false, false, 2, b"")).unwrap();
            let chunk: Vec<u8> = (0..5000).flat_map(|_| frame(false, false, 0, b"")).collect();
            let _ = s.write_all(&chunk);
        },
        limits,
    );
    assert_protocol_failure(&ev, &f, 1009);
}

#[test]
fn hostile_slow_loris_in_the_middle_of_a_frame() {
    let t = Instant::now();
    let (ev, _) = hostile(
        |s| {
            s.write_all(&[0x81, 100]).unwrap();
            s.write_all(b"only a few bytes").unwrap();
            thread::sleep(Duration::from_millis(2500));
        },
        small_limits(),
    );
    assert!(ev.iter().any(|e| matches!(e, WsEvent::Error(NetError::Timeout))), "{ev:?}");
    assert!(matches!(ev.last(), Some(WsEvent::Closed { code: 1006, was_clean: false, .. })));
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

#[test]
fn hostile_tcp_drop_without_closing_handshake() {
    let (ev, _) = hostile(|s| s.shutdown(std::net::Shutdown::Both).unwrap(), small_limits());
    assert!(matches!(ev.last(), Some(WsEvent::Closed { code: 1006, was_clean: false, .. })), "{ev:?}");
    let (ev, _) = hostile(
        |s| {
            send(s, 1, b"last words");
            let _ = s.write_all(&[0x81, 10, b'x']); // half a frame, then gone
            let _ = s.shutdown(std::net::Shutdown::Both);
        },
        small_limits(),
    );
    assert_eq!(ev[0], WsEvent::Text("last words".into()));
    assert!(matches!(ev.last(), Some(WsEvent::Closed { code: 1006, was_clean: false, .. })), "{ev:?}");
}

#[test]
fn hostile_server_never_answers_our_close() {
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "");
        let _ = read_cframe(&mut s); // our closing frame, ignored
        thread::sleep(Duration::from_secs(3));
    });
    let mut req = WsRequest::new(format!("ws://{addr}/"));
    req.limits = small_limits();
    let ws = client().websocket(req, None).unwrap();
    expect_open(&ws);
    let t = Instant::now();
    ws.close(Some(1000), "bye").unwrap();
    assert!(matches!(next(&ws), WsEvent::Closed { code: 1006, was_clean: false, .. }));
    assert!(t.elapsed() < Duration::from_secs(3));
    drop(ws);
    srv.join().unwrap();
}

#[test]
fn hostile_server_goes_on_sending_after_our_close() {
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "");
        let _ = read_cframe(&mut s);
        let many: Vec<u8> = (0..1000).flat_map(|_| frame(true, false, 2, &[7; 100])).collect();
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(8) && s.write_all(&many).is_ok() {}
    });
    let mut req = WsRequest::new(format!("ws://{addr}/"));
    req.limits = small_limits();
    let ws = client().websocket(req, None).unwrap();
    expect_open(&ws);
    let t = Instant::now();
    ws.close(Some(1000), "bye").unwrap();
    assert!(matches!(next(&ws), WsEvent::Closed { code: 1006, was_clean: false, .. }));
    assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    drop(ws);
    srv.join().unwrap();
}

#[test]
fn hostile_ping_flood_is_answered_boundedly() {
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "");
        let ping = frame(true, false, 9, &[b'p'; 125]);
        let burst: Vec<u8> = (0..20_000).flat_map(|_| ping.clone()).collect();
        s.write_all(&burst).unwrap();
        send(&mut s, 8, &1000u16.to_be_bytes());
        s.set_read_timeout(Some(Duration::from_secs(3))).ok();
        let mut pongs = 0;
        while let Some(f) = read_cframe(&mut s) {
            if f.op == 10 {
                pongs += 1;
            }
            if f.op == 8 {
                break;
            }
        }
        // Pongs are coalesced: only the newest unanswered ping is kept.
        assert!(pongs < 20_000, "{pongs}");
    });
    let ws = open(&client(), addr);
    expect_open(&ws);
    assert!(matches!(next(&ws), WsEvent::Closed { code: 1000, .. }));
    srv.join().unwrap();
}

#[test]
fn inbound_back_pressure_stops_reading_until_the_host_drains() {
    let sent = Arc::new(AtomicUsize::new(0));
    let s2 = sent.clone();
    let (addr, srv) = serve1(move |mut s| {
        accept(&mut s, "");
        let m = frame(true, false, 2, &vec![9u8; 16 * 1024]);
        s.set_write_timeout(Some(Duration::from_secs(2))).ok();
        // 64 MiB offered; TCP must fill up long before that if the client stops reading.
        for _ in 0..4096 {
            if s.write_all(&m).is_err() {
                break;
            }
            s2.fetch_add(m.len(), Ordering::SeqCst);
        }
    });
    let mut req = WsRequest::new(format!("ws://{addr}/"));
    req.limits = WsLimits { max_inbound_queue_bytes: 256 * 1024, ..WsLimits::default() };
    let ws = client().websocket(req, None).unwrap();
    expect_open(&ws);
    thread::sleep(Duration::from_millis(1500));
    let stalled = sent.load(Ordering::SeqCst);
    assert!(stalled < 40 << 20, "server could push {stalled} bytes into a client that does not read");
    // Draining lets the rest through.
    let mut n = 0usize;
    let end = Instant::now() + Duration::from_secs(30);
    while n < 4096 && Instant::now() < end {
        match ws.recv_timeout(Duration::from_millis(500)) {
            Some(WsEvent::Binary(b)) => {
                assert_eq!(b.len(), 16 * 1024);
                n += 1;
            }
            Some(WsEvent::Closed { .. }) => break,
            _ => {}
        }
    }
    assert!(n > 100, "{n}");
    drop(ws);
    srv.join().unwrap();
}

/// A server that offers 32 MiB in messages of 16 KiB; counts what it could send.
fn flood() -> (SocketAddr, Arc<AtomicUsize>, thread::JoinHandle<()>) {
    let sent = Arc::new(AtomicUsize::new(0));
    let s2 = sent.clone();
    let (addr, srv) = serve1(move |mut s| {
        accept(&mut s, "");
        let m = frame(true, false, 2, &vec![9u8; 16 * 1024]);
        s.set_write_timeout(Some(Duration::from_secs(20))).ok();
        for _ in 0..2048 {
            if s.write_all(&m).is_err() {
                break;
            }
            s2.fetch_add(m.len(), Ordering::SeqCst);
        }
    });
    (addr, sent, srv)
}

#[test]
fn sockets_share_a_budget() {
    let budget = Arc::new(WsBudget::new(2 << 20));
    let c = client();
    let all: Vec<_> = (0..4)
        .map(|_| {
            let (addr, _, srv) = flood();
            let mut req = WsRequest::new(format!("ws://{addr}/"));
            req.budget = Some(budget.clone());
            (c.websocket(req, None).unwrap(), srv)
        })
        .collect();
    for (ws, _) in &all {
        expect_open(ws);
    }
    thread::sleep(Duration::from_millis(1000));
    // Half of it, and a message of each that was on its way.
    let used = budget.used();
    assert!(used > 1 << 20 && used <= (1 << 20) + 4 * 40 * 1024, "{used}");
    // One gets everything while nobody looks after the others.
    let (first, _) = &all[0];
    for i in 0..2048 {
        assert!(matches!(next(first), WsEvent::Binary(b) if b.len() == 16 * 1024), "message {i}");
    }
    for (ws, srv) in all {
        drop(ws);
        srv.join().unwrap();
    }
    // The task of a dropped socket ends on its own thread.
    let end = Instant::now() + Duration::from_secs(5);
    while budget.used() > 0 && Instant::now() < end {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(budget.used(), 0);
}

#[test]
fn a_message_without_room_ends_its_socket() {
    let budget = Arc::new(WsBudget::new(256 * 1024));
    for compressed in [false, true] {
        let (addr, srv) = serve1(move |mut s| {
            accept(&mut s, if compressed { "Sec-WebSocket-Extensions: permessage-deflate\r\n" } else { "" });
            let data = vec![0u8; 1 << 20];
            let _ = match compressed {
                true => s.write_all(&frame(true, true, 2, &deflate_raw(&data))),
                false => s.write_all(&frame(true, false, 2, &data)),
            };
            if !compressed {
                return; // the reset by what was not read may take the closing frame with it
            }
            s.set_read_timeout(Some(Duration::from_secs(3))).ok();
            let f = read_cframe(&mut s).unwrap();
            assert_eq!((f.op, &f.payload[..2]), (8, &1009u16.to_be_bytes()[..]));
        });
        let mut req = WsRequest::new(format!("ws://{addr}/"));
        req.budget = Some(budget.clone());
        let ws = client().websocket(req, None).unwrap();
        expect_open(&ws);
        let ev = until_closed(&ws);
        assert!(ev.iter().any(|e| matches!(e, WsEvent::Error(NetError::Protocol(_)))), "{ev:?}");
        drop(ws);
        srv.join().unwrap();
    }
}

#[test]
fn outbound_queue_is_bounded() {
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "");
        thread::sleep(Duration::from_millis(1500)); // does not read
    });
    let mut req = WsRequest::new(format!("ws://{addr}/"));
    req.limits = WsLimits { max_outbound_bytes: 1 << 20, ..WsLimits::default() };
    let ws = client().websocket(req, None).unwrap();
    expect_open(&ws);
    let chunk = vec![0u8; 256 * 1024];
    let mut refused = false;
    for _ in 0..400 {
        match ws.send_binary(&chunk) {
            Ok(()) => {}
            Err(WsSendError::QueueFull) => {
                refused = true;
                break;
            }
            Err(e) => panic!("{e:?}"),
        }
    }
    assert!(refused, "a 100 MiB burst was queued without limit");
    assert!(ws.buffered_amount() <= (1 << 20) + chunk.len());
    drop(ws);
    srv.join().unwrap();
}

// ---------------------------------------------------------------- permessage-deflate

fn deflate_raw(data: &[u8]) -> Vec<u8> {
    let mut c = flate2::Compress::new(flate2::Compression::default(), false);
    let mut out = Vec::with_capacity(data.len() + 64);
    c.compress_vec(data, &mut out, flate2::FlushCompress::Sync).unwrap();
    assert!(out.ends_with(&[0, 0, 0xff, 0xff]));
    out.truncate(out.len() - 4);
    out
}

fn inflate_raw(data: &[u8]) -> Vec<u8> {
    let mut d = flate2::Decompress::new(false);
    let mut input = data.to_vec();
    input.extend_from_slice(&[0, 0, 0xff, 0xff]);
    let mut out = Vec::with_capacity(1 << 20);
    d.decompress_vec(&input, &mut out, flate2::FlushDecompress::Sync).unwrap();
    out
}

#[test]
fn permessage_deflate_round_trip() {
    let text = "compress me please ".repeat(500);
    let t2 = text.clone();
    let (addr, srv) = serve1(move |mut s| {
        let head = accept(&mut s, "Sec-WebSocket-Extensions: permessage-deflate; server_no_context_takeover; client_no_context_takeover\r\n");
        let ext = header(&head, "sec-websocket-extensions").unwrap();
        assert!(ext.contains("permessage-deflate") && !ext.contains("client_max_window_bits"), "{ext}");
        let f = read_cframe(&mut s).unwrap();
        assert!(f.rsv1, "large message is compressed");
        assert!(f.payload.len() < t2.len() / 4);
        assert_eq!(inflate_raw(&f.payload), t2.as_bytes());
        // Small message: not compressed.
        let f = read_cframe(&mut s).unwrap();
        assert!(!f.rsv1);
        assert_eq!(f.payload, b"tiny");
        // Answer with a compressed message, twice (no context takeover).
        for _ in 0..2 {
            s.write_all(&frame(true, true, 1, &deflate_raw(t2.as_bytes()))).unwrap();
        }
        s.write_all(&frame(true, false, 1, b"plain")).unwrap();
        send(&mut s, 8, &1000u16.to_be_bytes());
        let _ = read_cframe(&mut s);
    });
    let ws = open(&client(), addr);
    let (_, ext) = expect_open(&ws);
    assert_eq!(ext, "permessage-deflate");
    ws.send_text(&text).unwrap();
    ws.send_text("tiny").unwrap();
    assert_eq!(next(&ws), WsEvent::Text(text.clone()));
    assert_eq!(next(&ws), WsEvent::Text(text));
    assert_eq!(next(&ws), WsEvent::Text("plain".into()));
    assert!(matches!(next(&ws), WsEvent::Closed { code: 1000, .. }));
    srv.join().unwrap();
}

#[test]
fn permessage_deflate_bomb_is_stopped_at_the_message_limit() {
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "Sec-WebSocket-Extensions: permessage-deflate\r\n");
        let bomb = deflate_raw(&vec![0u8; 64 << 20]);
        assert!(bomb.len() < 200_000, "{}", bomb.len());
        s.write_all(&frame(true, true, 2, &bomb)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(3))).ok();
        let f = read_cframe(&mut s).unwrap();
        assert_eq!(f.op, 8);
        assert_eq!(&f.payload[..2], &1009u16.to_be_bytes());
    });
    let mut req = WsRequest::new(format!("ws://{addr}/"));
    req.limits = WsLimits { max_message_bytes: 1 << 20, ..WsLimits::default() };
    let ws = client().websocket(req, None).unwrap();
    expect_open(&ws);
    let ev = until_closed(&ws);
    assert!(ev.iter().any(|e| matches!(e, WsEvent::Error(NetError::Protocol(_)))), "{ev:?}");
    assert!(!ev.iter().any(|e| matches!(e, WsEvent::Binary(_))));
    drop(ws);
    srv.join().unwrap();
}

#[test]
fn permessage_deflate_damaged_stream_and_not_offered() {
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "Sec-WebSocket-Extensions: permessage-deflate\r\n");
        s.write_all(&frame(true, true, 1, &[0xff, 0xff, 0xff, 0x12, 0x34, 0x56])).unwrap();
        let _ = read_cframe(&mut s);
    });
    let ws = open(&client(), addr);
    expect_open(&ws);
    let ev = until_closed(&ws);
    assert!(ev.iter().any(|e| matches!(e, WsEvent::Error(_))), "{ev:?}");
    drop(ws);
    srv.join().unwrap();
    // With deflate switched off the extension must not appear and a server that adds it fails.
    let (addr, srv) = serve1(|mut s| {
        let head = read_head(&mut s).unwrap();
        assert_eq!(header(&head, "sec-websocket-extensions"), None);
        let key = header(&head, "sec-websocket-key").unwrap().to_string();
        s.write_all(upgrade_response(&key, "Sec-WebSocket-Extensions: permessage-deflate\r\n").as_bytes()).unwrap();
    });
    let mut req = WsRequest::new(format!("ws://{addr}/"));
    req.deflate = false;
    let ws = client().websocket(req, None).unwrap();
    assert_failed(&ws);
    drop(ws);
    srv.join().unwrap();
}

// ---------------------------------------------------------------- limits and lifetime

#[test]
fn permits_are_released_on_drop_and_the_per_host_limit_holds() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    l.set_nonblocking(false).unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let a2 = accepted.clone();
    thread::spawn(move || {
        for s in l.incoming().flatten() {
            let a3 = a2.clone();
            thread::spawn(move || {
                let mut s = s;
                accept(&mut s, "");
                a3.fetch_add(1, Ordering::SeqCst);
                let _ = read_cframe(&mut s); // until the client goes
            });
        }
    });
    let c = Client::new(ClientConfig { max_connections_per_host: 2, ..ClientConfig::default() });
    let a = open(&c, addr);
    let b = open(&c, addr);
    expect_open(&a);
    expect_open(&b);
    // The third waits for a permit, bounded by connect_timeout; give it a short wait, then it is still connecting.
    let third = open(&c, addr);
    assert!(third.recv_timeout(Duration::from_millis(600)).is_none());
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    drop(a);
    expect_open(&third);
    assert_eq!(accepted.load(Ordering::SeqCst), 3);
    drop(b);
    drop(third);
}

#[test]
fn many_sockets_share_one_thread() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    thread::spawn(move || {
        for s in l.incoming().flatten() {
            thread::spawn(move || {
                let mut s = s;
                accept(&mut s, "");
                while let Some(f) = read_cframe(&mut s) {
                    if f.op == 8 {
                        break;
                    }
                    send(&mut s, f.op, &f.payload);
                }
            });
        }
    });
    let c = Client::new(ClientConfig { max_connections_per_host: 40, ..ClientConfig::default() });
    let socks: Vec<WebSocket> = (0..32).map(|_| open(&c, addr)).collect();
    for ws in &socks {
        expect_open(ws);
    }
    for (i, ws) in socks.iter().enumerate() {
        ws.send_text(&format!("n{i}")).unwrap();
    }
    for (i, ws) in socks.iter().enumerate() {
        assert_eq!(next(ws), WsEvent::Text(format!("n{i}")));
    }
}

// ---------------------------------------------------------------- wss

#[test]
fn wss_with_a_self_signed_certificate() {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert_der = ck.cert.der().to_vec();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(ck.signing_key.serialize_der()));
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(vec![CertificateDer::from(cert_der.clone())], key).unwrap();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let cfg = Arc::new(cfg);
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let h = thread::spawn(move || {
        let (s, _) = l.accept().unwrap();
        let conn = rustls::ServerConnection::new(cfg).unwrap();
        let mut tls = rustls::StreamOwned::new(conn, s);
        let mut buf = Vec::new();
        let mut b = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            tls.read_exact(&mut b).unwrap();
            buf.push(b[0]);
        }
        let head = String::from_utf8_lossy(&buf).to_string();
        let key = header(&head, "sec-websocket-key").unwrap().to_string();
        tls.write_all(upgrade_response(&key, "").as_bytes()).unwrap();
        tls.write_all(&frame(true, false, 1, b"secure hello")).unwrap();
        tls.flush().unwrap();
        thread::sleep(Duration::from_millis(500));
    });
    // The right root: works.
    let c = Client::new(ClientConfig { test_root_certs: vec![cert_der], ..ClientConfig::default() });
    let ws = c.websocket(WsRequest::new(format!("wss://localhost:{}/", addr.port())), None).unwrap();
    expect_open(&ws);
    assert_eq!(next(&ws), WsEvent::Text("secure hello".into()));
    drop(ws);
    h.join().unwrap();
    // Without the root: a certificate failure, not a plain-text fallback.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let h = thread::spawn(move || {
        let _ = l.accept();
        thread::sleep(Duration::from_millis(300));
    });
    let ws = client().websocket(WsRequest::new(format!("wss://localhost:{}/", addr.port())), None).unwrap();
    let e = assert_failed(&ws);
    assert!(matches!(e, NetError::Tls(_) | NetError::Connect(_) | NetError::Io(_)), "{e:?}");
    h.join().unwrap();
}

// ---------------------------------------------------------------- flushed callback and idle ping

#[test]
fn flushed_callback_reports_what_is_still_queued_without_polling() {
    use std::sync::{Arc, Mutex};
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "");
        for _ in 0..3 {
            let _ = read_cframe(&mut s);
        }
        send(&mut s, 8, &1000u16.to_be_bytes());
        let _ = read_cframe(&mut s);
    });
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let mut req = WsRequest::new(format!("ws://{addr}/"));
    req.on_flushed = Some(lean_net::WsFlushed(Arc::new(move |left| s2.lock().unwrap().push(left))));
    let ws = client().websocket(req, None).unwrap();
    expect_open(&ws);
    ws.send_text("aaaa").unwrap();
    ws.send_text("bb").unwrap();
    ws.send_binary(&[1, 2, 3]).unwrap();
    let t = std::time::Instant::now();
    while seen.lock().unwrap().len() < 3 && t.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(5));
    }
    let got = seen.lock().unwrap().clone();
    assert_eq!(got.len(), 3, "one call per completed message: {got:?}");
    assert_eq!(*got.last().unwrap(), 0, "the last call sees an empty queue");
    assert!(got.windows(2).all(|w| w[0] >= w[1]), "queue only shrinks: {got:?}");
    assert_eq!(ws.buffered_amount(), 0);
    drop(ws);
    srv.join().unwrap();
}

#[test]
fn idle_ping_is_sent_and_a_silent_server_is_cut_off() {
    // A server that answers pings keeps the socket open for several intervals.
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "");
        let mut pings = 0;
        while let Some(f) = read_cframe(&mut s) {
            if f.op == 9 {
                pings += 1;
                send(&mut s, 10, &f.payload);
                if pings == 3 {
                    send(&mut s, 8, &1000u16.to_be_bytes());
                }
            }
            if f.op == 8 {
                break;
            }
        }
        assert!(pings >= 3);
    });
    let mut req = WsRequest::new(format!("ws://{addr}/"));
    req.ping_interval = Some(Duration::from_millis(100));
    req.ping_timeout = Duration::from_millis(400);
    let ws = client().websocket(req, None).unwrap();
    expect_open(&ws);
    let ev = until_closed(&ws);
    assert!(matches!(ev.last(), Some(WsEvent::Closed { code: 1000, .. })), "{ev:?}");
    srv.join().unwrap();

    // A server that never answers: the connection fails after interval + timeout, and not before.
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "");
        thread::sleep(Duration::from_millis(1500));
    });
    let mut req = WsRequest::new(format!("ws://{addr}/"));
    req.ping_interval = Some(Duration::from_millis(100));
    req.ping_timeout = Duration::from_millis(300);
    let ws = client().websocket(req, None).unwrap();
    expect_open(&ws);
    let t = std::time::Instant::now();
    assert!(matches!(assert_failed(&ws), NetError::Timeout));
    let took = t.elapsed();
    assert!(took >= Duration::from_millis(350) && took < Duration::from_millis(1200), "{took:?}");
    srv.join().unwrap();

    // Without the option nothing is ever sent: the server sees no frame in 400 ms.
    let (addr, srv) = serve1(|mut s| {
        accept(&mut s, "");
        s.set_read_timeout(Some(Duration::from_millis(400))).ok();
        assert!(read_cframe(&mut s).is_none());
    });
    let ws = open(&client(), addr);
    expect_open(&ws);
    srv.join().unwrap();
    drop(ws);
}

#[test]
fn sockets_go_through_proxies() {
    for scheme in ["http", "socks5"] {
        let p = proxy_support::start(Some("me:secret"));
        let (addr, t) = serve1(|mut s| {
            let head = accept(&mut s, "");
            assert!(header(&head, "proxy-authorization").is_none());
            let f = read_cframe(&mut s).unwrap();
            send(&mut s, 1, &f.payload);
            let _ = read_cframe(&mut s);
        });
        let c = Client::new(p.client_config(scheme, "me:secret@"));
        let url = format!("ws://a.test:{}/s", addr.port());
        let ws = c.websocket(WsRequest::new(url.clone()), None).unwrap();
        expect_open(&ws);
        ws.send_text("through").unwrap();
        assert!(matches!(next(&ws), WsEvent::Text(t) if t == "through"));
        ws.close(Some(1000), "").unwrap();
        t.join().unwrap();
        assert_eq!(p.log().len(), 1);

        let c = Client::new(p.client_config(scheme, ""));
        assert!(assert_failed(&c.websocket(WsRequest::new(url.clone()), None).unwrap()).is_proxy_auth());
        let mut r = WsRequest::new("ws://10.0.0.1/");
        r.addresses = AddressPolicy::AtLeast(AddressSpace::Public);
        assert!(matches!(assert_failed(&c.websocket(r, None).unwrap()), NetError::Blocked(_)));
    }
}

#[test]
fn handshake_sends_the_selected_user_agent() {
    let (addr, srv) = serve1(|mut s| {
        let head = accept(&mut s, "");
        assert_eq!(header(&head, "user-agent"), Some(lean_net::UserAgent::Chrome.header().as_str()));
        let _ = read_cframe(&mut s);
    });
    let client = Client::new(ClientConfig { user_agent: lean_net::UserAgent::Chrome.header(), ..ClientConfig::default() });
    let ws = open(&client, addr);
    expect_open(&ws);
    drop(ws);
    srv.join().unwrap();
}
