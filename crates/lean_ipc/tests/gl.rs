//! The messages of WebGL.

mod common;

use common::{bytes, Random};
use lean_ipc::frame::encode;
use lean_ipc::gl::{Extra, Look, News, Order, Reply, Step, FULL, MAX_ANSWER, MAX_INLINE, MAX_NUMBERS, MAX_PIECE, MAX_STEPS, MAX_TEXT};
use lean_ipc::{still, Fault, Frames, Message};

/// With as many open files as it wants.
fn all_of<M: Message>(message: &M) -> Vec<u8> {
    let files = usize::from(M::rule(message.kind()).unwrap().handles);
    encode(1, message, files).unwrap().0
}

fn one<M: Message>(data: &[u8], files: usize) -> Result<Option<M>, Fault> {
    let mut frames = Frames::default();
    let file = || std::fs::File::open("/dev/null").unwrap().into();
    frames.push(data, &mut std::iter::repeat_with(file).take(files).collect());
    frames.next().map(|e| e.map(|e| e.message))
}

fn step(call: u16, numbers: &[f64], extra: Extra) -> Step {
    Step { call, numbers: numbers.to_vec(), extra }
}

fn orders() -> Vec<Order> {
    vec![
        Order::Open { size: [300, 0], look: Look { alpha: true, preserve: true, ..Look::default() }, site: 1 << 40 },
        Order::Memory(1 << 20),
        Order::Long(5),
        Order::Data(vec![3; MAX_PIECE]),
        Order::Steps(vec![]),
        Order::Steps(vec![step(3, &[1.5, -0.0, f64::MAX, f64::INFINITY], Extra::None), step(70, &[], Extra::Text("ä".into())), step(9, &[2.0; MAX_NUMBERS], Extra::Sent)]),
        Order::Steps(vec![step(0, &[], Extra::None); MAX_STEPS]),
        Order::Ask(step(65, &[1.0; MAX_NUMBERS], Extra::Bytes(vec![7; MAX_INLINE]))),
        Order::Show,
        Order::Painted,
        Order::Close,
    ]
}

fn news() -> Vec<News> {
    let replies = [
        Reply::None,
        Reply::Bool(true),
        Reply::Number(-1.5),
        Reply::Numbers(vec![1e300; MAX_ANSWER]),
        Reply::Text("x".repeat(MAX_TEXT)),
        Reply::Info("a[0]".into(), 3, 0x8b52),
        Reply::Sent,
    ];
    let rest = [
        News::Opened([1, 8192]),
        News::Refused,
        News::Memory(77),
        News::Done(1 << 33),
        News::Busy,
        News::Piece(vec![1, 2]),
        News::Shown { size: [5, 6], premultiplied: true },
        News::Nothing,
        News::Retry,
        News::Lost(true),
        News::Closed(false),
    ];
    replies.into_iter().map(News::Answer).chain(rest).collect()
}

#[test]
fn there_and_back() {
    for m in orders() {
        let files = usize::from(matches!(m, Order::Memory(_)));
        assert_eq!(one(&all_of(&m), files), Ok(Some(m.clone())));
        // From a page to the browser they are the same.
        assert_eq!(one(&all_of(&still::Up::Gl(m.clone())), files), Ok(Some(still::Up::Gl(m))));
    }
    for m in news() {
        let files = usize::from(matches!(m, News::Memory(_)));
        assert_eq!(one(&all_of(&m), files), Ok(Some(m.clone())));
        assert_eq!(one(&all_of(&still::Down::Gl(m.clone())), files), Ok(Some(still::Down::Gl(m))));
    }
    // A number that is none stays one.
    let Ok(Some(Order::Ask(got))) = one(&all_of(&Order::Ask(step(1, &[f64::NAN], Extra::None))), 0) else { panic!() };
    assert!(got.numbers[0].is_nan());
    // One more step fits when they are nearly full.
    let long = step(1, &[0.0; MAX_NUMBERS], Extra::Bytes(vec![0; MAX_INLINE]));
    let mut steps = vec![long.clone(); FULL / long.size()];
    steps.push(long);
    assert!(encode(1, &Order::Steps(steps), 0).is_ok());
}

#[test]
fn what_cannot_be_is_refused() {
    let wrong = |o: &Order| encode(1, o, 0).map_or_else(Err, |b| one::<Order>(&b.0, 0)).is_err();
    assert!(wrong(&Order::Ask(step(1, &[0.0; MAX_NUMBERS + 1], Extra::None))));
    assert!(wrong(&Order::Ask(step(1, &[0.0; 300], Extra::None))));
    assert!(wrong(&Order::Ask(step(1, &[], Extra::Bytes(vec![0; MAX_INLINE + 1])))));
    assert!(wrong(&Order::Steps(vec![step(0, &[], Extra::None); MAX_STEPS + 1])));
    assert!(wrong(&Order::Data(vec![0; MAX_PIECE + 1])));
    for m in [News::Opened([0, 1]), News::Opened([1, 8193]), News::Shown { size: [9000, 1], premultiplied: false }, News::Answer(Reply::Numbers(vec![0.0; MAX_ANSWER + 1]))] {
        assert!(one::<News>(&bytes(1, &m), 0).is_err(), "{m:?}");
    }
    // Memory comes with its file, and nothing else with one.
    assert_eq!(one::<Order>(&all_of(&Order::Memory(1)), 0), Err(Fault::Handles));
    assert!(encode(1, &Order::Show, 1).is_err() && encode(1, &News::Memory(1), 0).is_err());
    // An attribute that there is none of.
    let mut open = bytes(1, &orders()[0]);
    open[lean_ipc::frame::HEAD + 8] = 1 << 7;
    assert!(one::<Order>(&open, 0).is_err());
}

#[test]
fn any_bytes_are_a_message_or_a_fault() {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let short = |b: &Vec<u8>| b.len() < 4096;
    let from = [orders().iter().map(all_of).filter(short).collect::<Vec<_>>(), news().iter().map(all_of).filter(short).collect()];
    for _ in 0..40_000 {
        let way = random.below(2);
        let mut data = from[way][random.below(from[way].len())].clone();
        for _ in 0..=random.below(3) {
            let at = random.below(data.len());
            data[at] = random.next() as u8;
        }
        data.truncate(data.len() - random.below(4).min(data.len()));
        let files = random.below(2);
        if way == 0 {
            if let Ok(Some(Order::Steps(steps))) = one::<Order>(&data, files) {
                assert!(steps.len() <= MAX_STEPS && steps.iter().all(|s| s.numbers.len() <= MAX_NUMBERS));
            }
            let _ = one::<still::Up>(&data, files);
        } else {
            let _ = one::<News>(&data, files);
            let _ = one::<still::Down>(&data, files);
        }
    }
}
