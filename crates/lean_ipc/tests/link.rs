//! The connection, with real sockets, threads and processes.

mod common;

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use common::{bytes, change, from_helper, WELCOME};
use lean_ipc::control::{begin, greet};
use lean_ipc::helper::Helper;
use lean_ipc::scene::{News, Order};
use lean_ipc::{connect, Control, Fault, FromBrowser, FromHelper, LinkError, Port, Receiver, SendError, Welcome};

const PATIENCE: Duration = Duration::from_secs(10);
type Up = FromHelper<News>;
type Down = FromBrowser<Order>;

fn pair() -> ((Port, Receiver), (Port, Receiver)) {
    let (a, b) = UnixStream::pair().unwrap();
    (connect(a, PATIENCE).unwrap(), connect(b, PATIENCE).unwrap())
}

#[test]
fn both_ways_and_a_proper_end() {
    let ((browser, mut from_page), (page, mut from_window)) = pair();
    for m in from_helper() {
        page.send(4, &m).unwrap();
    }
    browser.send(0, &Down::Control(Control::Stop)).unwrap();
    assert_eq!(from_window.next::<Down>().unwrap().unwrap().message, Down::Control(Control::Stop));
    // What was sent still arrives.
    drop(page);
    let mut count = 0;
    while let Some(e) = from_page.next::<Up>().unwrap() {
        assert_eq!(e.about, 4);
        count += 1;
    }
    assert_eq!(count, from_helper().len());
}

/// The room for a long message goes after a second of silence. Nobody notices.
#[test]
fn silence_after_a_long_message_ends_nothing() {
    let ((_browser, mut from_page), (page, _from_window)) = pair();
    let long = Up::Own(News::Piece(vec![7; lean_ipc::scene::MAX_PIECE]));
    let sender = thread::spawn(move || {
        for _ in 0..2 {
            page.send(1, &long).unwrap();
            thread::sleep(Duration::from_millis(1300));
            page.send(2, &Up::Own(News::Nothing)).unwrap();
        }
        thread::sleep(Duration::from_millis(1300));
    });
    let about: Vec<u64> = std::iter::from_fn(|| from_page.next::<Up>().unwrap()).map(|e| e.about).collect();
    assert_eq!(about, [1, 2, 1, 2]);
    sender.join().unwrap();
}

#[test]
fn greetings() {
    let ((browser, mut from_page), (page, mut from_window)) = pair();
    let helper = thread::spawn(move || {
        let said = begin(&page, &mut from_window, 77, |w| if w.instance == 5 { Ok(()) } else { Err("who?".into()) });
        (page, said)
    });
    greet(&browser, &mut from_page, &WELCOME, PATIENCE).unwrap();
    assert_eq!(helper.join().unwrap().1.unwrap(), WELCOME);

    // It cannot begin, or is another version: the browser hears why.
    for (build, prepare) in [(77, Err("no fence".to_owned())), (78, Ok(()))] {
        let ((browser, mut from_page), (page, mut from_window)) = pair();
        let helper = thread::spawn(move || begin(&page, &mut from_window, build, |_| prepare));
        let e = greet(&browser, &mut from_page, &WELCOME, PATIENCE);
        assert!(matches!(e, Err(LinkError::Refused(_))), "{e:?}");
        assert!(matches!(helper.join().unwrap(), Err(LinkError::Refused(_))));
    }
}

#[test]
fn old_gpu_helper_is_refused_before_setup() {
    let ((browser, mut from_page), (page, mut from_window)) = pair();
    let welcome = Welcome { role: lean_ipc::Role::Gpu, build: lean_ipc::gl::BUILD, ..WELCOME };
    let helper = thread::spawn(move || begin(&page, &mut from_window, 2, |_| panic!("incompatible GPU")));
    assert!(matches!(greet(&browser, &mut from_page, &welcome, PATIENCE), Err(LinkError::Refused(_))));
    assert!(matches!(helper.join().unwrap(), Err(LinkError::Refused(_))));
}

