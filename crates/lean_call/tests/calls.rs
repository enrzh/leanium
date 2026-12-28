//! Two connections of this machine speak to each other, each through its own fenced process, as two
//! pages do. Nothing leaves the machine but STUN between the two sockets.

use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_call::client::{Call, Calls};
use lean_call::streams::{Dial, Stream};
use lean_call::words::{Channel, Codec, Frame, Kind, Line, News, Order, State};

struct Side {
    // Before the process: it ends with the last connection.
    call: Call,
    _calls: Calls,
    news: Receiver<News>,
    kept: Vec<News>,
}

fn side(shown: bool) -> Side {
    let side = side_by(false, shown, None);
    assert!(side.call.send(Order::Named(Vec::new())));
    side
}

fn side_by(relayed: bool, shown: bool, dial: Option<Dial>) -> Side {
    let (say, news) = channel();
    let say = std::sync::Mutex::new(say);
    let calls = Calls::default();
    if let Some(dial) = dial {
        calls.dial_with(dial);
    }
    let ear = Arc::new(move |n: News| drop(say.lock().unwrap().send(n)));
    let call = calls.open(relayed, shown, ear).expect("a connection");
    Side { call, _calls: calls, news, kept: Vec::new() }
}

impl Side {
    /// The first news that this is something of. The others are kept.
    fn until<T>(&mut self, what: &str, pick: impl Fn(&News) -> Option<T>) -> T {
        if let Some(at) = self.kept.iter().position(|n| pick(n).is_some()) {
            return pick(&self.kept.remove(at)).unwrap();
        }
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let news = self.news.recv_timeout(left).unwrap_or_else(|_| panic!("no {what}; there is {:?}", self.kept));
            match pick(&news) {
                Some(found) => return found,
                None => self.kept.push(news),
            }
        }
    }

    fn text(&mut self) -> String {
        self.until("description", |n| match n {
            News::Text(text, _) => Some(Ok(text.clone())),
            News::Failed(why) => Some(Err(why.clone())),
            _ => None,
        })
        .expect("a description")
    }

    fn ways(&mut self) -> Vec<String> {
        assert!(self.call.send(Order::Gather));
        self.until("end of the ways", |n| (*n == News::Gathered).then_some(()));
        let all = self.kept.iter().filter_map(|n| match n {
            News::Candidate(way) => Some(way.clone()),
            _ => None,
        });
        all.collect()
    }
}

fn chat(number: u32) -> Channel {
    Channel { number, label: "chat".into(), protocol: "p".into(), ordered: true, again: None, lifetime: None, stream: None }
}

fn connected(shown: bool) -> (Side, Side) {
    with_lines(shown, Vec::new())
}

fn with_lines(shown: bool, lines: Vec<Line>) -> (Side, Side) {
    // Script learns no address of this machine without a yes for a camera.
    joined(side(shown), side(shown), lines, |way| assert_eq!(way.contains(".local "), !shown, "{way}"))
}

fn joined(mut a: Side, mut b: Side, lines: Vec<Line>, look: impl Fn(&str)) -> (Side, Side) {
    let has_lines = !lines.is_empty();
    a.call.send(Order::Channel(chat(2)));
    a.call.send(Order::Offer { restart: false, data: true, lines });
    let offer = a.text();
    assert!(offer.contains("m=application") && offer.contains("a=mid:") && !offer.contains("candidate:"), "{offer}");
    b.call.send(Order::Remote { is_offer: true, text: offer });
    let told = b.until("what was read", |n| match n {
        News::Told(all) => Some(all.clone()),
        News::Failed(why) => panic!("{why}"),
        _ => None,
    });
    if !has_lines {
        assert_eq!((told.len(), told[0].kind.as_str()), (1, "application"));
    }
    let back = told.iter().filter(|t| t.kind != "application").map(|t| {
        let kind = if t.kind == "video" { Kind::Video } else { Kind::Audio };
        Line { codecs: vec![], mid: t.mid.clone(), kind, sends: false, receives: true, stream: String::new(), track: String::new(), layers: Vec::new() }
    });
    b.call.send(Order::Answer(back.collect()));
    let answer = b.text();
    a.call.send(Order::Remote { is_offer: false, text: answer });
    let (to_b, to_a) = (a.ways(), b.ways());
    assert!(!to_b.is_empty() && !to_a.is_empty());
    for way in to_b.iter().chain(&to_a) {
        look(way);
    }
    to_b.into_iter().for_each(|way| assert!(b.call.send(Order::Candidate(way))));
    to_a.into_iter().for_each(|way| assert!(a.call.send(Order::Candidate(way))));
    for side in [&mut a, &mut b] {
        side.until("connection", |n| (*n == News::State(State::Connected)).then_some(()));
    }
    (a, b)
}

