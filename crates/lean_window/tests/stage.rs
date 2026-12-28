//! What plays, outside of the window: for the keys of the keyboard and in the small window,
//! with and without page processes. Nothing of this reaches the system.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_ipc::stage::{Film, Playing, NEXT};
use lean_sys::StageKey;
use lean_window::input::Mods;
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Options, Stage, StageTools};

const SIZE: (u32, u32) = (500, 400);

const PAGE: &str = "<!doctype html><title>-</title><style>*{margin:0;border:0}button,video{display:block;width:200px;height:50px}</style>
<button id=b>small</button><button id=o>out</button><video id=v src=/red.mp4 muted loop autoplay></video><button id=sound>sound</button>
<script>
const seen = [];
const say = (what) => { seen.push(what); document.title = seen.join(' '); };
navigator.mediaSession.metadata = new MediaMetadata({ title: 'song', artist: 'who' });
navigator.mediaSession.setActionHandler('nexttrack', () => say('next'));
v.onenterpictureinpicture = (e) => say('in' + (e.pictureInPictureWindow.width > 0) + (document.pictureInPictureElement === v));
v.onleavepictureinpicture = () => say('left' + document.pictureInPictureElement);
v.onpause = () => say('pause');
v.onplay = () => { if (seen.includes('pause')) say('plays'); };
b.onclick = () => v.requestPictureInPicture().catch((e) => say(e.name));
o.onclick = () => document.exitPictureInPicture().catch((e) => say(e.name));
sound.onclick = () => { v.muted = false; };
v.requestVideoFrameCallback(() => v.requestPictureInPicture().catch((e) => say(e.name)));
</script>";

/// Two films. The second one is wanted a moment after its click.
const TWO: &str = "<!doctype html><title>-</title><style>*{margin:0;border:0}button,video{display:block;width:200px;height:50px}</style>
<button id=b>one</button><button id=o>two</button><video id=v src=/red.mp4 muted loop autoplay></video><video id=w src=/red.mp4 muted loop autoplay></video>
<script>
const no = (e) => { document.title = e.name; };
b.onclick = () => v.requestPictureInPicture().catch(no);
o.onclick = () => setTimeout(() => w.requestPictureInPicture().catch(no), 300);
let left = 2;
for (const film of [v, w]) film.requestVideoFrameCallback(() => { if (--left === 0) document.title = 'ready'; });
</script>";

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut head = [0u8; 4096];
            let n = stream.read(&mut head).unwrap_or(0);
            let (kind, body): (_, &[u8]) = if head[..n].starts_with(b"GET /red.mp4 ") {
                ("video/mp4", include_bytes!("../../lean_shell/tests/data/red.mp4"))
            } else if head[..n].starts_with(b"GET /two ") {
                ("text/html", TWO.as_bytes())
            } else {
                ("text/html", PAGE.as_bytes())
            };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(body);
        }
    });
    at
}

/// What the system would show.
#[derive(Default)]
struct Tools {
    playing: Mutex<Option<Playing>>,
    /// How often the system has heard of something.
    told: Mutex<usize>,
    film: Mutex<Option<Film>>,
    /// The site that stands above it.
    site: Mutex<String>,
    films: Mutex<usize>,
    /// What the button of the window says, once that is open.
    plays: Mutex<Option<bool>>,
    keys: Mutex<Vec<StageKey>>,
}

impl StageTools for Tools {
    fn playing(&self, playing: Option<&Playing>) {
        *self.playing.lock().unwrap() = playing.cloned();
        *self.told.lock().unwrap() += 1;
    }

    fn film(&self, film: Option<(&Film, &str)>) -> bool {
        *self.film.lock().unwrap() = film.map(|f| f.0.clone());
        if film.is_none() {
            *self.plays.lock().unwrap() = None;
        }
        if let Some((_, site)) = film {
            site.clone_into(&mut self.site.lock().unwrap());
        }
        *self.films.lock().unwrap() += usize::from(film.is_some());
        true
    }

    fn plays(&self, plays: bool) {
        if self.film.lock().unwrap().is_some() {
            *self.plays.lock().unwrap() = Some(plays);
        }
    }

    fn pressed(&self) -> Vec<StageKey> {
        std::mem::take(&mut self.keys.lock().unwrap())
    }
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
    tools: Arc<Tools>,
}

impl Bench {
    fn new(page_processes: bool, private: bool) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let tools = Arc::new(Tools::default());
        let options = Options {
            stage: Some(Stage::new(tools.clone())),
            private,
            page_processes,
            page_program: page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into()),
            ..Options::default()
        };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake, tools }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Bench) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}", self.b.title());
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.b.update(Instant::now());
            if self.b.needs_frame() {
                self.b.draw(&mut self.pixels, Instant::now());
            }
        }
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.until("the page", |t| t.b.complete() && !t.b.loading() && t.b.url() == url);
    }

    fn click(&mut self, y: f32) {
        self.b.pointer_moved(20.0, y + HEIGHT);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    fn titled(&mut self, title: &str) {
        self.until(title, |t| t.b.title() == title);
    }

    fn press(&mut self, key: StageKey) {
        self.tools.keys.lock().unwrap().push(key);
    }
}

