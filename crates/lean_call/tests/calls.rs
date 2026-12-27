//! Two connections of this machine speak to each other, each through its own fenced process, as two
//! pages do. Nothing leaves the machine but STUN between the two sockets.

use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_call::client::{Call, Calls};
use lean_call::words::{Channel, News, Order, State};

struct Side {
    // Before the process: it ends with the last connection.
    call: Call,
    _calls: Calls,
    news: Receiver<News>,
    kept: Vec<News>,
}

fn side(shown: bool) -> Side {
    let (say, news) = channel();
    let say = std::sync::Mutex::new(say);
    let calls = Calls::default();
    let ear = Arc::new(move |n: News| drop(say.lock().unwrap().send(n)));
    let call = calls.open(false, shown, ear).expect("a connection");
    assert!(call.send(Order::Named(Vec::new())));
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
    let (mut a, mut b) = (side(shown), side(shown));
    a.call.send(Order::Channel(chat(2)));
    a.call.send(Order::Offer { restart: false, data: true, lines: Vec::new() });
    let offer = a.text();
    assert!(offer.contains("m=application") && offer.contains("a=mid:0\r\n") && !offer.contains("candidate:"), "{offer}");
    b.call.send(Order::Remote { is_offer: true, text: offer });
    let told = b.until("what was read", |n| match n {
        News::Told(all) => Some(all.clone()),
        News::Failed(why) => panic!("{why}"),
        _ => None,
    });
    assert_eq!((told.len(), told[0].kind.as_str(), told[0].mid.as_str()), (1, "application", "0"));
    b.call.send(Order::Answer(Vec::new()));
    let answer = b.text();
    a.call.send(Order::Remote { is_offer: false, text: answer });
    let (to_b, to_a) = (a.ways(), b.ways());
    assert!(!to_b.is_empty() && !to_a.is_empty());
    for way in to_b.iter().chain(&to_a) {
        // Script learns no address of this machine without a yes for a camera.
        assert_eq!(way.contains(".local "), !shown, "{way}");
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
