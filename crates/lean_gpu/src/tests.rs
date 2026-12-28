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
use crate::record::{asks, fits, shape, wants, Record, Shape};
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
        if matches!(order, Order::Show) {
            return say(port, about, News::Shown { size: [4, 4], premultiplied: true });
        }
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
    let shown = c.show().map(|f| (f.width, f.height, f.premultiplied, f.row(3, &mut [0; 16]), f.row(4, &mut [0; 16]), f.row(0, &mut [0; 17])));
    assert_eq!(shown, Some((4, 4, true, true, false, false)));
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
        until(name, || b.poll_loss());
        assert_eq!(error(&mut b), f64::from(crate::CONTEXT_LOST));
        assert_eq!(error(&mut b), 0.0);
        // It was at work for one site only.
        assert!(a.had_trouble() && !b.had_trouble(), "{name}");
        assert!(open(&office, "a").is_none(), "{name}");
        assert!(open(&office, "b").is_some(), "{name}");
    }
}

#[test]
fn pictures_must_fit_their_memory() {
    for (size, fits) in [([2, 2], true), ([64, 64], false), ([8192, 8192], false)] {
        let (office, _) = office(times(), move |port, about, order| match order {
            Order::Show => say(port, about, News::Shown { size, premultiplied: false }),
            order => good(port, about, order),
        });
        let mut c = open(&office, "a").unwrap();
        // Even an image that fits the padding must match the drawing buffer.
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
    let (mut relay, news) = page(&office);
    assert!(!office.runs());
    assert_eq!(started.load(Ordering::SeqCst), 0);
    let c = open(&office, "a").unwrap();
    opened(&mut relay, &news, 1);
    drop(c);
    std::thread::sleep(SOON * 2);
    assert!(office.runs());
    relay.hear(about(1, 2), Order::Close);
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
    assert!(fits(Shape::Error, &Reply::Number(0.0), 0) && !fits(Shape::Error, &Reply::Bool(true), 0));
    assert!(fits(Shape::Bytes(4), &Reply::Sent, 4) && !fits(Shape::Bytes(4), &Reply::Sent, 3));
    assert!(fits(Shape::Bytes(4), &Reply::None, 0) && !fits(Shape::Bytes(4), &Reply::None, 4));
    assert!(!fits(Shape::Uniform, &Reply::Sent, 0));
    let size = |w: f64, h: f64| fits(Shape::Size([1, 8192]), &Reply::Numbers(vec![w, h]), 0);
    assert!(size(1.0, 8192.0) && !size(0.0, 1.0) && !size(1.0, 8193.0) && !size(f64::NAN, 1.0) && !size(1.5, 8192.0));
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
fn missing_helper_refuses_local_and_relayed_contexts() {
    let office = Office::new(Box::new(|| Err("missing helper".into())), times());
    assert!(open(&office, "a").is_none());
    let (mut relay, news) = page(&office);
    relay.hear(
        about(3, 1),
        Order::Open {
            size: [2, 2],
            look: Look::default(),
            site: 0,
        },
    );
    assert_eq!(
        news.recv_timeout(LATE).unwrap(),
        (3, 1, News::Refused, false)
    );
    assert!(!office.runs());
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
        ("restart", vec![Order::Long(2), Order::Data(vec![1]), Order::Long(1)]),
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
    relay.hear(about(1, 2), Order::Long(64 << 20));
    for number in 3..23 {
        relay.hear(about(1, number), Order::Data(vec![0; 1 << 20]));
    }
    assert!(news.recv_timeout(SOON).is_err());
    for number in 23..44 {
        relay.hear(about(1, number), Order::Data(vec![0; 1 << 20]));
    }
    assert_eq!(news.recv_timeout(LATE).unwrap().2, News::Closed(false));
}

#[test]
fn query_arguments_determine_the_reply() {
    use lean_paint::webgl::names::*;
    use Call::*;
    let accepts = |call, args: &[f64], reply| fits(shape(call, args, &Extra::None, 0).unwrap(), &reply, 0);
    for call in [
        checkFramebufferStatus,
        getAttribLocation,
        getBufferParameter,
        getFramebufferAttachmentParameter,
        getRenderbufferParameter,
        getVertexAttribOffset,
        getSamplerParameter,
        getQuery,
        clientWaitSync,
        getSyncParameter,
        getIndexedParameter,
        getUniformBlockIndex,
        getFragDataLocation,
    ] {
        assert!(accepts(call, &[], Reply::Number(0.0)), "{call:?}");
        assert!(!accepts(call, &[], Reply::Bool(false)), "{call:?}");
    }
    for call in [finish, fail] {
        assert!(accepts(call, &[], Reply::None));
        assert!(!accepts(call, &[], Reply::Number(0.0)));
    }
    assert!(accepts(retained, &[], Reply::Numbers(vec![1.0; 1025])));
    assert!(!accepts(retained, &[], Reply::Numbers(vec![1.0; 1026])));
    for call in [is, isEnabled, isContextLost] {
        assert!(accepts(call, &[], Reply::Bool(true)));
        assert!(!accepts(call, &[], Reply::Number(0.0)));
    }
    for call in [getActiveAttrib, getActiveUniform, getTransformFeedbackVarying] {
        assert!(accepts(call, &[], Reply::Info("x".into(), 1, FLOAT)));
        assert!(!accepts(call, &[], Reply::Text("x".into())));
    }
    for call in [getProgramInfoLog, getShaderInfoLog, getShaderSource, getActiveUniformBlockName] {
        assert!(accepts(call, &[], Reply::Text(String::new())));
        assert!(!accepts(call, &[], Reply::Number(1.0)));
        assert!(!accepts(call, &[], Reply::Text("x".repeat(lean_ipc::gl::MAX_TEXT + 1))));
    }
    for (call, name) in [
        (getShaderParameter, COMPILE_STATUS),
        (getProgramParameter, LINK_STATUS),
        (getTexParameter, TEXTURE_IMMUTABLE_FORMAT),
        (getVertexAttrib, VERTEX_ATTRIB_ARRAY_INTEGER),
        (getQueryParameter, QUERY_RESULT_AVAILABLE),
    ] {
        let args = [1.0, name.into()];
        assert!(accepts(call, &args, Reply::Bool(true)));
        assert!(!accepts(call, &args, Reply::Number(1.0)));
    }
    assert!(accepts(getParameter, &[BLEND.into()], Reply::Bool(false)));
    assert!(accepts(getParameter, &[MAX_TEXTURE_SIZE.into()], Reply::Number(1.0)));
    assert!(!accepts(getParameter, &[VIEWPORT.into()], Reply::Number(1.0)));
    let list = |n| Reply::Numbers(vec![0.0; n]);
    for (call, args, n) in [
        (getUniformLocation, vec![], 2),
        (contextInfo, vec![], 3),
        (getParameter, vec![VIEWPORT.into()], 4),
        (getParameter, vec![DEPTH_RANGE.into()], 2),
        (getVertexAttrib, vec![0.0, CURRENT_VERTEX_ATTRIB.into()], 5),
        (getAttachedShaders, vec![], 2),
        (getInternalformatParameter, vec![], 2),
        (getParameter, vec![COMPRESSED_TEXTURE_FORMATS.into()], 54),
        (getActiveUniformBlockParameter, vec![1.0, 0.0, UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES.into()], lean_ipc::gl::MAX_ANSWER),
    ] {
        assert!(accepts(call, &args, list(n)), "{call:?}");
        assert!(!accepts(call, &args, list(n + 1)), "{call:?}");
    }
    for (call, extra, len) in [(getUniformIndices, Extra::Text("a\nb".into()), 3), (getActiveUniforms, Extra::Sent, 8)] {
        let expected = shape(call, &[], &extra, len).unwrap();
        assert!(fits(expected, &list(2), 0) && !fits(expected, &list(1), 0));
    }
    for (tag, count) in [(FLOAT, 1usize), (BOOL_VEC2, 2), (FLOAT_MAT2X3, 6), (FLOAT_MAT2 + 2, 16), (SAMPLER_3D, 1)] {
        let mut v = vec![0.0; count + 1];
        v[0] = tag.into();
        assert!(accepts(getUniform, &[], Reply::Numbers(v.clone())));
        v.pop();
        assert!(!accepts(getUniform, &[], Reply::Numbers(v)));
    }
    let mut record = Record::default();
    let large = step(getBufferSubData, &[0.0, 0.0, (lean_ipc::gl::MAX_DATA + 1) as f64]);
    assert_eq!(record.check(getBufferSubData, &large), Err(OUT_OF_MEMORY));
}

#[test]
fn wrong_order_length_and_partial_answers_end_the_helper() {
    use lean_ipc::gl::MAX_PIECE;
    for bad in [
        vec![News::Answer(Reply::Sent)],
        vec![News::Piece(vec![])],
        vec![News::Piece(vec![0; MAX_PIECE]), News::Answer(Reply::Sent)],
        vec![News::Piece(vec![0; MAX_PIECE]), News::Answer(Reply::None)],
        vec![News::Piece(vec![0; MAX_PIECE]), News::Piece(vec![1, 2])],
    ] {
        let (office, _) = office(times(), move |p, about, order| match order {
            Order::Ask(_) => bad.iter().all(|n| say(p, about, n.clone())),
            _ => good(p, about, order),
        });
        let mut c = open(&office, "a").unwrap();
        assert_eq!(c.call(Call::getBufferSubData, &[0.0, 0.0, (MAX_PIECE + 1) as f64], Data::None), Answer::None);
        assert!(c.is_lost() && !office.runs());
    }
    for (offset, news) in [
        (1u64, News::Lost(false)),
        (1, News::Answer(Reply::Numbers(vec![0.0; 4]))),
        (0, News::Answer(Reply::Numbers(vec![0.0; 3]))),
        (0, News::Answer(Reply::Bool(false))),
    ] {
        let (office, _) = office(times(), move |p, about, order| match order {
            Order::Ask(_) => say(p, about + offset, news.clone()),
            _ => good(p, about, order),
        });
        let mut c = open(&office, "a").unwrap();
        c.call(Call::getParameter, &[lean_paint::webgl::names::VIEWPORT.into()], Data::None);
        assert!(c.is_lost() && !office.runs());
    }
}

#[test]
fn explicit_loss_closes_the_helper_and_reports_loss_once() {
    let (office, _) = office(times(), good);
    let mut c = open(&office, "a").unwrap();
    assert!(c.show().is_some());
    c.call(Call::fail, &[OUT_OF_MEMORY.into()], Data::None);
    c.call(Call::lose, &[], Data::None);
    until("picture released", || office.pictures() == 0);
    assert!(c.is_lost());
    assert_eq!(error(&mut c), f64::from(crate::CONTEXT_LOST));
    assert_eq!(error(&mut c), 0.0);
    c.call(Call::fail, &[INVALID_OPERATION.into()], Data::None);
    assert_eq!(error(&mut c), f64::from(INVALID_OPERATION));
}

#[test]
fn a_full_picture_budget_leaves_a_pending_frame() {
    let count = AtomicUsize::new(0);
    let (office, _) = office(times(), move |p, about, order| match order {
        Order::Show => match count.fetch_add(1, Ordering::SeqCst) {
            0 => say(p, about, News::Retry),
            1 => good(p, about, order),
            _ => say(p, about, News::Nothing),
        },
        _ => good(p, about, order),
    });
    let mut c = open(&office, "a").unwrap();
    office.limits(0, 1 << 20);
    assert!(c.show().is_none() && c.pending_picture());
    office.limits(16 << 10, 1 << 20);
    assert!(c.show().is_some() && !c.pending_picture());
    assert!(c.show().is_none() && !c.pending_picture());
}

#[test]
fn refused_picture_releases_its_reservation_and_can_be_retried() {
    let count = AtomicUsize::new(0);
    let (office, _) = office(times(), move |p, about, order| match order {
        Order::Memory(_) if count.fetch_add(1, Ordering::SeqCst) == 1 => say(p, about, News::Nothing),
        Order::Show if count.load(Ordering::SeqCst) == 2 => say(p, about, News::Retry),
        Order::Show if count.load(Ordering::SeqCst) == 3 => say(p, about, News::Shown { size: [65, 65], premultiplied: true }),
        _ => good(p, about, order),
    });
    let mut c = open(&office, "a").unwrap();
    c.show();
    assert_eq!(office.pictures(), 16 << 10);
    c.call(Call::resize, &[65.0, 65.0], Data::None);
    assert!(c.show().is_none() && c.pending_picture());
    assert_eq!(office.pictures(), 16 << 10);
    assert!(c.show().is_some() && !c.pending_picture());
    assert_eq!(office.pictures(), 32 << 10);
    assert!(!c.is_lost());
    drop(c);
    until("closed", || office.pictures() == 0);
}

#[test]
fn thirty_two_contexts_resize_under_one_picture_budget() {
    use crate::office::MOST_ALL;
    const LIMIT: usize = 40 * (16 << 10);
    let (office, _) = office(times(), |p, about, order| match order {
        Order::Show => say(p, about, News::Nothing),
        _ => good(p, about, order),
    });
    office.limits(LIMIT, 1 << 20);
    let mut contexts: Vec<_> = (0..MOST_ALL).map(|_| open(&office, "same").unwrap()).collect();
    for c in &mut contexts {
        c.show();
    }
    assert_eq!(office.pictures(), MOST_ALL * (16 << 10));
    let start = std::sync::Barrier::new(MOST_ALL);
    std::thread::scope(|scope| {
        for c in &mut contexts {
            let (start, office) = (&start, &office);
            scope.spawn(move || {
                start.wait();
                for side in [65.0, 2.0, 129.0, 3.0, 65.0, 128.0].into_iter().cycle().take(48) {
                    c.call(Call::resize, &[side, side], Data::None);
                    c.show();
                    assert!(!c.is_lost() && office.pictures() <= LIMIT);
                }
            });
        }
    });
    assert!(office.pictures() > MOST_ALL * (16 << 10));
    drop(contexts);
    until("all pictures returned", || office.pictures() == 0);
}

#[test]
fn full_office_rejects_work_but_allows_close_and_returns_picture_space() {
    let (resume, wait) = mpsc::channel();
    let wait = std::sync::Mutex::new(wait);
    let (closed, seen) = mpsc::channel();
    let (office, _) = office(times(), move |p, about, order| {
        if matches!(order, Order::Painted) {
            wait.lock().unwrap().recv_timeout(LATE).unwrap();
        }
        if matches!(order, Order::Close) {
            let _ = closed.send(asked(about).0);
        }
        good(p, about, order)
    });
    let mut first = Own::open(office.clone(), [1, 1], Look::default(), "a", 1, Box::new(|_, _, _| {})).unwrap();
    let mut other = open(&office, "b").unwrap();
    office.limits(1 << 20, crate::cost(&Order::Painted));
    first.send(2, Order::Painted).unwrap();
    assert!(other.show().is_none() && other.is_lost());
    assert_eq!(office.pictures(), 0);
    drop(other);
    resume.send(()).unwrap();
    assert_eq!(seen.recv_timeout(LATE), Ok(2));
    assert!(office.runs());
}

#[test]
fn a_complete_byte_reply_is_delivered_after_its_last_piece() {
    use lean_ipc::gl::MAX_PIECE;
    let (office, _) = office(times(), |p, about, order| match order {
        Order::Ask(_) => say(p, about, News::Piece(vec![7; MAX_PIECE])) && say(p, about, News::Piece(vec![8])) && say(p, about, News::Answer(Reply::Sent)),
        _ => good(p, about, order),
    });
    let mut c = open(&office, "a").unwrap();
    let answer = c.call(Call::getBufferSubData, &[0.0, 0.0, (MAX_PIECE + 1) as f64], Data::None);
    assert!(matches!(answer, Answer::Bytes(v) if v.len() == MAX_PIECE + 1 && v.last() == Some(&8)));
}

#[test]
fn helper_failure_during_growth_releases_both_pictures() {
    let count = AtomicUsize::new(0);
    let (office, _) = office(times(), move |p, about, order| match order {
        Order::Memory(_) if count.fetch_add(1, Ordering::SeqCst) != 0 => false,
        _ => good(p, about, order),
    });
    let mut c = open(&office, "a").unwrap();
    assert!(c.show().is_some());
    assert!(c.bytes() >= 16 << 10);
    c.call(Call::resize, &[128.0, 128.0], Data::None);
    assert!(c.show().is_none() && c.is_lost());
    assert_eq!((office.pictures(), c.bytes()), (0, 0));
}

#[test]
fn random_upload_fragments_are_consumed_once_even_on_gl_error() {
    // The peer also checks that the gate and the helper agree on where each upload ends.
    let pending = AtomicUsize::new(0);
    let (office, _) = office(times(), move |port, about, order| {
        match &order {
            Order::Long(n) => assert_eq!(pending.swap(*n as usize + 1, Ordering::SeqCst), 0),
            Order::Data(bytes) => assert!(pending.fetch_sub(bytes.len(), Ordering::SeqCst) > bytes.len()),
            Order::Steps(steps) => {
                assert_eq!(pending.swap(0, Ordering::SeqCst), 1);
                assert!(matches!(steps.as_slice(), [Step { extra: Extra::Sent, .. }]));
            }
            _ => {}
        }
        good(port, about, order)
    });
    let (mut relay, news) = page(&office);
    opened(&mut relay, &news, 1);
    let mut seed = 0x7ab5_2019u32;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed
    };
    let mut number = 1;
    let mut send = |order| {
        number += 1;
        relay.hear(about(1, number), order);
        assert_eq!(news.recv_timeout(LATE).unwrap(), (1, number, News::Done(5), false));
    };
    for _ in 0..64 {
        let mut left = 1 + next() % 4096;
        send(Order::Long(left));
        while left > 0 {
            let count = 1 + next() % left;
            send(Order::Data(vec![next() as u8; count as usize]));
            left -= count;
        }
        // No shader exists, so shaderSource becomes fail.
        let call = if next() & 1 == 0 { Call::bufferData } else { Call::shaderSource };
        send(Order::Steps(vec![Step { extra: Extra::Sent, ..step(call, &[1.0]) }]));
    }
}