#[test]
fn a_background_film_can_be_paused_and_detached() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, false);
        t.open(&format!("{at}/"));
        t.titled("NotAllowedError");
        assert!(t.tools.playing.lock().unwrap().is_none());
        t.click(175.0);
        t.until("first video", |t| t.tools.playing.lock().unwrap().as_ref().is_some_and(|p| p.actions & lean_ipc::stage::VIDEO != 0));
        t.b.open_tab(&format!("{at}/two"), false, Instant::now());
        t.titled("ready");
        let choose = |t: &mut Bench, label: &str| {
            t.b.pointer_moved(SIZE.0 as f32 - 20.0, HEIGHT - 20.0);
            t.b.pointer_pressed(Mods::default(), Instant::now());
            t.b.pointer_released(false, Instant::now());
            assert!(t.b.choose_menu(label, Instant::now()), "{:?}", t.b.menu());
        };
        choose(&mut t, "Pause · song");
        t.until("older film paused", |t| t.b.saved().tabs[0].title.ends_with("pause"));
        choose(&mut t, "Picture in Picture · song");
        t.until("a paused picture", |t| t.tools.film.lock().unwrap().is_some());
        assert_eq!(*t.tools.plays.lock().unwrap(), Some(false));
        assert!(t.b.url().ends_with("/two"));
    }
}

#[test]
fn a_film_in_a_small_window() {
    for (page_processes, private) in [(false, false), (true, false), (true, true)] {
        let at = serve();
        let mut t = Bench::new(page_processes, private);
        t.open(&format!("{at}/"));
        // Nobody has clicked.
        t.titled("NotAllowedError");
        assert_eq!(*t.tools.films.lock().unwrap(), 0);
        assert!(t.tools.playing.lock().unwrap().is_none());
        t.click(175.0);
        t.click(25.0);
        t.titled("NotAllowedError intruetrue");
        // One picture after the other.
        t.until("pictures", |t| *t.tools.films.lock().unwrap() > 3);
        assert!(t.tools.film.lock().unwrap().as_ref().is_some_and(|f| f.is_sound() && f.pixels[0] > 200 && f.pixels[1] < 60));
        assert_eq!(format!("http://{}", t.tools.site.lock().unwrap()), at);
        if private {
            t.press(StageKey::Next);
        } else {
            t.until("the name", |t| t.tools.playing.lock().unwrap().as_ref().is_some_and(|p| p.plays));
            let playing = t.tools.playing.lock().unwrap().clone().unwrap();
            assert_eq!((&*playing.title, &*playing.artist, playing.actions), ("song", "who", NEXT | lean_ipc::stage::VIDEO));
            t.press(StageKey::Next);
            t.titled("NotAllowedError intruetrue next");
        }
        // Its button.
        let before = t.b.title().to_owned();
        t.press(StageKey::SmallToggle);
        t.titled(&format!("{before} pause"));
        t.press(StageKey::SmallToggle);
        t.titled(&format!("{before} pause plays"));
        t.click(75.0);
        t.titled(&format!("{before} pause plays leftnull"));
        t.until("the end of the window", |t| t.tools.film.lock().unwrap().is_none());
        // It is there again, and the user closes it.
        t.click(25.0);
        t.until("the window", |t| t.tools.film.lock().unwrap().is_some());
        t.press(StageKey::SmallClose);
        t.until("the end", |t| t.b.title().matches("leftnull").count() == 2 && t.tools.film.lock().unwrap().is_none());
        // Once more, for a film that rests where it was then: its picture comes again.
        t.click(25.0);
        t.until("the window", |t| t.tools.film.lock().unwrap().is_some());
        t.press(StageKey::SmallClose);
        t.until("the end", |t| t.b.title().matches("leftnull").count() == 3 && t.tools.film.lock().unwrap().is_none());
        // It goes with its page. The film rests since it was closed.
        t.click(25.0);
        t.until("the window", |t| t.tools.film.lock().unwrap().is_some());
        assert_eq!(*t.tools.plays.lock().unwrap(), Some(false));
        t.b.navigate("about:blank", Instant::now());
        t.until("nothing", |t| t.tools.film.lock().unwrap().is_none() && t.tools.playing.lock().unwrap().is_none());
        assert_eq!(*t.tools.told.lock().unwrap() == 0, private, "the system hears nothing of a private window");
    }
}

#[test]
fn a_second_wish_that_is_refused_ends_the_first() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, false);
        t.open(&format!("{at}/two"));
        t.titled("ready");
        t.click(25.0);
        t.until("the window", |t| t.tools.film.lock().unwrap().is_some());
        // The page has the click for this, but the user is somewhere else when it asks.
        t.click(75.0);
        t.b.set_in_front(false);
        t.until("the end of the window", |t| t.tools.film.lock().unwrap().is_none());
    }
}

/// Ten seconds of silence that count as sound.
fn long_wav() -> Vec<u8> {
    let data = 160_000u32;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    out.extend(8000u32.to_le_bytes());
    out.extend(16_000u32.to_le_bytes());
    out.extend(b"\x02\0\x10\0data");
    out.extend(data.to_le_bytes());
    out.resize(out.len() + data as usize, 0);
    out
}

/// What begins without sound and wants to be heard later, without the user, is stopped: it never
/// gets the keys.
#[test]
fn nobody_has_let_it_be_heard() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut head = [0u8; 4096];
                let n = stream.read(&mut head).unwrap_or(0);
                let (kind, body) = if head[..n].starts_with(b"GET /long.wav ") {
                    ("audio/wav", long_wav())
                } else if head[..n].starts_with(b"GET /slow.css ") {
                    std::thread::sleep(Duration::from_millis(1500));
                    ("text/css", Vec::new())
                } else {
                    let page = "<!doctype html><script>navigator.mediaSession.metadata = new MediaMetadata({ title: 'early' });
                        const a = new Audio('/long.wav'); a.muted = true; a.play().then(() => { a.muted = false; setTimeout(() => document.title = a.paused, 300); });</script>
                        <link rel=stylesheet href=/slow.css><p>x";
                    ("text/html", page.into())
                };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(&body);
            });
        }
    });
    for page_processes in [false, true] {
        let mut t = Bench::new(page_processes, false);
        t.open(&format!("{at}/"));
        t.titled("true");
        assert!(t.tools.playing.lock().unwrap().is_none());
    }
}