#[test]
fn a_helper_that_says_nothing_or_dribbles() {
    let short = Duration::from_millis(200);
    let ((browser, mut from_page), _page) = pair();
    assert!(matches!(greet(&browser, &mut from_page, &WELCOME, short), Err(LinkError::Late)));

    let (a, mut b) = UnixStream::pair().unwrap();
    let (browser, mut from_page) = connect(a, PATIENCE).unwrap();
    let slow = thread::spawn(move || {
        for byte in bytes(0, &common::answers()[1]) {
            thread::sleep(Duration::from_millis(30));
            if b.write_all(&[byte]).is_err() {
                break;
            }
        }
    });
    let start = Instant::now();
    assert!(matches!(greet(&browser, &mut from_page, &WELCOME, short), Err(LinkError::Late)));
    assert!(start.elapsed() < Duration::from_secs(5));
    drop((browser, from_page));
    slow.join().unwrap();
}

#[test]
fn rubbish_and_half_messages() {
    let (a, mut b) = UnixStream::pair().unwrap();
    let (_port, mut from) = connect(a, PATIENCE).unwrap();
    b.write_all(&bytes(0, &from_helper()[0])[..20]).unwrap();
    drop(b);
    assert!(matches!(from.next::<Up>(), Err(LinkError::Fault(Fault::Short))));

    let (a, mut b) = UnixStream::pair().unwrap();
    let (_port, mut from) = connect(a, PATIENCE).unwrap();
    b.write_all(&[0xFF; 64]).unwrap();
    assert!(matches!(from.next::<Up>(), Err(LinkError::Fault(Fault::Kind(0xFFFF)))));
    assert!(from.next::<Up>().is_err());
}

#[test]
fn nothing_comes_after_an_error() {
    let (a, mut b) = UnixStream::pair().unwrap();
    let (port, mut from) = connect(a, PATIENCE).unwrap();
    assert!(matches!(from.next_until::<Up>(Some(Instant::now())), Err(LinkError::Late)));
    // It is closed, so this may fail already.
    let _ = b.write_all(&bytes(1, &from_helper()[6]));
    assert!(matches!(from.next::<Up>(), Err(LinkError::Late)));
    // One that is read already does not come either.
    let (a, mut b) = UnixStream::pair().unwrap();
    let (_port, mut from) = connect(a, PATIENCE).unwrap();
    b.write_all(&[&[0xFF; 16][..], &bytes(1, &from_helper()[6])].concat()).unwrap();
    for _ in 0..2 {
        assert!(matches!(from.next::<Up>(), Err(LinkError::Fault(Fault::Kind(0xFFFF)))));
    }
    drop(port);
}

#[test]
fn nobody_waits_for_one_that_does_not_read() {
    // The other end is only a socket that nobody looks at.
    let (a, b) = UnixStream::pair().unwrap();
    let (port, mut from) = connect(a, PATIENCE).unwrap();
    let start = Instant::now();
    let piece = Up::Own(News::Piece(vec![1; 60_000]));
    let refused = (0..1000).find_map(|_| port.send(1, &piece).err());
    assert_eq!(refused, Some(SendError::Full));
    // There is still room for what is urgent, until that is too much as well.
    let urgent = Up::Own(News::Change(change(1)));
    port.send(0, &urgent).unwrap();
    let refused = (0..1_000_000).find_map(|_| port.send(0, &urgent).err());
    assert_eq!(refused, Some(SendError::Full));
    assert_eq!(port.send(0, &urgent), Err(SendError::Closed));
    assert!(start.elapsed() < Duration::from_secs(8), "it has waited");
    // This end hears of it, too.
    assert!(!matches!(from.next::<Down>(), Ok(Some(_))));
    drop(b);
}

