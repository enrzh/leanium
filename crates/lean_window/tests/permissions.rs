//! What a page may do only if the user says so, with and without page processes. The
//! clipboard and the notifications are those of the test, not of the user.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_ipc::access::Touch;
use lean_net::{OnLocked, Profile, ProfileOptions};
use lean_window::input::{parse_key, Key, Mods};
use lean_window::ui::{place_of, Ends, Sound, TabRow, Zone, HEIGHT};
use lean_window::{Answer, Browser, Keeper, Locator, Notifier, Options, Pasteboard};

const SIZE: (u32, u32) = (700, 300);

const LOGIN: &str = "<!doctype html><title>login</title><style>*{margin:0;border:0;padding:0}input,button{display:block;width:200px;height:50px}</style>
<form action=/in method=post><input name=u value=me><input id=p name=p type=password><button>go</button></form><button id=c>clipboard</button>
<script>c.onclick = () => navigator.clipboard.readText();</script>";

const PAGE: &str = "<!doctype html><title>-</title><style>*{margin:0;border:0}button{display:block;width:200px;height:50px}</style>
<button id=c>clipboard</button><button id=n>notifications</button><button id=s>show</button><button id=t>late</button><button id=w>write</button>
<script>
let count = 0;
const say = (what) => { document.title = `${++count} ${what}`; if (parent !== window) parent.postMessage(document.title, '*'); };
const read = () => navigator.clipboard.readText().then(say, (e) => say(e.name));
c.onclick = read;
n.onclick = () => Notification.requestPermission().then(say);
s.onclick = () => {
  if (location.pathname === '/other') new Notification('withdrawn').close();
  const it = new Notification('title', { body: 'text' });
  it.onshow = it.onerror = (e) => say(e.type);
};
const write = (text) => navigator.clipboard.writeText(text).then(() => say('written'), (e) => say(e.name));
w.onclick = () => write(`of ${location.pathname}`);
t.onclick = () => setTimeout(write, 6000, 'late');
const stay = async () => { const it = await navigator.wakeLock.request(); say(`on ${it.type}`); it.onrelease = () => say(`over ${it.released}`); w.onclick = () => it.release(); };
const place = () => navigator.geolocation.getCurrentPosition(({ coords }) => say(`at ${coords.latitude} ${coords.speed}`), (e) => say(`no ${e.code}`));
if (location.pathname === '/place') { w.onclick = place; place(); }
const watch = () => navigator.geolocation.watchPosition(({ coords }) => say(`seen ${coords.latitude}`), (e) => say(`lost ${e.code}`));
if (location.pathname === '/both') { w.onclick = () => { place(); watch(); }; say('ready'); }
let seen;
const see = (what) => navigator.mediaDevices.getUserMedia(what).then((s) => { seen = s; const [t] = s.getVideoTracks(); t.onended = () => say('over'); say(`sees ${t.label}`); }, (e) => say(e.name));
if (location.pathname === '/see') { w.onclick = () => see({ video: true }); see({ video: true, audio: true }); }
if (location.pathname === '/call') navigator.mediaDevices.getUserMedia({ audio: true }).then(async (s) => {
  const a = new RTCPeerConnection(), b = new RTCPeerConnection();
  for (const [from, to] of [[a, b], [b, a]]) from.onicecandidate = (e) => to.addIceCandidate(e.candidate);
  b.ontrack = ({ track, streams }) => { track.onunmute = () => say(`hears ${track.kind} ${streams[0].id === s.id}`); track.onended = () => say('silence'); };
  const sender = a.addTrack(s.getTracks()[0], s);
  await a.setLocalDescription(); await b.setRemoteDescription(a.localDescription); await b.setLocalDescription(); await a.setRemoteDescription(b.localDescription);
}).catch((e) => say(e));
const share = () => navigator.mediaDevices.getDisplayMedia().then((s) => { const [t] = s.getTracks(); t.onended = () => say('over'); say(`shares ${t.label}`); }, (e) => say(e.name));
if (location.pathname === '/share') { w.onclick = share; share(); }
if (location.pathname === '/film') navigator.mediaDevices.getUserMedia({ video: true }).then(async (s) => {
  const a = new RTCPeerConnection(), b = new RTCPeerConnection(), v = document.createElement('video');
  for (const [from, to] of [[a, b], [b, a]]) from.onicecandidate = (e) => to.addIceCandidate(e.candidate);
  b.ontrack = ({ track, streams }) => { v.muted = v.autoplay = true; v.srcObject = streams[0]; v.onresize = () => { v.onresize = null; say(`sees ${track.kind} ${v.videoWidth > v.videoHeight}`); }; };
  a.addTransceiver(s.getTracks()[0], { streams: [s], sendEncodings: [{ rid: 'l', scaleResolutionDownBy: 4 }, { rid: 'h' }] });
  await a.setLocalDescription(); await b.setRemoteDescription(a.localDescription); await b.setLocalDescription(); await a.setRemoteDescription(b.localDescription);
}).catch((e) => say(e));
if (location.pathname === '/awake') stay().catch((e) => say(e.name));
if (location.pathname === '/early') read();
if (location.pathname === '/rich') {
  c.onclick = () => navigator.clipboard.read().then(async ([item]) => say(await (await item.getType('text/html')).text()), e => say(e.name));
  w.onclick = () => navigator.clipboard.write([new ClipboardItem({'text/plain':'Hi', 'text/html':Promise.resolve('<b onclick=bad()>Hi</b>')})])
    .then(() => say('written'), e => say(e.name));
  c.onclick();
}
if (location.pathname === '/write') write('early');
if (location.pathname === '/long') w.onclick = () => write('x'.repeat((1 << 20) + 1));
if (location.pathname === '/many') w.onclick = async () => { for (let i = 0; i < 11; i++) await write(`${i}`); };
</script>";

