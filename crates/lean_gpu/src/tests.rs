//! The browser's side against a process that is none: it says what the tests want.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_ipc::devices::{asked, question};
use lean_ipc::gl::{Extra, Look, News, Order, Reply, Step, MAX_NUMBERS};
use lean_ipc::control::Sent;
use lean_ipc::{Envelope, FromBrowser, FromHelper, Port};
use lean_paint::webgl::{Answer, Call, Data};

use crate::context::Context;
use crate::office::{Begun, Office, Times, MOST_DEATHS};
use crate::own::Own;
use crate::record::{asks, fits, wants, Record};
use crate::relay::Relay;
use crate::{INVALID_OPERATION, INVALID_VALUE, OUT_OF_MEMORY};

const SOON: Duration = Duration::from_millis(300);
const LATE: Duration = Duration::from_secs(20);

/// An office whose process does this with every order: it gets the way back, and what the order is about. False ends it.
fn office(times: Times, peer: impl Fn(&Port, u64, Order) -> bool + Send + Sync + 'static) -> (Office, Arc<AtomicUsize>) {
    let started = Arc::new(AtomicUsize::new(0));
    let (peer, count) = (Arc::new(peer), started.clone());
    let start = move || {
        count.fetch_add(1, Ordering::SeqCst);
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let (port, from) = lean_ipc::connect(ours, LATE).unwrap();
        let (back, mut orders) = lean_ipc::connect(theirs, LATE).unwrap();
        let peer = peer.clone();
        std::thread::spawn(move || {
            while let Ok(Some(Envelope { about, message: Sent::Own(order), .. })) = orders.next::<FromBrowser<Order>>() {
                if !peer(&back, about, order) {
                    break;
                }
            }
            back.flush(SOON);
            back.close();
        });
        Ok(Begun { helper: None, port, from })
    };
    (Office::new(Box::new(start), times), started)
}

fn times() -> Times {
    Times { silence: LATE, longest: LATE, idle: LATE, look: Duration::from_millis(10) }
}

fn say(port: &Port, about: u64, news: News) -> bool {
    port.send(about, &FromHelper::Own(news)).is_ok()
}

/// What a process says that is in order.
fn good(port: &Port, about: u64, order: Order) -> bool {
    let news = match order {
        Order::Open { size, .. } => News::Opened(size),
        Order::Ask(step) => News::Answer(match Call::new(step.call.into()).unwrap() {
            Call::getError => Reply::Number(0.0),
            Call::resize => Reply::Numbers(step.numbers),
            _ => Reply::None,
        }),
        Order::Show => News::Shown { size: [2, 2], premultiplied: true },
        Order::Close => News::Closed(false),
        _ => News::Done(5),
    };
    say(port, about, news)
}

fn open(office: &Office, site: &str) -> Option<Context> {
    Context::with(2, 2, Look::default(), site, Some(office.clone()))
}

fn error(c: &mut Context) -> f64 {
    match c.call(Call::getError, &[], Data::None) {
        Answer::Number(v) => v,
        other => panic!("{other:?}"),
    }
}

