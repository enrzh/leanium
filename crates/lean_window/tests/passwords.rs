//! Saving passwords and filling them in, with and without page processes. The profiles are
//! made for this and their key is made up, as all names and passwords are. Nothing here
//! touches the keychain or the clipboard.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{Profile, ProfileOptions};
use lean_window::input::{parse_key, Key, Mods};
use lean_window::scroll::Phase;
use lean_window::ui::{HEIGHT, ROW};
use lean_window::{Answer, Browser, Options};

const SIZE: (u32, u32) = (600, 400);
const SECRET: &str = "made-up-7c1";

const LOGIN: &str = "<!doctype html><title>login</title><style>*{margin:0;border:0;padding:0}input,button{display:block;width:300px;height:40px}</style>
<form action=/in method=post><input id=u name=u><input id=p name=p type=password><button>go</button></form>
<script>
const seen = new Set();
for (const t of ['focusin', 'mousedown', 'mouseup', 'click', 'mousemove', 'keydown', 'input', 'change', 'blur'])
    addEventListener(t, () => { seen.add(t); document.title = [u.value, p.value, [...seen].sort().join(' ')].join('|'); }, true);
</script>";

/// Script that leads the user to the password with his first key.
const LEADS: &str = "<script>document.forms[0].onsubmit = (e) => e.preventDefault(); addEventListener('keydown', () => p.focus(), { once: true })</script>";

/// To sign up. It writes down what the page notices of a password.
const SIGN_UP: &str = "<!doctype html><title>login</title><style>*{margin:0;border:0;padding:0}input,button{display:block;width:300px;height:40px}</style>
<form action=/in method=post><input id=u name=u><input id=p name=p type=password minlength=8 maxlength=16 pattern='(?=.*\\d)[A-Za-z\\d]+'><input id=q type=password><button>go</button></form>
<script>
const seen = new Set();
for (const t of ['focusin', 'input', 'change'])
    addEventListener(t, () => { seen.add(t); document.title = [u.value, p.value.length, p.value == q.value, p.validity.valid, [...seen].sort().join(' ')].join('|'); }, true);
</script>";

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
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
            let path = String::from_utf8_lossy(&got).split(' ').nth(1).unwrap_or("").to_owned();
            let body = match path.as_str() {
                "/address" => "<!doctype html><title>checkout</title><style>*{margin:0;border:0;padding:0}input,button{display:block;width:300px;height:40px}</style>
                    <form action=/in method=post><input name=name id=u><input name=street id=v><input name=city id=w><button>go</button></form>
                    <script>for(const k of ['input','focusin']) addEventListener(k,()=>document.title='focusin|'+[u.value,v.value,w.value].join('|'),true)</script>".into(),
                "/frame" => "<!doctype html><style>*{margin:0;border:0}</style><iframe src=/child></iframe>
                    <script>onmessage = e => document.title = e.data</script>".into(),
                "/foreign" => format!("{LOGIN}<script>for(const k of ['focusin','input']) addEventListener(k,()=>parent.postMessage('foreign|'+p.value,'*'),true)</script>"),
                "/child" => format!("{LOGIN}<script>addEventListener('input',()=>parent.document.title=u.value+'|'+p.value,true)</script>"),
                "/in" => "<title>in</title>in".to_owned(),
                "/new" => SIGN_UP.to_owned(),
                "/script" => format!("{LOGIN}{LEADS}"),
                _ => LOGIN.to_owned(),
            };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    at
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
    dir: PathBuf,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Bench {
    fn new(name: &str, page_processes: bool, private: bool) -> Bench {
        let dir = std::env::temp_dir().join(format!("lean_window-passwords-{name}-{page_processes}-{private}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let profile = (!private).then(|| Profile::open_with_key(&dir, ProfileOptions::default(), [3; 32]).unwrap());
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let page_program = page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into());
        let options = Options { page_processes, page_program, profile, ..Options::default() };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake, dir }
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
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}", self.b.title());
            self.step();
        }
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.step();
        self.until("the page", |t| t.b.complete() && !t.b.loading() && t.b.url() == url);
    }

    /// Clicks at a point of the window, a moment later than now.
    fn click(&mut self, x: f32, y: f32) {
        self.click_at(x, y, Instant::now() + Duration::from_secs(1));
    }

    fn click_at(&mut self, x: f32, y: f32, now: Instant) {
        self.b.pointer_moved(x, y);
        self.b.pointer_pressed(Mods::default(), now);
        self.b.pointer_released(false, now);
    }

    fn field(&mut self, line: u8) {
        self.click(20.0, HEIGHT + f32::from(line) * 40.0 + 20.0);
        self.until("the page to hear of it", |t| t.b.title().contains("focusin"));
        self.quiet();
    }

    /// What was going to happen has happened.
    fn quiet(&mut self) {
        for _ in 0..30 {
            self.step();
        }
        self.until("rest", |t| t.b.settled());
    }

    /// Presses a key, a moment later than now.
    fn key(&mut self, name: &str) {
        self.key_at(name, Instant::now() + Duration::from_secs(1));
    }

    fn key_at(&mut self, name: &str, now: Instant) {
        let (k, m) = parse_key(name).unwrap();
        self.b.key(&k, m, now);
        self.b.key_up(&k, m);
    }

    fn typed(&mut self, text: &str) {
        for c in text.chars() {
            let key = Key::Text(c.to_string());
            self.b.key(&key, Mods::default(), Instant::now());
            self.b.key_up(&key, Mods::default());
        }
        self.quiet();
    }

    /// Logs in as the user does.
    fn login(&mut self, at: &str, name: &str, password: &str) {
        self.open(&format!("{at}/"));
        self.field(0);
        self.typed(name);
        self.field(1);
        self.typed(password);
        self.key("enter");
        self.until("the next page", |t| t.b.title() == "in" && t.b.complete());
        self.quiet();
    }

    fn names(&self) -> Option<Vec<String>> {
        self.b.password_offer().map(|o| o.0.into_iter().map(str::to_owned).collect())
    }
}