/// A frame of another site, whose title is that of the page. `?` is its attribute and address.
const AROUND: &str = "<!doctype html><title>-</title><style>*{margin:0;border:0}iframe{display:block;width:300px;height:250px}</style>
<script>onmessage = (e) => document.title = e.data;</script><iframe ?></iframe>";

/// Where the buttons are.
const CLIPBOARD: f32 = 25.0;
const NOTIFICATIONS: f32 = 75.0;
const SHOW: f32 = 125.0;
const LATE: f32 = 175.0;
const WRITE: f32 = 210.0;

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let at = format!("http://127.0.0.1:{port}");
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut got, mut chunk) = (Vec::new(), [0u8; 2048]);
            loop {
                let text = String::from_utf8_lossy(&got).into_owned();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse().ok());
                    if body.len() >= length.unwrap_or(0) {
                        break;
                    }
                }
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            // `/around/place/geolocation`: which page is in the frame, and what that may do.
            let line = String::from_utf8_lossy(&got).lines().next().unwrap_or_default().to_owned();
            let around = line.strip_prefix("GET /around/").and_then(|l| l.split(' ').next()?.split_once('/'));
            let around = around.map(|(page, allow)| AROUND.replace('?', &format!("allow='{allow}' src='http://localhost:{port}/{page}'")));
            let body = around.as_deref().unwrap_or(if got.starts_with(b"GET /login ") { LOGIN } else { PAGE });
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    at
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
    shown: Arc<Mutex<Vec<String>>>,
    copied: Arc<Mutex<Vec<String>>>,
    screen: Arc<Mutex<Vec<bool>>>,
    /// How often it was asked where the user is.
    asked: Arc<Mutex<usize>>,
    /// Who waits for the answer to that, if it takes its time.
    late: Arc<Mutex<Option<Vec<Sender<Option<lean_sys::Place>>>>>>,
}

fn here() -> Option<lean_sys::Place> {
    Some(lean_sys::Place { latitude: 52.5, longitude: 13.4, accuracy: 50.0, ..lean_sys::Place::default() })
}