#[test]
fn it_ends_when_nothing_is_read_for_a_while() {
    let (a, _b) = UnixStream::pair().unwrap();
    let (port, mut from) = connect(a, Duration::from_millis(100)).unwrap();
    for _ in 0..50 {
        let _ = port.send(1, &Up::Own(News::Piece(vec![1; 60_000])));
    }
    assert!(!matches!(from.next::<Down>(), Ok(Some(_))));
    assert_eq!(port.send(1, &Up::Control(Control::Cancel)), Err(SendError::Closed));
}

#[test]
fn urgent_ones_pass_the_others() {
    let (a, b) = UnixStream::pair().unwrap();
    let (port, _from) = connect(a, PATIENCE).unwrap();
    // More than the system takes at once, so that most of it waits.
    for _ in 0..60 {
        port.send(1, &Up::Own(News::Piece(vec![1; 60_000]))).unwrap();
    }
    port.send(2, &Up::Control(Control::Cancel)).unwrap();
    let (_other, mut from) = connect(b, PATIENCE).unwrap();
    let before = std::iter::from_fn(|| from.next::<Up>().unwrap()).position(|e| e.about == 2);
    assert!(before.is_some_and(|n| n < 59), "{before:?}");
}

#[test]
fn only_the_last_word_waits() {
    let (a, b) = UnixStream::pair().unwrap();
    let (port, _from) = connect(a, PATIENCE).unwrap();
    // More than the system takes at once, so that what is urgent waits.
    for _ in 0..60 {
        port.send(1, &Up::Own(News::Piece(vec![1; 60_000]))).unwrap();
    }
    thread::sleep(Duration::from_millis(200));
    let word = |n: u64| Up::Own(News::Change(change(n)));
    port.send_latest(7, &word(0)).unwrap();
    port.send(2, &Up::Control(Control::Cancel)).unwrap();
    port.send_latest(8, &word(1)).unwrap();
    // Far more than there is room for.
    for n in 2..50_000 {
        port.send_latest(7, &word(n)).unwrap();
    }
    drop(port);
    let (_other, mut from) = connect(b, PATIENCE).unwrap();
    let all = std::iter::from_fn(|| from.next::<Up>().unwrap()).filter(|e| e.about != 1);
    let all: Vec<_> = all.map(|e| (e.about, e.message)).collect();
    // The last one, where the first one was.
    assert_eq!(all, [(7, word(49_999)), (2, Up::Control(Control::Cancel)), (8, word(1))]);
}

#[test]
fn processes_end() {
    let start = |program: &str, args: &[&str]| Helper::start(Path::new(program), args, None).unwrap();
    // One that is gone is heard of, also if it was before anybody listened.
    let (helper, socket) = start("/usr/bin/true", &[]);
    thread::sleep(Duration::from_millis(300));
    let (_port, mut from) = connect(socket, PATIENCE).unwrap();
    assert!(from.next::<Up>().unwrap().is_none());
    assert!(helper.end(PATIENCE).unwrap().success());
    // One that sends back what it gets is not taken for a page.
    let (_helper, socket) = start("/bin/sh", &["-c", "exec /bin/cat >&0"]);
    let (port, mut from) = connect(socket, PATIENCE).unwrap();
    assert!(matches!(greet(&port, &mut from, &WELCOME, PATIENCE), Err(LinkError::Fault(Fault::Kind(1)))));
    // One that does not end is ended.
    let (helper, _socket) = start("/bin/sleep", &["600"]);
    let begun = Instant::now();
    assert!(!helper.end(Duration::from_millis(50)).unwrap().success());
    drop(start("/bin/sleep", &["600"]));
    assert!(begun.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_welcome_is_none_later() {
    let ((browser, _), (_page, mut from_window)) = pair();
    browser.send(0, &WELCOME).unwrap();
    assert_eq!(from_window.next::<Welcome>().unwrap().unwrap().message, WELCOME);
    browser.send(0, &WELCOME).unwrap();
    assert!(matches!(from_window.next::<Down>(), Err(LinkError::Fault(Fault::Kind(1)))));
}