#[test]
fn two_pages_send_each_other_messages() {
    let (mut a, mut b) = connected(false);
    let open = |n: &News| match n {
        News::Channel(c) => Some(c.clone()),
        _ => None,
    };
    assert_eq!(a.until("channel", open).number, 2);
    let there = b.until("channel", open);
    assert_eq!((there.number, there.label.as_str(), there.protocol.as_str()), (1, "chat", "p"));

    // Longer than one part.
    let long: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
    for (i, part) in long.chunks(65_536).enumerate() {
        a.call.send(Order::Data { channel: 2, binary: true, last: i == 3, bytes: part.to_vec() });
    }
    let mut got = Vec::new();
    while {
        let (last, bytes) = b.until("data", |n| match n {
            News::Data { channel: 1, binary: true, last, bytes } => Some((*last, bytes.clone())),
            _ => None,
        });
        got.extend(bytes);
        !last
    } {}
    assert!(got == long);
    b.call.send(Order::Data { channel: 1, binary: false, last: true, bytes: b"hello".to_vec() });
    a.until("answer", |n| matches!(n, News::Data { channel: 2, binary: false, last: true, bytes } if bytes == b"hello").then_some(()));

    // A second one needs no other offer.
    b.call.send(Order::Channel(chat(2)));
    assert_eq!(a.until("second channel", open).number, 1);
    a.call.send(Order::Shut(2));
    b.until("closed channel", |n| (*n == News::Shut(1)).then_some(()));
    a.call.send(Order::Stats);
    let stats = a.until("numbers", |n| if let News::Stats(s) = n { Some(s.clone()) } else { None });
    assert!(stats.starts_with('{') && !stats.contains("127.0.0.1"), "{stats}");
}

/// Pictures of a camera, in one quality and in two.
#[test]
fn frames_arrive_whole() {
    for layers in [vec![], vec!["l".to_owned(), "h".to_owned()]] {
        let line = Line { codecs: vec![Codec::H264], mid: String::new(), kind: Kind::Video, sends: true, receives: false, stream: "s".into(), track: "t".into(), layers: layers.clone() };
        let (a, mut b) = with_lines(true, vec![line]);
        let names = if layers.is_empty() { vec![String::new()] } else { layers };
        let mid = |side: &Side| side.kept.iter().find_map(|n| if let News::Told(all) = n { all.iter().find(|t| t.kind == "video").map(|t| t.mid.clone()) } else { None });
        let mid = mid(&a).expect("a medium");
        // A picture that needs no other one, cut into several packets.
        let mut bytes = vec![0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f, 1, 0, 0, 0, 1, 0x68, 1, 2, 3, 0, 0, 0, 1, 0x65];
        bytes.extend((0..5000u32).map(|i| (i % 250) as u8 + 1));
        let mut left = names.clone();
        let end = Instant::now() + Duration::from_secs(10);
        let mut time = 0;
        while !left.is_empty() {
            assert!(Instant::now() < end, "nothing of {left:?}");
            for name in &names {
                a.call.send(Order::Frame(Frame { mid: mid.clone(), layer: name.clone(), codec: Codec::H264, time, follows: true, bytes: bytes.clone() }));
            }
            time += 3000;
            std::thread::sleep(Duration::from_millis(33));
            for news in b.news.try_iter() {
                if let News::Frame(f) = news {
                    assert!(f.codec == Codec::H264 && f.bytes.ends_with(&bytes[22..]), "{} bytes", f.bytes.len());
                    left.retain(|n| *n != f.layer);
                }
            }
        }
        b.call.send(Order::Stats);
        assert!(b.until("numbers", |n| if let News::Stats(s) = n { Some(s.clone()) } else { None }).starts_with('{'));
    }
}

#[test]
fn addresses_are_there_after_a_yes() {
    connected(true);
}

#[test]
fn nonsense_fails_alone() {
    let mut a = side(false);
    let failed = |n: &News| if let News::Failed(_) = n { Some(()) } else { None };
    for text in ["", "v=0", "m=", "v=0\r\no=- 1 1 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\nm=audio 9 X\r\n", "\u{0}\u{ffff}"] {
        for is_offer in [true, false] {
            a.call.send(Order::Remote { is_offer, text: text.into() });
            a.until("refusal", failed);
        }
    }
    a.call.send(Order::Answer(Vec::new()));
    a.until("refusal", failed);
    // What belongs to nothing is nothing.
    a.call.send(Order::Data { channel: 8, binary: true, last: true, bytes: vec![1] });
    a.call.send(Order::Shut(8));
    a.call.send(Order::Candidate("candidate:1 1 udp 1 192.0.2.1 9 typ host".into()));
    a.call.send(Order::WantKey("7".into()));
    // Offers that are never answered, again and again.
    a.call.send(Order::Channel(Channel { stream: Some(5), ..chat(2) }));
    a.call.send(Order::Channel(Channel { stream: Some(5), ..chat(4) }));
    a.until("refused channel", |n| (*n == News::Shut(4)).then_some(()));
    for _ in 0..3 {
        a.call.send(Order::Offer { restart: false, data: true, lines: Vec::new() });
        assert!(a.text().contains("m=application"));
    }
}