impl Bench {
    fn new(page_processes: bool, profile: Option<Profile>) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let shown = Arc::new(Mutex::new(Vec::new()));
        let theirs = shown.clone();
        let show = move |origin: &str, title: &str, body: &str| theirs.lock().unwrap().push(format!("{origin} {title} {body}"));
        let copied = Arc::new(Mutex::new(Vec::new()));
        let board = copied.clone();
        let copy = move |text: &str| {
            board.lock().unwrap().push(text.to_owned());
            true
        };
        let screen = Arc::new(Mutex::new(Vec::new()));
        let theirs = screen.clone();
        let keep = move |_: u64, on: bool| {
            theirs.lock().unwrap().push(on);
            true
        };
        let asked = Arc::new(Mutex::new(0usize));
        let late = Arc::new(Mutex::new(None::<Vec<Sender<Option<lean_sys::Place>>>>));
        let (theirs, waits) = (asked.clone(), late.clone());
        let find = move |tell: Sender<Option<lean_sys::Place>>| {
            *theirs.lock().unwrap() += 1;
            match &mut *waits.lock().unwrap() {
                Some(all) => all.push(tell),
                None => tell.send(here()).unwrap(),
            }
        };
        let options = Options {
            keeper: Some(Keeper(Arc::new(keep))),
            locator: Some(Locator(Arc::new(find))),
            page_processes,
            page_program: page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into()),
            pasteboard: Some(Pasteboard {
                formats: Some(|_| {
                    Some(lean_sys::PasteFormats {
                        html: Some("<b onclick=bad()>Hi</b><script>bad()</script>".into()),
                        ..Default::default()
                    })
                }),
                put_formats: Some(|item| {
                    item.text.as_deref() == Some("Hi") && item.html.as_deref() == Some("<b>Hi</b>")
                }),
                text: Arc::new(|| "copied".into()),
                put_text: Arc::new(copy),
                put_picture: Arc::new(|_| false),
                put_secret: Arc::new(|_| false),
            }),
            notifier: Some(Notifier(Arc::new(show))),
            profile,
            windows: true,
            ..Options::default()
        };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake, shown, copied, screen, asked, late }
    }

    /// The tab in front gets a window of its own, which is the one that is looked at from now on.
    /// Returns the old one.
    fn move_tab(&mut self) -> Browser {
        let (key, mods) = parse_key("cmd+alt+t").unwrap();
        self.b.key(&key, mods, Instant::now());
        assert!(self.b.choose_menu("Move Tab to New Window", Instant::now()), "{:?}", self.b.menu());
        let wish = self.b.take_wish().expect("a window");
        let new = self.b.house().open(wish, SIZE, 1.0);
        std::mem::replace(&mut self.b, new)
    }

    /// Opens a page in another tab.
    fn open_beside(&mut self, url: &str) {
        self.b.open_tab(url, false, Instant::now());
        self.step();
        self.until("the page", |t| t.b.complete() && !t.b.loading() && t.b.url() == url);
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
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}, {:?}", self.b.title(), self.b.permission_question());
            self.step();
        }
    }

    fn titled(&mut self, title: &str) {
        self.until(title, |t| t.b.title() == title);
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.step();
        self.until("the page", |t| t.b.complete() && !t.b.loading() && t.b.url() == url);
    }

    fn press(&mut self, x: f32, y: f32) {
        self.b.pointer_moved(x, y);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    /// Clicks a button of the page.
    fn click(&mut self, y: f32) {
        self.press(20.0, y + HEIGHT);
    }

    fn asked(&mut self, question: &str) {
        self.until(question, |t| t.b.permission_question().as_deref() == Some(question));
    }

    /// Clicks in the bar of the window until that counts: what has just come up does not, and
    /// a click that comes too early has it wait again.
    fn answer(&mut self, allow: bool) {
        let start = Instant::now();
        while self.b.permission_question().is_some() {
            assert!(start.elapsed() < Duration::from_secs(20));
            // In the middle of the button.
            self.press(SIZE.0 as f32 - if allow { 111.0 } else { 43.0 }, HEIGHT - 20.0);
            let pressed = Instant::now();
            while self.b.permission_question().is_some() && pressed.elapsed() < Duration::from_millis(600) {
                self.step();
            }
        }
        assert!(start.elapsed() > Duration::from_millis(300), "it was answered before anyone could read it");
    }
}