fn until(what: &str, mut is: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is() {
        assert!(start.elapsed() < LATE, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn calls_are_collected_and_answers_waited_for() {
    let (tell, seen) = mpsc::channel();
    let tell = std::sync::Mutex::new(tell);
    let (office, started) = office(times(), move |port, about, order| {
        tell.lock().unwrap().send(order.clone()).unwrap();
        good(port, about, order)
    });
    let mut c = open(&office, "a").unwrap();
    let mut other = open(&office, "a").unwrap();
    assert_eq!((c.size(), started.load(Ordering::SeqCst)), ((2, 2), 1));
    c.call(Call::clearColor, &[1.0; 4], Data::None);
    c.call(Call::clear, &[16384.0], Data::None);
    assert_eq!(error(&mut c), 0.0);
    // Long data goes before its call.
    c.call(Call::bufferData, &[1.0, 2.0], Data::Bytes(vec![7; 3 << 20]));
    assert_eq!(c.call(Call::resize, &[4.0, 4.0], Data::None), Answer::Numbers(vec![4.0, 4.0]));
    assert_eq!((c.size(), c.bytes()), ((4, 4), 5));
    let shown = c.show().map(|f| (f.width, f.height, f.premultiplied, f.row(1, &mut [0; 8]), f.row(2, &mut [0; 8]), f.row(0, &mut [0; 9])));
    assert_eq!(shown, Some((2, 2, true, true, false, false)));
    c.painted();
    c.painted();
    drop(c);
    assert_eq!(error(&mut other), 0.0);
    let kinds: Vec<String> = seen.try_iter().map(|o| match o {
        Order::Steps(steps) => format!("steps {}", steps.len()),
        Order::Data(bytes) => format!("data {}", bytes.len() >> 20),
        o => format!("{o:?}").split([' ', '(']).next().unwrap().to_owned(),
    }).collect();
    let wanted = "Open Open steps 2 Ask Long data 1 data 1 data 1 steps 1 Ask Memory Show Painted Close Ask";
    assert_eq!(kinds.join(" "), wanted);
}

#[test]
fn what_cannot_be_ends_the_process_and_nothing_else() {
    type Lie = fn(&Port, u64, Order) -> bool;
    let lies: [(&str, Lie); 9] = [
        ("a wrong number", |p, about, _| say(p, about + 1, News::Done(0))),
        ("an unknown context", |p, _, _| say(p, question(77, 1).unwrap(), News::Done(0))),
        ("no answer", |p, about, _| say(p, about, News::Done(0))),
        ("a wrong type", |p, about, _| say(p, about, News::Answer(Reply::Text("0".into())))),
        ("bytes", |p, about, _| say(p, about, News::Piece(vec![1]))),
        ("memory", |p, about, _| {
            let file = std::fs::File::open("/dev/null").unwrap();
            p.send_with(about, &FromHelper::Own(News::Memory(1)), vec![file.into()]).is_ok()
        }),
        ("lost twice", |p, about, _| say(p, about, News::Lost(false)) && say(p, about, News::Lost(false))),
        ("no message", |p, _, _| p.send(0, &lean_ipc::Answer::Refused("x".into())).is_ok()),
        ("the end", |_, _, _| false),
    ];
    for (name, lie) in lies {
        let (office, _) = office(times(), move |port, about, order| match order {
            Order::Ask(_) => lie(port, about, order),
            order => good(port, about, order),
        });
        let (mut a, mut b) = (open(&office, "a").unwrap(), open(&office, "b").unwrap());
        assert_eq!(error(&mut a), f64::from(crate::CONTEXT_LOST), "{name}");
        assert_eq!((error(&mut a), a.is_lost()), (0.0, true), "{name}");
        a.call(Call::fail, &[1282.0], Data::None);
        assert_eq!(error(&mut a), 1282.0);
        assert!(a.show().is_none() && a.call(Call::is, &[0.0, 1.0], Data::None) == Answer::None);
        until(name, || {
            b.call(Call::sync, &[], Data::None);
            b.is_lost()
        });
        // It was at work for one site only.
        assert!(a.had_trouble() && !b.had_trouble(), "{name}");
        assert!(open(&office, "a").is_none(), "{name}");
        assert!(open(&office, "b").is_some(), "{name}");
    }
}

#[test]
fn pictures_must_fit_their_memory() {
    for (size, fits) in [([64, 64], true), ([8192, 8192], false)] {
        let (office, _) = office(times(), move |port, about, order| match order {
            Order::Show => say(port, about, News::Shown { size, premultiplied: false }),
            order => good(port, about, order),
        });
        let mut c = open(&office, "a").unwrap();
        // The memory is a little larger than 2 by 2.
        assert_eq!((c.show().is_some(), c.is_lost()), (fits, !fits));
    }
}

#[test]
fn who_hangs_is_blamed_unless_there_are_two() {
    let quick = Times { silence: SOON, ..times() };
    let hang = |port: &Port, about: u64, order: Order| match order {
        Order::Ask(_) => true,
        order => good(port, about, order),
    };
    let (one, _) = office(quick, hang);
    let (mut a, mut b) = (open(&one, "a").unwrap(), open(&one, "b").unwrap());
    error(&mut a);
    until("the other is lost", || b.show().is_none() && b.is_lost());
    assert!(open(&one, "a").is_none() && open(&one, "b").is_some());

    let (two, _) = office(quick, hang);
    let (mut a, mut b) = (open(&two, "a").unwrap(), open(&two, "b").unwrap());
    let ask = |c: &mut Context| error(c);
    std::thread::scope(|s| {
        s.spawn(|| ask(&mut a));
        s.spawn(|| ask(&mut b));
    });
    assert!(a.is_lost() && b.is_lost());
    // Both began within the same look, or nearly: at least one of them may go on.
    assert!(open(&two, "a").is_some() || open(&two, "b").is_some());
}

#[test]
fn a_sign_of_life_is_not_enough_for_ever() {
    let busy = Times { silence: SOON, longest: SOON * 4, ..times() };
    let (office, _) = office(busy, |port, about, order| match order {
        Order::Ask(_) => {
            let port = port.clone();
            std::thread::spawn(move || while say(&port, about, News::Busy) { std::thread::sleep(SOON / 10) });
            true
        }
        order => good(port, about, order),
    });
    let mut c = open(&office, "a").unwrap();
    let start = Instant::now();
    assert_eq!(error(&mut c), f64::from(crate::CONTEXT_LOST));
    assert!(start.elapsed() >= SOON * 3);
}

#[test]
fn after_some_deaths_there_is_no_other_process() {
    let (office, started) = office(times(), |port, about, order| !matches!(order, Order::Ask(_)) && good(port, about, order));
    for i in 0..MOST_DEATHS {
        error(&mut open(&office, &format!("site {i}")).unwrap());
    }
    assert!(open(&office, "another").is_none());
    assert_eq!(started.load(Ordering::SeqCst), MOST_DEATHS);
}

#[test]
fn it_ends_when_nobody_needs_it() {
    let (office, started) = office(Times { idle: SOON, ..times() }, good);
    assert!(!office.runs());
    let c = open(&office, "a").unwrap();
    std::thread::sleep(SOON * 2);
    assert!(office.runs());
    drop(c);
    until("it ends", || !office.runs());
    // That is not a death.
    for _ in 0..MOST_DEATHS + 1 {
        drop(open(&office, "a").unwrap());
        until("it ends", || !office.runs());
    }
    assert_eq!(started.load(Ordering::SeqCst), MOST_DEATHS + 2);
}

#[test]
fn trouble_that_is_told_stays_with_the_site() {
    let (office, _) = office(times(), |port, about, order| match order {
        Order::Steps(_) => say(port, about, News::Lost(true)) && say(port, about, News::Done(0)),
        order => good(port, about, order),
    });
    let mut c = open(&office, "a").unwrap();
    c.call(Call::sync, &[], Data::None);
    until("it is lost", || {
        error(&mut c);
        c.is_lost()
    });
    assert!(c.had_trouble() && office.runs());
    assert!(open(&office, "a").is_none() && open(&office, "b").is_some());
}

fn step(call: Call, numbers: &[f64]) -> Step {
    Step { call: call as u16, numbers: numbers.to_vec(), extra: Extra::None }
}

#[test]
fn a_context_has_only_its_own_objects() {
    let mut r = Record::default();
    let mut check = |call: Call, numbers: &[f64]| r.check(call, &step(call, numbers));
    assert_eq!(check(Call::bindBuffer, &[1.0, 7.0]), Err(INVALID_OPERATION));
    assert_eq!(check(Call::create, &[0.0, 7.0]), Ok(()));
    assert_eq!(check(Call::create, &[0.0, 7.0]), Err(INVALID_VALUE));
    assert_eq!(check(Call::create, &[0.0, 0.0]), Err(INVALID_VALUE));
    assert_eq!(check(Call::create, &[4e9, 8.0]), Err(INVALID_VALUE));
    assert_eq!(check(Call::bindBuffer, &[1.0, 7.0]), Ok(()));
    assert_eq!(check(Call::bindBuffer, &[1.0, 0.0]), Ok(()));
    // Of another kind.
    assert_eq!(check(Call::bindTexture, &[1.0, 7.0]), Err(INVALID_OPERATION));
    assert_eq!(check(Call::remove, &[0.0, 7.0]), Ok(()));
    assert_eq!(check(Call::bindBuffer, &[1.0, 7.0]), Err(INVALID_OPERATION));
    assert_eq!(check(Call::remove, &[0.0, 7.0]), Err(INVALID_OPERATION));
    assert_eq!(check(Call::linkProgram, &[f64::NAN]), Ok(()));
    assert_eq!(check(Call::linkProgram, &[-3.0]), Ok(()));
    assert_eq!(check(Call::linkProgram, &[1e99]), Err(INVALID_VALUE));
    // Shaders that are deleted are still in use.
    assert_eq!(check(Call::create, &[4.0, 9.0]), Ok(()));
    assert_eq!(check(Call::remove, &[4.0, 9.0]), Ok(()));
    assert_eq!(check(Call::getShaderSource, &[9.0]), Ok(()));
    for i in 0..1024 {
        assert_eq!(check(Call::create, &[4.0, 10.0 + f64::from(i)]), Ok(()));
    }
    assert_eq!(check(Call::create, &[4.0, 5000.0]), Err(OUT_OF_MEMORY));
    assert_eq!(check(Call::readPixels, &[]), Err(INVALID_VALUE));
    assert_eq!(check(Call::readPixels, &[0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 2.0]), Ok(()));
    for (kind, call, numbers) in [(6.0, Call::bindVertexArray, [7.0, 0.0]), (7.0, Call::bindSampler, [0.0, 7.0]), (8.0, Call::getQueryParameter, [7.0, 0.0]), (10.0, Call::bindTransformFeedback, [0.0, 7.0])] {
        assert_eq!(check(call, &numbers), Err(INVALID_OPERATION));
        assert_eq!(check(Call::create, &[kind, 7.0]), Ok(()));
        assert_eq!(check(call, &numbers), Ok(()));
        assert_eq!(check(Call::remove, &[kind, 7.0]), Ok(()));
        assert_eq!(check(call, &numbers), Err(INVALID_OPERATION));
    }
    assert_eq!(check(Call::create, &[11.0, 7.0]), Err(INVALID_VALUE));
}

#[test]
fn answers_have_the_type_of_their_question() {
    assert!(fits(Call::getError, &Reply::Number(0.0), None, 0) && !fits(Call::getError, &Reply::Bool(true), None, 0));
    assert!(fits(Call::readPixels, &Reply::Sent, Some(4), 4) && !fits(Call::readPixels, &Reply::Sent, Some(4), 3));
    assert!(fits(Call::readPixels, &Reply::None, Some(4), 0) && !fits(Call::readPixels, &Reply::None, Some(4), 4));
    assert!(!fits(Call::getUniform, &Reply::Sent, None, 0));
    let size = |w: f64, h: f64| fits(Call::resize, &Reply::Numbers(vec![w, h]), None, 0);
    assert!(size(1.0, 8192.0) && !size(0.0, 1.0) && !size(1.0, 8193.0) && !size(f64::NAN, 1.0));
    // Each call of a page is of one kind.
    assert!(asks(Call::getAttachedShaders, &[]) && !asks(Call::drawArrays, &[]) && !asks(Call::fail, &[]));
    let calls = (0..).map_while(Call::new);
    let silent: Vec<Call> = calls.filter(|c| format!("{c:?}").starts_with("get") && !asks(*c, &[])).collect();
    assert!(silent.is_empty(), "{silent:?}");
    // Pixels that stay in the process are not waited for.
    assert!(asks(Call::readPixels, &[0.0; 6]) && !asks(Call::readPixels, &[0.0, 0.0, 1.0, 1.0, 6408.0, 5121.0, 2.0, 0.0]));
    assert_eq!(wants(Call::getBufferSubData, &[34962.0, 0.0, 8.0], 0), Some(8));
    assert_eq!(wants(Call::getBufferSubData, &[34962.0, 0.0, f64::INFINITY], 0), Some(lean_ipc::gl::MAX_DATA));
}

/// A page, as the browser sees it, and what it gets.
fn page(office: &Office) -> (Relay, Receiver<(u32, u64, News, bool)>) {
    let (tell, news) = mpsc::channel();
    let relay = Relay::new("page".into(), move |about, news, file| {
        let (id, number) = asked(about);
        tell.send((id, number, news, file.is_some())).is_ok()
    });
    (relay.within(office.clone()), news)
}

fn about(id: u32, number: u64) -> u64 {
    question(id, number).unwrap()
}

fn opened(relay: &mut Relay, news: &Receiver<(u32, u64, News, bool)>, id: u32) {
    relay.hear(about(id, 1), Order::Open { size: [2, 2], look: Look::default(), site: 99 });
    assert_eq!(news.recv_timeout(LATE).unwrap(), (id, 1, News::Opened([2, 2]), false));
}

#[test]
fn a_page_process_gets_what_is_its_own() {
    let (office, _) = office(times(), good);
    let (mut relay, news) = page(&office);
    opened(&mut relay, &news, 3);
    relay.hear(about(3, 2), Order::Steps(vec![step(Call::clear, &[1.0])]));
    assert_eq!(news.recv_timeout(LATE).unwrap(), (3, 2, News::Done(5), false));
    relay.hear(about(3, 3), Order::Show);
    let (id, number, memory, file) = news.recv_timeout(LATE).unwrap();
    assert!(matches!(memory, News::Memory(_)) && (id, number, file) == (3, 3, true));
    assert_eq!(news.recv_timeout(LATE).unwrap(), (3, 3, News::Shown { size: [2, 2], premultiplied: true }, false));
    // Not a second one with the same number, nor more than its share.
    relay.hear(about(3, 1), Order::Open { size: [2, 2], look: Look::default(), site: 0 });
    assert_eq!(news.recv_timeout(LATE).unwrap().2, News::Refused);
    for id in 10..17 {
        opened(&mut relay, &news, id);
    }
    relay.hear(about(20, 1), Order::Open { size: [2, 2], look: Look::default(), site: 0 });
    assert_eq!(news.recv_timeout(LATE).unwrap().2, News::Refused);
    // It is over when the page is.
    drop(relay);
    until("the thread ends", || news.recv_timeout(SOON) == Err(mpsc::RecvTimeoutError::Disconnected));
}

#[test]
fn a_page_process_that_breaks_the_rules_loses_the_context() {
    let long = Step { extra: Extra::Sent, ..step(Call::bufferData, &[]) };
    let wrong: Vec<(&str, Vec<Order>)> = vec![
        ("memory", vec![Order::Memory(5)]),
        ("a question among others", vec![Order::Steps(vec![step(Call::getError, &[])])]),
        ("no question", vec![Order::Ask(step(Call::clear, &[]))]),
        ("no call", vec![Order::Steps(vec![Step { call: 999, numbers: vec![], extra: Extra::None }])]),
        ("numbers", vec![Order::Steps(vec![step(Call::clear, &[0.0; MAX_NUMBERS + 1])])]),
        ("data of nobody", vec![Order::Data(vec![1])]),
        ("nothing sent", vec![Order::Steps(vec![long.clone()])]),
        ("not all sent", vec![Order::Long(5), Order::Data(vec![1; 4]), Order::Steps(vec![long.clone()])]),
        ("more than announced", vec![Order::Long(5), Order::Data(vec![1; 6])]),
        ("too long", vec![Order::Long(u32::MAX)]),
        ("twice", vec![Order::Long(1), Order::Data(vec![1]), Order::Steps(vec![long.clone(), long])]),
    ];
    let (office, _) = office(times(), good);
    let (mut relay, news) = page(&office);
    for (id, (name, orders)) in (1u32..).zip(wrong) {
        opened(&mut relay, &news, id);
        let count = orders.len() as u64;
        for (number, order) in (2..).zip(orders) {
            relay.hear(about(id, number), order);
        }
        let mut last = None;
        while !matches!(last, Some((_, News::Closed(false)))) {
            let (of, number, what, _) = news.recv_timeout(LATE).expect(name);
            assert_eq!(of, id, "{name}");
            last = Some((number, what));
        }
        assert_eq!(last.unwrap().0, count + 1, "{name}");
    }
    // Numbers only rise.
    let (tell, heard) = mpsc::channel();
    let tell = Box::new(move |number: u64, _: News, _: Option<std::os::fd::OwnedFd>| {
        let _ = tell.send(number);
    });
    let mut own = Own::open(office.clone(), [1, 1], Look::default(), "x", 5, tell).unwrap();
    assert!(own.send(5, Order::Painted).is_err() && own.send(6, Order::Painted).is_ok() && own.send(u32::MAX.into(), Order::Painted).is_err());
    assert_eq!((heard.recv_timeout(LATE), heard.recv_timeout(LATE)), (Ok(5), Ok(6)));
    drop(own);
    // None of that is the fault of the process.
    assert!(office.runs() && open(&office, "page").is_some());
}

#[test]
fn a_context_has_so_much_under_way_and_no_more() {
    let (office, _) = office(times(), |port, about, order| match order {
        Order::Open { .. } => good(port, about, order),
        _ => true,
    });
    let (mut relay, news) = page(&office);
    opened(&mut relay, &news, 1);
    for number in 2..40 {
        relay.hear(about(1, number), if number % 2 == 0 { Order::Long(1 << 20) } else { Order::Data(vec![0; 1 << 20]) });
    }
    assert!(news.recv_timeout(SOON).is_err());
    for number in 40..200 {
        relay.hear(about(1, number), if number % 2 == 0 { Order::Long(1 << 20) } else { Order::Data(vec![0; 1 << 20]) });
    }
    assert_eq!(news.recv_timeout(LATE).unwrap().2, News::Closed(false));
}