fn both(name: &str, f: impl Fn(&mut Bench, &str)) {
    for page_processes in [false, true] {
        f(&mut Bench::new(name, page_processes, false), &serve());
    }
}

#[test]
fn a_password_is_saved_and_comes_back_after_a_click() {
    both("click", |t, at| {
        t.login(at, "me", SECRET);
        assert_eq!(t.b.password_question(), Some((at, "me", false)));
        // The button is in the bar.
        t.click(400.0, HEIGHT - 20.0);
        assert_eq!(t.b.password_question(), None);
        let raw = std::fs::read(t.dir.join("secret-passwords")).unwrap();
        assert!(!raw.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));

        t.open(&format!("{at}/"));
        assert_eq!(t.names(), None);
        t.field(1);
        assert_eq!(t.names(), Some(vec!["me".to_owned()]));
        assert!(t.b.title().starts_with("||"), "{}", t.b.title());
        // The first line is only a label.
        let place = t.b.password_offer().unwrap().1;
        t.click(place.x + 10.0, place.y + ROW * 0.5);
        t.quiet();
        assert!(t.b.title().starts_with("||"), "{}", t.b.title());
        t.click(place.x + 10.0, place.y + ROW * 1.5);
        t.until("the login", |t| t.b.title().starts_with(&format!("me|{SECRET}|")));
        t.quiet();
        assert_eq!(t.names(), None);

        // The same again is no question, another one is.
        t.key("enter");
        t.until("the next page", |t| t.b.title() == "in" && t.b.complete());
        t.quiet();
        assert_eq!(t.b.password_question(), None);
        t.login(at, "me", "made-up-2");
        assert_eq!(t.b.password_question(), Some((at, "me", true)));
        assert!(!String::from_utf8_lossy(&t.b.saved().to_bytes()).contains("made-up"));
    });
}

#[test]
fn a_frame_gets_a_login_only_by_choice() {
    both("frame", |t, at| {
        t.login(at, "me", SECRET);
        assert!(t.b.answer_password(Answer::Save));
        t.open(&format!("{at}/frame"));
        t.click(20.0, HEIGHT + 60.0);
        t.until("the embedded login", |t| t.names().is_some());
        assert_eq!(t.names(), Some(vec!["me".to_owned()]));
        assert!(!t.b.title().contains(SECRET));
        let place = t.b.password_offer().unwrap().1;
        t.click(place.x + 10.0, place.y + ROW * 1.5);
        t.until("the chosen login", |t| t.b.title() == format!("me|{SECRET}"));
    });
}