#[test]
fn a_page_reads_the_clipboard_only_if_the_user_lets_it() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/early"));
        t.titled("1 NotAllowedError");
        assert_eq!(t.b.permission_question(), None);
        t.click(CLIPBOARD);
        t.asked(&format!("{at} wants to read the clipboard"));
        t.answer(true);
        t.titled("2 copied");
        // Not again, but only after a click.
        t.click(CLIPBOARD);
        t.titled("3 copied");
        assert_eq!(t.b.permission_question(), None);
        // Another origin is another matter.
        let other = serve();
        t.open(&format!("{other}/"));
        t.click(CLIPBOARD);
        t.asked(&format!("{other} wants to read the clipboard"));
        t.answer(false);
        t.titled("1 NotAllowedError");
        t.click(CLIPBOARD);
        t.titled("2 NotAllowedError");
        assert_eq!(t.b.permission_question(), None);
    }
}

#[test]
fn rich_clipboard_waits_for_permission_and_cleans_both_ways() {
    for processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(processes, None);
        t.open(&format!("{at}/rich"));
        t.titled("1 NotAllowedError");
        t.click(WRITE);
        t.titled("2 written");
        t.click(CLIPBOARD);
        t.asked(&format!("{at} wants to read the clipboard"));
        t.answer(true);
        t.titled("3 <b>Hi</b>");
        let other = serve();
        t.open(&format!("{other}/rich"));
        t.titled("1 NotAllowedError");
        t.click(CLIPBOARD);
        t.asked(&format!("{other} wants to read the clipboard"));
        t.answer(false);
        t.titled("2 NotAllowedError");
    }
}

#[test]
fn a_page_copies_text_that_the_user_has_clicked_for() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/write"));
        t.titled("1 NotAllowedError");
        t.click(WRITE);
        t.titled("2 written");
        assert_eq!(t.b.permission_question(), None);
        assert_eq!(*t.copied.lock().unwrap(), ["of /write"]);
        // Not long after the click.
        t.click(LATE);
        t.titled("3 NotAllowedError");
        // Nor what no page process could send, and not without end.
        t.open(&format!("{at}/long"));
        t.click(WRITE);
        t.titled("1 NotAllowedError");
        t.open(&format!("{at}/many"));
        t.click(WRITE);
        t.titled("11 NotAllowedError");
        let copied = t.copied.lock().unwrap();
        assert_eq!((copied.len(), copied.last().map(String::as_str)), (11, Some("9")));
    }
}

#[test]
fn a_page_keeps_the_screen_on_while_it_is_in_front() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/awake"));
        t.titled("1 on screen");
        t.until("the screen", |t| *t.screen.lock().unwrap() == [true]);
        assert_eq!(t.b.permission_question(), None);
        t.click(WRITE);
        t.titled("2 over true");
        t.until("the end", |t| *t.screen.lock().unwrap() == [true, false]);
        // Another page does not go on with it.
        t.open(&format!("{at}/awake?again"));
        t.until("the screen", |t| t.screen.lock().unwrap().len() == 3);
        t.open(&format!("{at}/"));
        t.until("the end", |t| *t.screen.lock().unwrap() == [true, false, true, false]);
    }
}

#[test]
fn a_page_knows_where_the_user_is_only_if_he_lets_it() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/place"));
        t.titled("1 no 1");
        assert_eq!(t.b.permission_question(), None);
        t.click(WRITE);
        t.asked(&format!("{at} wants to know where you are"));
        assert_eq!(*t.asked.lock().unwrap(), 0);
        t.answer(true);
        t.titled("2 at 52.5 null");
        // From now on without a click.
        t.open(&format!("{at}/place"));
        t.titled("1 at 52.5 null");
        assert_eq!(*t.asked.lock().unwrap(), 2);
        let other = serve();
        t.open(&format!("{other}/place"));
        t.titled("1 no 1");
        t.click(WRITE);
        t.asked(&format!("{other} wants to know where you are"));
        t.answer(false);
        t.titled("2 no 1");
        assert_eq!(*t.asked.lock().unwrap(), 2);
    }
}

#[test]
fn one_answer_is_for_all_who_ask_for_the_place() {
    for page_processes in [false, true] {
        let mut t = Bench::new(page_processes, None);
        for (allow, last) in [(true, "3 seen 52.5"), (false, "3 lost 1")] {
            let at = serve();
            t.open(&format!("{at}/both"));
            t.click(WRITE);
            t.asked(&format!("{at} wants to know where you are"));
            t.answer(allow);
            t.titled(last);
            assert_eq!(t.b.permission_question(), None);
        }
        // The system was asked once.
        assert_eq!(*t.asked.lock().unwrap(), 1);
    }
}