// ----- a server that passes on, reached by TCP -----

/// MD5 of "user:realm:pass".
const KEY: [u8; 16] = [0x84, 0x93, 0xfb, 0xc5, 0x3b, 0xa5, 0x82, 0xfb, 0x4c, 0x04, 0x4c, 0x45, 0x6b, 0xdc, 0x40, 0xeb];

fn tcp(at: &str, port: u16, tls: bool) -> Option<Box<dyn Stream>> {
    assert!(!tls);
    let stream = TcpStream::connect((at, port)).ok()?;
    stream.set_nonblocking(true).ok()?;
    Some(Box::new(Plain(stream)))
}

struct Plain(TcpStream);

impl Stream for Plain {
    fn read(&mut self) -> Option<Vec<u8>> {
        let mut buffer = [0; 1000];
        match self.0.read(&mut buffer) {
            Ok(0) => None,
            Ok(n) => Some(buffer[..n].to_vec()),
            Err(e) => (e.kind() == ErrorKind::WouldBlock).then(Vec::new),
        }
    }
    fn send(&mut self, bytes: &[u8]) -> bool {
        self.0.write_all(bytes).is_ok()
    }
    fn is_waiting(&self) -> bool {
        false
    }
    fn file(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

/// A message of STUN.
fn message(kind: u16, id: &[u8], values: &[(u16, Vec<u8>)], signed: bool) -> Vec<u8> {
    let mut body = Vec::new();
    for (kind, value) in values {
        body.extend(kind.to_be_bytes());
        body.extend((value.len() as u16).to_be_bytes());
        body.extend(value);
        body.resize(body.len().next_multiple_of(4), 0);
    }
    let length = body.len() + if signed { 24 } else { 0 };
    let mut all = [&kind.to_be_bytes()[..], &(length as u16).to_be_bytes(), &[0x21, 0x12, 0xa4, 0x42], id, &body].concat();
    if signed {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &KEY);
        let tag = ring::hmac::sign(&key, &all);
        all.extend([0, 8, 0, 20]);
        all.extend(tag.as_ref());
    }
    all
}

fn hidden(at: SocketAddr) -> Vec<u8> {
    let IpAddr::V4(ip) = at.ip() else { panic!("{at}") };
    let port = at.port() ^ 0x2112;
    let ip = ip.octets().iter().zip([0x21, 0x12, 0xa4, 0x42]).map(|(a, b)| a ^ b).collect::<Vec<u8>>();
    [&[0, 1][..], &port.to_be_bytes(), &ip].concat()
}

fn value(message: &[u8], wanted: u16) -> Option<&[u8]> {
    let mut rest = &message[20..];
    while rest.len() >= 4 {
        let (kind, length) = (u16::from_be_bytes([rest[0], rest[1]]), usize::from(u16::from_be_bytes([rest[2], rest[3]])));
        if kind == wanted {
            return Some(&rest[4..4 + length]);
        }
        rest = &rest[4 + length.next_multiple_of(4)..];
    }
    None
}

/// Serves one client, and counts what it passes on.
fn pass_on(mut client: TcpStream, passed: &AtomicUsize) -> std::io::Result<()> {
    let relay = Arc::new(UdpSocket::bind("127.0.0.1:0")?);
    let to_client = Arc::new(Mutex::new(client.try_clone()?));
    let (from, back) = (relay.clone(), to_client.clone());
    std::thread::spawn(move || {
        let mut buffer = [0; 2000];
        while let Ok((n, at)) = from.recv_from(&mut buffer) {
            let data = message(0x17, &[7; 12], &[(0x12, hidden(at)), (0x13, buffer[..n].to_vec())], false);
            // In two pieces, as a stream may.
            let mut client = back.lock().unwrap();
            if client.write_all(&data[..9]).and_then(|()| client.write_all(&data[9..])).is_err() {
                return;
            }
        }
    });
    loop {
        let mut head = [0; 20];
        client.read_exact(&mut head)?;
        let mut all = head.to_vec();
        all.resize(20 + usize::from(u16::from_be_bytes([head[2], head[3]])), 0);
        client.read_exact(&mut all[20..])?;
        let (kind, id) = (u16::from_be_bytes([head[0], head[1]]), &head[8..]);
        let answer = match kind {
            0x16 => {
                let (to, data) = (value(&all, 0x12).unwrap(), value(&all, 0x13).unwrap());
                let port = u16::from_be_bytes([to[2], to[3]]) ^ 0x2112;
                assert_eq!(to[4..], [127 ^ 0x21, 0x12, 0xa4, 1 ^ 0x42]);
                passed.fetch_add(1, Ordering::Relaxed);
                relay.send_to(data, ("127.0.0.1", port))?;
                continue;
            }
            _ if value(&all, 8).is_none() => message(kind | 0x110, id, &[(9, vec![0, 0, 4, 1]), (0x14, b"realm".to_vec()), (0x15, b"nonce".to_vec())], false),
            3 => message(0x103, id, &[(0x16, hidden(relay.local_addr()?)), (0x20, hidden(client.peer_addr()?))], true),
            _ => message(kind | 0x100, id, &[], true),
        };
        to_client.lock().unwrap().write_all(&answer)?;
    }
}

#[test]
fn a_server_passes_on_by_tcp_where_nothing_else_works() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("turn:{}?transport=tcp", server.local_addr().unwrap());
    let passed = Arc::new(AtomicUsize::new(0));
    let counts = passed.clone();
    std::thread::spawn(move || {
        for client in server.incoming() {
            let counts = counts.clone();
            std::thread::spawn(move || pass_on(client.unwrap(), &counts));
        }
    });
    let side = || {
        let side = side_by(true, false, Some(Arc::new(tcp)));
        side.call.send(Order::Named(vec![[url.clone(), "user".into(), "pass".into()]]));
        side
    };
    let (mut a, mut b) = joined(side(), side(), Vec::new(), |way| assert!(way.contains(" typ relay "), "{way}"));
    let open = |n: &News| matches!(n, News::Channel(_)).then_some(());
    a.until("channel", open);
    b.until("channel", open);
    let long: Vec<u8> = (0..50_000u32).map(|i| i as u8).collect();
    a.call.send(Order::Data { channel: 2, binary: true, last: true, bytes: long.clone() });
    b.until("data", |n| matches!(n, News::Data { bytes, .. } if *bytes == long).then_some(()));
    assert!(passed.load(Ordering::Relaxed) > 40);