#[test]
fn a_frame_loses_the_offer_on_navigation_to_another_origin() {
    both("frame-away", |t, at| {
        let other = serve();
        t.login(at, "me", SECRET);
        assert!(t.b.answer_password(Answer::Save));
        t.open(&format!("{at}/frame"));
        t.click(20.0, HEIGHT + 60.0);
        t.until("the offer", |t| t.names().is_some());
        let place = t.b.password_offer().unwrap().1;
        t.b.eval(&format!("document.querySelector('iframe').src='{other}/foreign'"));
        t.until("the old offer to disappear", |t| t.names().is_none());
        t.quiet();
        t.click(20.0, HEIGHT + 60.0);
        t.until("focus in the new frame", |t| t.b.title().starts_with("foreign|"));
        t.quiet();
        assert_eq!(t.names(), None);
        t.click(place.x + 10.0, place.y + ROW * 1.5);
        t.quiet();
        assert_eq!(t.b.title(), "foreign|");
    });
}

/// While two fingers bring the page before, the one with the field is not what is seen.
#[test]
fn the_list_goes_with_its_page() {
    both("swipe", |t, at| {
        t.login(at, "me", SECRET);
        assert!(t.b.answer_password(Answer::Save));
        t.open(&format!("{at}/"));
        t.field(1);
        let place = t.b.password_offer().unwrap().1;
        t.b.pointer_moved(500.0, HEIGHT + 250.0);
        let slide = |t: &mut Bench, dx: f32, phase| t.b.scroll_phase(dx, 0.0, phase, Instant::now());
        slide(t, 0.0, Phase::Began);
        for _ in 0..8 {
            slide(t, -30.0, Phase::Moved);
        }
        assert_eq!(t.names(), None);
        t.key("down");
        t.key("enter");
        t.click(place.x + 10.0, place.y + ROW * 1.5);
        for _ in 0..50 {
            t.step();
            assert_eq!(t.names(), None);
        }
        assert!(t.b.title().starts_with("||"), "{}", t.b.title());
        for _ in 0..10 {
            slide(t, 30.0, Phase::Moved);
        }
        slide(t, 0.0, Phase::Ended);
        t.quiet();
        // It is there again with its page.
        assert_eq!(t.names(), Some(vec!["me".to_owned()]));
        let place = t.b.password_offer().unwrap().1;
        t.click(place.x + 10.0, place.y + ROW * 1.5);
        t.until("the login", |t| t.b.title().starts_with(&format!("me|{SECRET}|")));
    });
}

#[test]
fn keys_choose_among_several() {
    both("keys", |t, at| {
        for name in ["one", "two"] {
            t.login(at, name, &format!("{SECRET}{name}"));
            assert!(t.b.answer_password(Answer::Save));
        }
        t.open(&format!("{at}/"));
        t.field(0);
        assert_eq!(t.names(), Some(vec!["two".to_owned(), "one".to_owned()]));
        t.key("escape");
        assert_eq!(t.names(), None);
        t.field(1);
        t.key("down");
        t.key("down");
        assert!(t.b.title().starts_with("||"));
        t.key("enter");
        t.until("the login", |t| t.b.title().starts_with(&format!("one|{SECRET}one|")));
    });
}

#[test]
fn what_comes_too_early_releases_nothing() {
    both("early", |t, at| {
        // From before the question is there, so that the first click is too early for sure.
        let mut now = Instant::now();
        t.login(at, "me", SECRET);
        // The question waits as well, and each click has it wait again.
        for _ in 0..5 {
            t.click_at(400.0, HEIGHT - 20.0, now);
            assert!(t.b.password_question().is_some());
            now += Duration::from_millis(400);
        }
        assert!(t.b.answer_password(Answer::Save));

        for by_key in [false, true] {
            let mut now = Instant::now();
            t.open(&format!("{at}/"));
            t.field(1);
            assert!(t.names().is_some());
            let place = t.b.password_offer().unwrap().1;
            // Together much longer than the list has to wait.
            for i in 0..6 {
                match by_key {
                    true => t.key_at(if i % 2 == 0 { "down" } else { "enter" }, now),
                    false => t.click_at(place.x + 10.0, place.y + ROW * 1.5, now),
                }
                now += Duration::from_millis(400);
            }
            t.quiet();
            assert!(t.b.title().starts_with("||"), "{}", t.b.title());
            assert!(t.names().is_some());
            now += Duration::from_millis(200);
            match by_key {
                true => {
                    t.key_at("down", now);
                    t.key_at("enter", now);
                }
                false => t.click_at(place.x + 10.0, place.y + ROW * 1.5, now),
            }
            t.until("the login", |t| t.b.title().starts_with(&format!("me|{SECRET}|")));
        }
    });
}