#[test]
fn a_frame_gets_the_same_answer_for_all_that_it_asks() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/around/both/geolocation"));
        // Before that a click is not for the frame.
        t.titled("1 ready");
        t.click(WRITE);
        t.asked(&format!("{at} wants to know where you are"));
        t.answer(true);
        t.titled("3 seen 52.5");
        assert_eq!((t.b.permission_question(), *t.asked.lock().unwrap()), (None, 1));
    }
}

#[test]
fn a_frame_asks_in_the_name_of_the_page_that_lets_it() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/around/place/camera"));
        t.titled("1 no 1");
        t.click(WRITE);
        t.titled("2 no 1");
        assert_eq!(t.b.permission_question(), None, "the page does not let it");
        t.open(&format!("{at}/around/place/geolocation"));
        t.titled("1 no 1");
        assert_eq!(t.b.permission_question(), None);
        t.click(WRITE);
        t.asked(&format!("{at} wants to know where you are"));
        t.answer(true);
        t.titled("2 at 52.5 null");
        assert_eq!(*t.asked.lock().unwrap(), 1);
    }
}

#[test]
fn a_frame_keeps_the_screen_on_while_it_is_there() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/around/awake/geolocation"));
        t.titled("1 NotAllowedError");
        t.open(&format!("{at}/around/awake/screen-wake-lock"));
        t.titled("1 on screen");
        t.until("the screen", |t| *t.screen.lock().unwrap() == [true]);
        // The page as well, which gives up first.
        t.b.eval("navigator.wakeLock.request().then((l) => { document.title = 'both'; setTimeout(() => l.release().then(() => document.title = 'one'), 50) })");
        t.titled("one");
        for _ in 0..20 {
            t.step();
        }
        assert_eq!(*t.screen.lock().unwrap(), [true]);
        t.click(WRITE);
        t.titled("2 over true");
        t.until("the end", |t| *t.screen.lock().unwrap() == [true, false]);
        t.open(&format!("{at}/around/awake/screen-wake-lock"));
        t.until("the screen", |t| t.screen.lock().unwrap().len() == 3);
        t.b.eval("document.querySelector('iframe').remove()");
        t.until("the end", |t| *t.screen.lock().unwrap() == [true, false, true, false]);
    }
}

#[test]
fn what_a_page_waits_for_goes_along_to_another_window() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/"));
        // The question itself.
        t.open_beside(&format!("{at}/place"));
        t.titled("1 no 1");
        t.click(WRITE);
        let question = format!("{at} wants to know where you are");
        t.asked(&question);
        let first = t.move_tab();
        assert_eq!(first.permission_question(), None);
        t.asked(&question);
        *t.late.lock().unwrap() = Some(Vec::new());
        t.answer(true);
        t.until("the search", |t| t.late.lock().unwrap().as_ref().is_some_and(|all| all.len() == 1));
        // The answer to it, which comes after another move.
        t.open_beside(&format!("{at}/other"));
        t.b.select_tab(0, Instant::now());
        let second = t.move_tab();
        let waits = t.late.lock().unwrap().take().unwrap();
        waits.iter().for_each(|w| w.send(here()).unwrap());
        t.titled("2 at 52.5 null");
        drop((first, second));
    }
}

#[test]
fn the_screen_may_go_dark_when_a_tab_moves_and_its_page_knows() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/"));
        t.open_beside(&format!("{at}/awake"));
        t.titled("1 on screen");
        assert_eq!(*t.screen.lock().unwrap(), [true]);
        let old = t.move_tab();
        t.titled("2 over true");
        assert_eq!(*t.screen.lock().unwrap(), [true, false]);
        drop(old);
    }
}

#[test]
fn a_question_goes_with_its_page() {
    let at = serve();
    let mut t = Bench::new(false, None);
    t.open(&format!("{at}/"));
    t.click(CLIPBOARD);
    t.asked(&format!("{at} wants to read the clipboard"));
    t.open(&format!("{at}/other"));
    assert_eq!(t.b.permission_question(), None);
    assert!(!t.b.answer_permission(true));
}

