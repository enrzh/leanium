//! Dialogs of frames of another site (`--page-processes`). Only documents of the origin
//! of the page have any, so here one of these is in a far frame:
//!
//! ```text
//! 127.0.0.1 /          the page
//!   localhost /around  300 px wide, in a process of its own
//!     127.0.0.1 /asks  in another one, at its top left corner
//! ```
//!
//! The process of a frame looks at that rule itself. That the browser does as well is
//! seen with processes that were taken over: they are this program again ([`taken_over`]),
//! which passes everything on to a real one, and asks whenever the user presses something.
#![cfg(target_os = "macos")]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver as Wakes};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_ipc::act::Act;
use lean_ipc::control::{self, FromBrowser, FromHelper, Sent};
use lean_ipc::far_frame::Word;
use lean_ipc::favor::{Ask, Question};
use lean_ipc::frame_want::FIRST;
use lean_ipc::helper::{inherited, Helper};
use lean_ipc::still::{Down, Up, BUILD};
use lean_ipc::{connect, Message, Port, SendError};
use lean_window::input::{parse_key, Mods};
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 400);
const PATIENCE: Duration = Duration::from_secs(20);
const PAGE: &str = env!("CARGO_BIN_EXE_leanium-page");

const AROUND: &str = "<iframe src='NEAR/asks' width=150 height=100></iframe><script>
    onclick = () => top.postMessage('around ' + confirm('for the page?'), '*')</script>";
const ASKS: &str = "<script>
    const asked = confirm('unasked');
    top.postMessage('begins ' + asked, '*');
    onclick = () => top.postMessage('said ' + confirm('really?'), '*')</script>";
/// These do nothing themselves.
const QUIET: &str = "<iframe src='NEAR/quiet' width=150 height=100></iframe>";

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            // A connection may be made ahead of time and say nothing.
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let first = lines.next().unwrap_or_default();
                lines.take_while(|l| !l.is_empty()).for_each(drop);
                let hears = "<title>-</title><script>onmessage = (e) => document.title = e.data</script>";
                let body = match first.split(' ').nth(1).unwrap_or_default() {
                    "/" => format!("{hears}<iframe src='http://localhost:{port}/around' width=300 height=200></iframe>"),
                    "/still" => format!("{hears}<iframe src='http://localhost:{port}/holds' width=300 height=200></iframe>"),
                    "/around" => AROUND.to_owned(),
                    "/asks" => ASKS.to_owned(),
                    "/holds" => QUIET.to_owned(),
                    _ => String::new(),
                };
                let body = body.replace("NEAR", &format!("http://127.0.0.1:{port}"));
                let body = format!("<!doctype html><style>*{{margin:0;border:0}} iframe{{display:block}}</style>{body}");
                let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: text/html; charset=utf-8";
                let _ = write!(stream, "{head}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
            });
        }
    });
    port
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Wakes<()>,
}

impl Bench {
    fn open(program: &Path, url: &str) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let options = Options { page_processes: true, page_program: Some(program.into()), ..Options::default() };
        let mut t = Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake };
        t.b.navigate(url, Instant::now());
        t.step();
        t.until("the page", |t| t.b.complete() && t.b.settled());
        t
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Bench) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < PATIENCE, "waiting for: {what}; {:?} {:?}", self.b.title(), self.b.dialog());
            self.step();
        }
    }

    /// Until the page has heard this, without a dialog on the way.
    fn titled(&mut self, title: &str) {
        self.until(title, |t| {
            assert_eq!(t.b.dialog(), None);
            t.b.title() == title
        });
    }

    fn click(&mut self, x: f32, y: f32) {
        self.b.pointer_moved(x, y + HEIGHT);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    fn asked(&mut self, name: &str, message: &str) {
        self.until(message, |t| t.b.dialog().is_some());
        assert_eq!(self.b.dialog(), Some((name, message)));
    }

    fn key(&mut self, name: &str) {
        let (k, m) = parse_key(name).unwrap();
        self.b.key(&k, m, Instant::now());
        self.b.key_up(&k, m);
    }
}

#[test]
fn a_document_of_the_page_in_a_far_frame_asks_after_a_click() {
    let port = serve();
    let mut t = Bench::open(Path::new(PAGE), &format!("http://127.0.0.1:{port}/"));
    // Not without a press.
    t.titled("begins false");
    t.click(20.0, 20.0);
    t.asked(&format!("127.0.0.1:{port}"), "really?");
    t.key("Enter");
    t.until("no dialog", |t| t.b.dialog().is_none());
    t.titled("said true");
    // What is around it has another origin than the page.
    t.click(200.0, 150.0);
    t.titled("around false");
}

// ----- processes that were taken over -----

/// Where the real program is, and the file for the answers.
const REAL: &str = "LEANIUM_TEST_PAGE";
const HEARD: &str = "LEANIUM_TEST_HEARD";
/// The numbers of questions of the script are small.
const OWN: u32 = 4_000_000_000;
const OF_PAGE: u32 = OWN + 1;