#[test]
fn the_question_ends_on_another_site() {
    both("elsewhere", |t, at| {
        t.login(at, "me", SECRET);
        assert!(t.b.password_question().is_some());
        // Another page of the site changes nothing.
        t.open(&format!("{at}/"));
        assert_eq!(t.b.password_question(), Some((at, "me", false)));
        // Another origin of it neither: hosts without a name are a site with all their ports.
        let other = serve();
        t.open(&format!("{other}/"));
        assert_eq!(t.b.password_question(), Some((at, "me", false)));
        t.open("data:text/html,<title>x</title>x");
        t.quiet();
        assert_eq!(t.b.password_question(), None);
        assert!(!t.b.answer_password(Answer::Save));
        t.open(&format!("{at}/"));
        assert_eq!((t.b.password_question(), t.names()), (None, None));
        assert!(!t.dir.join("secret-passwords").exists());

        // What is saved on the way belongs to the origin of the login only.
        t.login(at, "me", SECRET);
        t.open(&format!("{other}/"));
        assert!(t.b.answer_password(Answer::Save));
        t.field(1);
        assert_eq!(t.names(), None);
        t.open(&format!("{at}/"));
        t.field(1);
        assert_eq!(t.names(), Some(vec!["me".to_owned()]));
    });
}

#[test]
fn an_older_question_replaces_nothing_newer() {
    // Whether there was one before, so that both questions are about replacing it.
    for update in [false, true] {
        both("older", |t, at| {
            if update {
                t.login(at, "me", "made-up-0");
                assert!(t.b.answer_password(Answer::Save));
            }
            t.login(at, "me", "made-up-1");
            t.b.open_tab(&format!("{at}/"), false, Instant::now());
            t.login(at, "me", "made-up-2");
            assert_eq!(t.b.password_question(), Some((at, "me", update)));
            assert!(t.b.answer_password(Answer::Save));

            t.b.select_tab(0, Instant::now());
            t.quiet();
            assert_eq!(t.b.password_question(), Some((at, "me", update)));
            assert!(!t.b.answer_password(Answer::Save));
            // One that has said nothing of replacing does so now, the other is over.
            assert_eq!(t.b.password_question(), (!update).then_some((at, "me", true)));
            t.open(&format!("{at}/"));
            t.field(1);
            let place = t.b.password_offer().expect("the list").1;
            t.click(place.x + 10.0, place.y + ROW * 1.5);
            t.until("the login", |t| t.b.title().starts_with("me|made-up-2|"));
            // Whoever has read it may still want it.
            assert_eq!(t.b.answer_password(Answer::Save), !update);
        });
    }
}

#[test]
fn where_script_has_led_the_user_only_a_click_releases() {
    both("led", |t, at| {
        t.login(at, "me", SECRET);
        assert!(t.b.answer_password(Answer::Save));
        t.open(&format!("{at}/script"));
        t.key("down");
        t.until("the list", |t| t.names().is_some());
        t.quiet();
        for key in ["down", "enter", "up", "enter"] {
            t.key(key);
        }
        t.quiet();
        assert!(t.b.title().starts_with("||"), "{}", t.b.title());
        let place = t.b.password_offer().expect("the list").1;
        t.click(place.x + 10.0, place.y + ROW * 1.5);
        t.until("the login", |t| t.b.title().starts_with(&format!("me|{SECRET}|")));
    });
}

#[test]
fn another_origin_gets_and_notices_nothing() {
    both("origin", |t, at| {
        t.login(at, "me", SECRET);
        assert!(t.b.answer_password(Answer::Save));
        let other = serve();
        let mut seen = Vec::new();
        for site in [at, other.as_str()] {
            t.open(&format!("{site}/"));
            t.field(0);
            assert_eq!(t.names().is_some(), site == at);
            // Over the list, if there is one.
            t.b.pointer_moved(30.0, HEIGHT + 60.0);
            t.quiet();
            seen.push(t.b.title().to_string());
        }
        assert_eq!(seen[0], seen[1]);
        assert!(t.b.clear_passwords() && !t.dir.join("secret-passwords").exists());
        t.open(&format!("{at}/"));
        t.field(0);
        assert_eq!(t.names(), None);
    });
}

#[test]
fn never_is_never_and_private_windows_do_not_ask() {
    both("never", |t, at| {
        t.login(at, "me", SECRET);
        assert!(t.b.answer_password(Answer::Never));
        t.login(at, "me", SECRET);
        assert_eq!(t.b.password_question(), None);
        let mut private = Bench::new("never", false, true);
        private.login(at, "me", SECRET);
        assert_eq!(private.b.password_question(), None);
    });
}