#[test]
fn notifications_are_shown_with_their_origin() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/"));
        t.click(SHOW);
        t.titled("1 error");
        t.click(NOTIFICATIONS);
        t.asked(&format!("{at} wants to show notifications"));
        t.answer(true);
        t.titled("2 granted");
        t.click(SHOW);
        t.titled("3 show");
        assert_eq!(*t.shown.lock().unwrap(), [format!("{at} title text")]);
        // The next page of the origin knows already.
        t.open(&format!("{at}/other"));
        t.click(SHOW);
        t.titled("1 show");
        // Closing in the same task never reaches the notifier or spends a delivery.
        assert_eq!(
            *t.shown.lock().unwrap(),
            vec![format!("{at} title text"); 2]
        );
        // Enough is enough.
        for i in 2..=11 {
            t.click(SHOW);
            t.titled(&format!("{i} {}", if i <= 9 { "show" } else { "error" }));
        }
    }
}

/// Types a password into the form and sends that.
fn log_in(t: &mut Bench) {
    t.click(75.0);
    for key in ["made", "-up"] {
        t.b.key(&Key::Text(key.into()), Mods::default(), Instant::now());
        t.b.key_up(&Key::Text(key.into()), Mods::default());
    }
    let (k, m) = parse_key("Enter").unwrap();
    t.b.key(&k, m, Instant::now());
    t.b.key_up(&k, m);
    t.until("the next page", |t| t.b.title() == "-" && t.b.complete() && !t.b.loading());
    t.until("the question", |t| t.b.password_question().is_some());
}