    // One that is not there is no way, and the page hears of the end.
    let mut c = side_by(true, false, Some(Arc::new(|_: &str, _, _| None)));
    c.call.send(Order::Named(vec![[url, "user".into(), "pass".into()]]));
    c.call.send(Order::Channel(chat(2)));
    c.call.send(Order::Offer { restart: false, data: true, lines: Vec::new() });
    c.text();
    assert!(c.ways().is_empty());
}

#[test]
fn vp8_only_offer_can_be_received_but_not_sent() {
    let (mut a, mut b) = (side(true), side(true));
    let line = Line {
        mid: String::new(),
        kind: Kind::Video,
        sends: true,
        receives: true,
        stream: "s".into(),
        track: "t".into(),
        layers: vec![],
        codecs: vec![Codec::Vp8],
    };
    a.call.send(Order::Offer {
        restart: false,
        data: false,
        lines: vec![line],
    });
    b.call.send(Order::Remote {
        is_offer: true,
        text: a.text(),
    });
    let video = b.until("video", |n| match n {
        News::Told(all) => all.iter().find(|t| t.kind == "video").cloned(),
        News::Failed(why) => panic!("{why}"),
        _ => None,
    });
    assert!(video.sends && !video.receives);
}

#[test]
fn each_peer_can_order_the_video_payloads() {
    let (mut a, mut b) = (side(true), side(true));
    let video = |mid, codecs| Line {
        mid, kind: Kind::Video, sends: true, receives: true, stream: "s".into(), track: "t".into(), layers: vec![], codecs,
    };
    let first = |sdp: &str, codec: &str| {
        let line = sdp.lines().find(|line| line.starts_with("m=video ")).unwrap();
        let pt = line.split_ascii_whitespace().nth(3).unwrap();
        let prefix = format!("a=rtpmap:{pt} {codec}/");
        assert!(sdp.lines().any(|line| line.starts_with(&prefix)), "{sdp}");
    };
    let lines = vec![video(String::new(), vec![Codec::Vp8, Codec::H264])];
    a.call.send(Order::Offer { restart: false, data: false, lines });
    let offer = a.text();
    first(&offer, "VP8");
    b.call.send(Order::Remote { is_offer: true, text: offer });
    let mid = b.until("video", |n| match n {
        News::Told(all) => all.iter().find(|t| t.kind == "video").map(|t| t.mid.clone()),
        News::Failed(why) => panic!("{why}"),
        _ => None,
    });
    b.call.send(Order::Answer(vec![video(mid, vec![Codec::H264, Codec::Vp8])]));
    let answer = b.text();
    first(&answer, "H264");
    a.call.send(Order::Remote { is_offer: false, text: answer });
    a.until("answer", |n| match n {
        News::Told(_) => Some(()),
        News::Failed(why) => panic!("{why}"),
        _ => None,
    });
}