#[test]
fn a_new_password_is_made_after_a_click_and_saved_when_sent() {
    both("new", |t, at| {
        t.open(&format!("{at}/new"));
        t.field(1);
        assert_eq!(t.names().map(|n| n.len()), Some(1));
        assert!(t.b.title().starts_with("|0|true|"), "{}", t.b.title());
        let place = t.b.password_offer().expect("the list").1;
        t.click(place.x + 10.0, place.y + ROW * 1.5);
        t.until("the password", |t| t.b.title().starts_with("|16|true|true|"));
        t.quiet();
        assert_eq!(t.names(), None);
        // Nothing is saved before it is sent.
        assert!(!t.dir.join("secret-passwords").exists());
        t.key("enter");
        t.until("the next page", |t| t.b.title() == "in" && t.b.complete());
        t.quiet();
        assert_eq!(t.b.password_question(), None);
        t.open(&format!("{at}/"));
        t.field(1);
        assert_eq!(t.names(), Some(vec![String::new()]));
    });
}

#[test]
fn a_new_password_is_not_lost_with_its_page() {
    both("lost", |t, at| {
        t.open(&format!("{at}/new"));
        t.field(1);
        let place = t.b.password_offer().expect("the list").1;
        t.click(place.x + 10.0, place.y + ROW * 1.5);
        t.until("the password", |t| t.b.title().starts_with("|16|"));
        t.open(&format!("{at}/"));
        t.quiet();
        assert_eq!(t.b.password_question(), Some((at, "", false)));
        // Where none would be saved none is offered.
        let mut private = Bench::new("lost", false, true);
        private.open(&format!("{at}/new"));
        private.field(1);
        assert_eq!(private.names(), None);
    });
}

fn submit_address(t: &mut Bench, at: &str) {
    t.open(&format!("{at}/address"));
    for (line, value) in [(0, "Ada"), (1, "Oak Road"), (2, "Bonn")] {
        t.field(line);
        t.typed(value);
    }
    assert!(t.b.question_text().is_none());
    t.key("enter");
    t.until("submitted", |t| t.b.title() == "in" && t.b.complete());
    t.quiet();
}

#[test]
fn address_requires_save_and_fill_choices_and_can_be_edited_and_deleted() {
    both("address", |t, at| {
        for yes in [false, true] {
            submit_address(t, at);
            assert!(t.b.question_text().unwrap().contains("Oak Road"));
            assert!(!t.dir.join("secret-addresses").exists());
            let (en, de) = if yes { ("Yes", "Ja") } else { ("No", "Nein") };
            let (x, y) = t.b.question_place(en).or_else(|| t.b.question_place(de)).unwrap();
            t.click(x, y);
            assert_eq!(t.dir.join("secret-addresses").exists(), yes);
        }
        t.open("about:addresses");
        t.typed("X");
        t.key("enter");
        t.open(&format!("{at}/address"));
        t.field(0);
        assert_eq!(t.names(), Some(vec!["AdaX Oak Road Bonn".into()]));
        t.key("down");
        t.quiet();
        assert_eq!(t.b.title(), "focusin|||");
        t.key("enter");
        t.until("address filled", |t| t.b.title() == "focusin|AdaX|Oak Road|Bonn");
        t.open("about:addresses");
        for _ in 0..2 {
            t.click(520.0, HEIGHT + 60.0);
            t.quiet();
        }
        t.open(&format!("{at}/address"));
        t.field(0);
        assert!(t.names().is_none());
    });
}

#[test]
fn address_capture_is_off_in_private_windows() {
    let mut t = Bench::new("address-private", false, false);
    let at = serve();
    submit_address(&mut t, &at);
    let (x, y) = t.b.question_place("Yes").or_else(|| t.b.question_place("Ja")).unwrap();
    t.click(x, y);
    let private = t.b.house().open(lean_window::Wish::fresh(true), SIZE, 1.0);
    let _ordinary = std::mem::replace(&mut t.b, private);
    assert!(t.b.is_private());
    t.open(&format!("{at}/address"));
    t.field(0);
    assert!(t.names().is_none());
    t.typed("Other");
    t.field(1);
    t.typed("New Road");
    t.field(2);
    t.typed("Bonn");
    t.key("enter");
    t.until("submitted", |t| t.b.title() == "in" && t.b.complete());
    t.quiet();
    assert!(t.b.question_text().is_none());
}