#[test]
fn one_question_is_in_sight_at_a_time() {
    for page_processes in [false, true] {
        let dir = std::env::temp_dir().join(format!("lean_window-questions-{page_processes}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let at = serve();
        let wants = format!("{at} wants to read the clipboard");
        // The key is made up, as the password is.
        let profile = Profile::open_with_key(&dir, ProfileOptions::default(), [3; 32]).unwrap();
        let mut t = Bench::new(page_processes, Some(profile));
        t.open(&format!("{at}/login"));
        log_in(&mut t);
        // The page asks for something else: that waits.
        t.click(CLIPBOARD);
        t.until("rest", |t| t.b.settled());
        assert!(t.b.password_question().is_some() && t.b.permission_question().is_none());
        assert!(!t.b.answer_permission(true));
        assert!(t.b.answer_password(Answer::NotNow));
        // It comes up where the other one was. What was meant for that does not answer it.
        assert_eq!((t.b.password_question(), t.b.permission_question()), (None, Some(wants.clone())));
        t.press(SIZE.0 as f32 - 111.0, HEIGHT - 20.0);
        t.step();
        t.press(SIZE.0 as f32 - 111.0, HEIGHT - 20.0);
        assert_eq!(t.b.permission_question(), Some(wants.clone()));
        assert!(!t.b.answer_password(Answer::Save));
        // Nor does a click on the address, which is beside it.
        t.press(150.0, HEIGHT - 20.0);
        assert_eq!(t.b.permission_question(), None);
        let (k, m) = parse_key("Escape").unwrap();
        t.b.key(&k, m, Instant::now());
        t.b.key_up(&k, m);
        // Beside the buttons.
        t.press(400.0, 210.0 + HEIGHT);
        t.asked(&wants);
        t.answer(true);
        t.titled("1 copied");

        // The other way round: the question of a page goes with it, and the next is in sight.
        let at = serve();
        t.open(&format!("{at}/login"));
        t.click(175.0);
        t.asked(&format!("{at} wants to read the clipboard"));
        log_in(&mut t);
        assert_eq!(t.b.permission_question(), None);
        drop(t);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn profile(dir: &Path) -> Option<Profile> {
    // It is free again once the last page of the old browser is gone.
    let options = ProfileOptions { on_locked: OnLocked::Fail, ..ProfileOptions::default() };
    let opened = (0..500).find_map(|_| {
        let opened = Profile::open_with_key(dir, options.clone(), [3; 32]).ok();
        opened.or_else(|| {
            std::thread::sleep(Duration::from_millis(10));
            None
        })
    });
    Some(opened.expect("the profile"))
}

#[test]
fn an_answer_is_kept_until_it_is_taken_back() {
    let dir: PathBuf = std::env::temp_dir().join(format!("lean_window-permissions-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let at = serve();
    let mut t = Bench::new(false, profile(&dir));
    t.open(&format!("{at}/"));
    t.click(CLIPBOARD);
    t.asked(&format!("{at} wants to read the clipboard"));
    assert!(t.b.answer_permission(false));
    t.titled("1 NotAllowedError");
    drop(t);
    let mut t = Bench::new(false, profile(&dir));
    t.open(&format!("{at}/"));
    t.click(CLIPBOARD);
    t.titled("1 NotAllowedError");
    // The settings take it back.
    t.open("about:settings");
    t.b.read_aloud(true);
    let button = |t: &Bench| t.b.reading().and_then(|r| r.find("Button", "Reset")).map(|n| n.0);
    t.until("the button", |t| button(t).is_some());
    let id = button(&t).unwrap();
    t.b.reader_wants(id, Touch::Press, Instant::now());
    t.b.read_aloud(false);
    t.until("the settings again", |t| t.b.loading());
    t.until("the settings", |t| t.b.complete() && !t.b.loading());
    t.open(&format!("{at}/"));
    t.click(CLIPBOARD);
    t.asked(&format!("{at} wants to read the clipboard"));
    assert!(t.b.answer_permission(true));
    t.titled("1 copied");
    drop(t);
    // A private window neither has it nor keeps one.
    let mut t = Bench::new(false, None);
    t.open(&format!("{at}/"));
    t.click(CLIPBOARD);
    t.asked(&format!("{at} wants to read the clipboard"));
    drop(t);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The devices are made up.
#[test]
fn a_page_sees_the_user_only_if_he_lets_it() {
    lean_sys::capture::make_up();
    let at = serve();
    for page_processes in [false, true] {
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/see"));
        t.asked(&format!("{at} wants to use your camera and microphone"));
        assert_eq!(t.b.sounds(), [Sound::None]);
        t.answer(true);
        t.titled("1 sees Made-up camera");
        t.until("the sign", |t| t.b.sounds() == [Sound::Both]);
        // A player shows it; without the sound, which would be heard.
        t.b.eval("const v = document.createElement('video'); v.srcObject = new MediaStream(seen.getVideoTracks()); v.onloadedmetadata = () => say(`shows ${v.videoWidth} ${v.duration}`); v.play()");
        t.titled("2 shows 640 Infinity");
        // It is on in another window too, and goes with the page.
        t.open_beside("about:blank");
        assert_eq!(t.b.sounds(), [Sound::Both, Sound::None]);
        t.b.select_tab(0, Instant::now());
        let old = t.move_tab();
        t.until("the sign", |t| t.b.sounds() == [Sound::Both]);
        drop(old);
        t.step();
        assert_eq!(t.b.sounds(), [Sound::Both]);
        // Another page: it is off at once, and the site needs no question any more.
        t.open(&format!("{at}/write"));
        t.until("no sign", |t| t.b.sounds() == [Sound::None]);
        t.open(&format!("{at}/see"));
        t.titled("1 sees Made-up camera");
        assert_eq!(t.b.permission_question(), None);
    }
}

#[test]
fn the_sign_turns_the_camera_off() {
    lean_sys::capture::make_up();
    let at = serve();
    for page_processes in [false, true] {
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/see"));
        t.asked(&format!("{at} wants to use your camera and microphone"));
        t.answer(true);
        t.titled("1 sees Made-up camera");
        t.until("the sign", |t| t.b.sounds() == [Sound::Both]);
        let sign = place_of(Zone::Sound(0), SIZE.0 as f32, Ends::default(), TabRow { tabs: 1, ..TabRow::default() }, false);
        t.press(sign.x + sign.width / 2.0, sign.y + sign.height / 2.0);
        t.titled("2 over");
        t.until("no sign", |t| t.b.sounds() == [Sound::None]);
        // By itself the page does not get it back, but with a click.
        t.b.eval("see({ video: true })");
        t.titled("3 NotAllowedError");
        // The saved grant still needs a click after moving the stopped page.
        t.open_beside("about:blank");
        t.b.select_tab(0, Instant::now());
        let old = t.move_tab();
        drop(old);
        t.b.eval("see({ video: true, audio: true })");
        t.titled("4 NotAllowedError");
        assert_eq!(t.b.sounds(), [Sound::None]);
        t.click(WRITE);
        t.titled("5 sees Made-up camera");
        t.until("the sign", |t| t.b.sounds() == [Sound::Camera]);
        t.b.read_aloud(true);
        let button = |b: &Browser| b.reading()?.find("Button", "Turn off camera").map(|v| v.0);
        t.until("accessible capture button", |t| button(&t.b).is_some());
        assert!(t.b.reader_wants(button(&t.b).unwrap(), Touch::Press, Instant::now()));
        t.until("capture ended", |t| t.b.sounds() == [Sound::None]);
    }
}

#[test]
fn a_page_that_is_refused_does_not_ask_again_by_itself() {
    lean_sys::capture::make_up();
    let at = serve();
    for page_processes in [false, true] {
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/see"));
        t.asked(&format!("{at} wants to use your camera and microphone"));
        t.answer(false);
        t.titled("1 NotAllowedError");
        t.click(WRITE);
        t.titled("2 NotAllowedError");
        assert_eq!((t.b.permission_question(), t.b.sounds()), (None, vec![Sound::None]));
    }
}

/// Needs `leanium-call` and `leanium-decode` beside the test.
#[test]
fn a_call_carries_sound() {
    lean_sys::capture::make_up();
    let at = serve();
    for page_processes in [false, true] {
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/call"));
        t.asked(&format!("{at} wants to use your microphone"));
        t.answer(true);
        t.titled("1 hears audio true");
        t.until("the sign", |t| t.b.sounds() == [Sound::Microphone]);
    }
}

/// Needs the same.
#[test]
fn a_call_carries_pictures() {
    lean_sys::capture::make_up();
    let at = serve();
    for page_processes in [false, true] {
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/film"));
        t.asked(&format!("{at} wants to use your camera"));
        t.answer(true);
        t.titled("1 sees video true");
    }
}

/// The picker of the system is made up here, as is what it gives.
#[test]
fn the_screen_is_shared_after_a_click_with_a_sign() {
    lean_sys::capture::make_up();
    let at = serve();
    for page_processes in [false, true] {
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/share"));
        t.titled("1 NotAllowedError");
        assert_eq!(t.b.sounds(), [Sound::None]);
        t.click(WRITE);
        t.titled("2 shares Screen");
        t.until("the sign", |t| t.b.sounds() == [Sound::Screen]);
        let sign = place_of(Zone::Sound(0), SIZE.0 as f32, Ends::default(), TabRow { tabs: 1, ..TabRow::default() }, false);
        t.press(sign.x + sign.width / 2.0, sign.y + sign.height / 2.0);
        t.titled("3 over");
        t.until("no sign", |t| t.b.sounds() == [Sound::None]);
        t.b.eval("share()");
        t.titled("4 NotAllowedError");
    }
}

#[test]
fn site_menu_revokes_live_microphone_and_blocks_reload() {
    lean_sys::capture::make_up();
    let at = serve();
    let mut t = Bench::new(false, None);
    t.open(&format!("{at}/see"));
    t.asked(&format!("{at} wants to use your camera and microphone"));
    t.answer(true);
    t.titled("1 sees Made-up camera");
    t.until("both devices", |t| t.b.sounds() == [Sound::Both]);
    let site = place_of(
        Zone::Site,
        SIZE.0 as f32,
        Ends::default(),
        TabRow {
            tabs: 1,
            ..TabRow::default()
        },
        false,
    );
    let set = |t: &mut Bench, answer: &str| {
        t.press(site.x + 10.0, site.y + 10.0);
        assert!(t.b.menu().unwrap().iter().any(|(label, _)| label == &at));
        assert!(t.b.choose_menu("Microphone", Instant::now()));
        assert!(t.b.choose_menu(answer, Instant::now()));
    };
    set(&mut t, "Block");
    t.until("no recording", |t| t.b.sounds() == [Sound::None]);
    t.open(&format!("{at}/see"));
    t.titled("1 NotAllowedError");
    assert_eq!(t.b.permission_question(), None);
    set(&mut t, "Ask");
    t.open(&format!("{at}/see"));
    t.asked(&format!("{at} wants to use your microphone"));
    set(&mut t, "Allow");
    t.open(&format!("{at}/see"));
    t.titled("1 sees Made-up camera");
}