#[test]
fn a_frame_of_another_origin_has_no_dialog_whatever_its_process_says() {
    let dir = std::env::temp_dir().join(format!("lean_window-far-dialogs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (program, heard) = (dir.join("page"), dir.join("heard"));
    let me = std::env::current_exe().unwrap();
    let text = format!("#!/bin/sh\n{REAL}='{PAGE}' {HEARD}='{}' exec '{}' --exact taken_over --nocapture\n", heard.display(), me.display());
    std::fs::write(&program, text).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let port = serve();
    let mut t = Bench::open(&program, &format!("http://127.0.0.1:{port}/still"));
    let answers = |site: &str| {
        let all = std::fs::read_to_string(&heard).unwrap_or_default();
        let mut mine: Vec<String> = all.lines().filter_map(|l| l.strip_prefix(&format!("http://{site}:{port}/"))).map(str::to_owned).collect();
        mine.sort();
        mine
    };
    // The process of `localhost` gets its answers at once, and nobody is asked.
    t.click(200.0, 150.0);
    t.until("the answers", |t| {
        assert_eq!(t.b.dialog(), None);
        answers("localhost").len() == 2
    });
    assert_eq!(answers("localhost"), ["holds of page false", "holds own false"]);
    for _ in 0..100 {
        t.step();
        assert_eq!(t.b.dialog(), None);
    }
    // The same question of the document that may have one does come up, so it is the
    // browser that has refused the others.
    t.click(20.0, 20.0);
    t.asked(&format!("127.0.0.1:{port}"), "taken over");
    t.key("Enter");
    t.until("no dialog", |t| t.b.dialog().is_none());
    t.until("the answers", |_| answers("127.0.0.1").contains(&"quiet own true".to_owned()));
    drop(t);
    std::fs::remove_dir_all(dir).unwrap();
}

fn pass<M: Message>(to: &Port, about: u64, message: &M, handles: &[OwnedFd]) -> bool {
    loop {
        let handles = handles.iter().map(|h| h.try_clone().unwrap()).collect();
        match to.send_with(about, message, handles) {
            Err(SendError::Full) if to.flush(PATIENCE) => {}
            sent => return sent.is_ok(),
        }
    }
}

/// Not a test: what the browser starts in the one above.
#[test]
fn taken_over() {
    let (Some(real), Some(heard)) = (std::env::var_os(REAL), std::env::var_os(HEARD)) else { return };
    let (port, mut from) = connect(inherited().unwrap(), PATIENCE).unwrap();
    let mut child = None;
    control::begin(&port, &mut from, BUILD, |welcome| {
        let (helper, socket) = Helper::start::<&str>(Path::new(&real), &[], None).map_err(|e| e.to_string())?;
        let (to, mut back) = connect(socket, PATIENCE).map_err(|e| e.to_string())?;
        control::greet(&to, &mut back, welcome, PATIENCE).map_err(|e| e.to_string())?;
        child = Some((helper, to, back));
        Ok(())
    })
    .unwrap();
    let (helper, to, mut back) = child.unwrap();
    let up = port.clone();
    let heard = PathBuf::from(heard);
    let frames: Mutex<HashMap<u64, (u32, String)>> = Mutex::default();
    std::thread::spawn(move || {
        while let Ok(Some(e)) = from.next::<FromBrowser<Down>>() {
            let mut ask = None;
            match &e.message {
                Sent::Own(Down::Far(Word::Open(opened))) => {
                    frames.lock().unwrap().insert(e.about, (opened.document, opened.url.clone()));
                }
                Sent::Own(Down::Far(Word::Act(_, Act::Mouse { kind: 2, .. }))) => ask = frames.lock().unwrap().get(&e.about).map(|f| f.0),
                Sent::Own(Down::Answer(reply)) if reply.number >= OWN => {
                    let kind = if reply.number == OWN { "own" } else { "of page" };
                    let urls: Vec<String> = frames.lock().unwrap().values().map(|f| f.1.clone()).collect();
                    let mut file = std::fs::File::options().create(true).append(true).open(&heard).unwrap();
                    file.write_all(format!("{} {kind} {}\n", urls.join(","), reply.accept).as_bytes()).unwrap();
                    continue;
                }
                _ => {}
            }
            if !pass(&to, e.about, &e.message, &e.handles) {
                break;
            }
            // For the document of the page as well, by the number that it has in the
            // process of the page. That comes first, as it is refused at once.
            for (number, document) in ask.into_iter().flat_map(|own| [(OF_PAGE, FIRST), (OWN, own)]) {
                let question = Question { number, ask: Ask::Confirm, message: "taken over".into(), default: String::new(), document };
                let message: FromHelper<Up> = Sent::Own(Up::Ask(question));
                pass(&up, 0, &message, &[]);
            }
        }
        // The browser is gone, or wants the end.
        let _ = helper.end(Duration::from_secs(1));
        std::process::exit(0);
    });
    while let Ok(Some(e)) = back.next::<FromHelper<Up>>() {
        if !pass(&port, e.about, &e.message, &e.handles) {
            break;
        }
    }
    port.flush(PATIENCE);
    std::process::exit(0);
}
