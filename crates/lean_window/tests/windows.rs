//! Several windows of one profile, and private ones beside them. All of it on a server of this
//! machine, with profiles that go away again.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_ipc::access::Touch;
use lean_net::{OnLocked, Profile, ProfileOptions};
use lean_window::input::{parse_key, Key, Mods};
use lean_window::{Browser, Keeper, Options, Placement, Wish};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("lean_window-windows-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Dir(dir)
    }

    /// The profile, once the last browser has let go of it.
    fn profile(&self) -> Option<Profile> {
        let start = Instant::now();
        loop {
            let options = ProfileOptions { on_locked: OnLocked::Fail, ..ProfileOptions::default() };
            match Profile::open_with(&self.0, options) {
                Ok(p) => return Some(p),
                Err(e) => assert!(start.elapsed() < Duration::from_secs(20), "{e}"),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What a page that is opened finds, as its title. With `?name` it leaves that everywhere.
const PAGE: &str = "<!doctype html><title>-</title><body style='margin:0;height:3000px'>x<script>
const own = location.search.slice(1);
const heard = window.heard = [];
const channel = new BroadcastChannel('all');
channel.onmessage = (e) => heard.push('channel ' + e.data);
addEventListener('storage', (e) => heard.push('storage ' + e.newValue));
document.title = [document.cookie, localStorage.who, String(opener)].join('|');
if (own) {
    document.cookie = 'who=' + own + ';max-age=1000';
    localStorage.who = own;
    channel.postMessage(own);
}
</script>";
/// Tells every page that asks how many have done so.
const WORKER: &str = "let n = 0; onconnect = (e) => e.ports[0].postMessage(++n)";

/// Returns the address and what was asked for: the path and the cookies.
fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut head, mut chunk) = (Vec::new(), [0; 2048]);
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => head.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let path = head.split(' ').nth(1).unwrap_or("").to_owned();
            let cookie = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("cookie: ").map(str::to_owned));
            log.lock().unwrap().push(format!("{path} {}", cookie.unwrap_or_default()));
            let (kind, body) = match path.as_str() {
                "/w.js" => ("text/javascript", WORKER),
                "/draft" => ("text/html", "<input id=q><input type=password id=p><script>1</script>"),
                "/kept" => ("text/plain", "kept"),
                _ => ("text/html", PAGE),
            };
            let cache = if path == "/kept" { "max-age=1000" } else { "no-store" };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nCache-Control: {cache}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    (url, asked)
}

struct Bench {
    all: Vec<Browser>,
    wake: Receiver<()>,
    pixels: Vec<u32>,
    asked: u32,
}

impl Bench {
    fn new(options: Options) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let first = Browser::new(Options { windows: true, system_pressure: false, ..options }, (600, 400), 1.0, waker);
        Bench { all: vec![first], wake, pixels: vec![0; 600 * 400], asked: 0 }
    }

    /// Opens what the user wishes for in this window. Returns the place of the new one.
    fn grant(&mut self, from: usize) -> usize {
        let wish = self.all[from].take_wish().expect("a window is wished for");
        let at = self.open_window(wish);
        self.settle();
        at
    }

    fn open_window(&mut self, wish: Wish) -> usize {
        let new = self.all[0].house().open(wish, (600, 400), 1.0);
        self.all.iter_mut().for_each(|b| b.set_in_front(false));
        self.all.push(new);
        let at = self.all.len() - 1;
        self.all[at].set_in_front(true);
        at
    }

    fn close(&mut self, at: usize) {
        self.all.remove(at).close();
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        for b in &mut self.all {
            b.update(Instant::now());
            if b.needs_frame() {
                b.draw(&mut self.pixels, Instant::now());
            }
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&[Browser]) -> bool) {
        let start = Instant::now();
        while !done(&self.all) {
            let lines: Vec<String> = self.all.iter().map(Browser::tabs_line).collect();
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {lines:?}");
            self.step();
        }
    }

    fn settle(&mut self) {
        self.step();
        self.until("settled", |all| all.iter().all(Browser::settled));
    }

    fn open(&mut self, at: usize, url: &str) -> String {
        self.all[at].open_tab(url, false, Instant::now());
        self.settle();
        self.all[at].title().to_owned()
    }

    fn key(&mut self, at: usize, name: &str) -> bool {
        let name = if cfg!(target_os = "macos") { name.to_owned() } else { name.replace("cmd", "ctrl") };
        let (key, mods) = parse_key(&name).unwrap();
        self.all[at].key(&key, mods, Instant::now())
    }

    fn write(&mut self, at: usize, text: &str) {
        for c in text.chars() {
            self.all[at].key(&Key::Text(c.into()), Mods::default(), Instant::now());
        }
    }

    /// The answer of a promise in the page in front, which that has as its title for a moment.
    fn ask(&mut self, at: usize, script: &str) -> String {
        // The answer before this one may still be there.
        self.asked += 1;
        let start = format!("{} is:", self.asked);
        self.all[at].eval(&format!("document.title = '...'; Promise.resolve({script}).then((v) => document.title = '{start}' + v); 0"));
        self.until(script, |all| all[at].title().starts_with(&start));
        self.all[at].title()[start.len()..].to_owned()
    }
}

const COUNT: &str = "new Promise((ok) => { const w = window.w = new SharedWorker('/w.js'); w.port.onmessage = (e) => ok(e.data) })";
const PAUSE: &str = "new Promise((ok) => setTimeout(() => ok(heard.sort().join()), 300))";

/// Whether a file under `dir` has these bytes in it or in its name.
fn holds(dir: &Path, text: &str) -> bool {
    std::fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
        let path = e.path();
        let named = e.file_name().to_string_lossy().contains(text);
        named || if path.is_dir() { holds(&path, text) } else { std::fs::read(&path).is_ok_and(|b| b.windows(text.len()).any(|w| w == text.as_bytes())) }
    })
}

#[test]
fn windows_have_the_same_profile_and_tabs_of_their_own() {
    let (site, asked) = serve();
    let mut t = Bench::new(Options::default());
    t.open(0, &format!("{site}/?one"));
    assert!(t.key(0, "cmd+n"));
    let two = t.grant(0);
    assert_eq!((t.all[two].url(), t.all[two].tab_count().0, t.all[0].tab_count().0), ("about:newtab", 1, 1));
    assert!(!t.all[two].is_private());
    assert_eq!(t.open(two, &format!("{site}/?two")), "who=one|one|null");
    assert_eq!(t.ask(0, PAUSE), "channel two,storage two");
    assert_eq!((t.ask(0, COUNT), t.ask(two, COUNT)), ("1".into(), "2".into()), "one worker for both");
    let kept = || asked.lock().unwrap().iter().filter(|a| a.starts_with("/kept")).count();
    assert_eq!(t.ask(0, "fetch('/kept').then((r) => r.text())"), "kept");
    assert_eq!(t.ask(two, "fetch('/kept').then((r) => r.text())"), "kept");
    assert_eq!(kept(), 1, "one cache");

    // The other goes on when one is closed, and that comes back as a window.
    t.all[two].set_place(Placement { x: 10.0, y: 20.0, width: 600.0, height: 400.0 });
    t.close(two);
    t.settle();
    assert_eq!(t.ask(0, "localStorage.who"), "two");
    t.key(0, "cmd+shift+t");
    let wish = t.all[0].take_wish().expect("the window");
    assert_eq!(wish.place(), Some(Placement { x: 10.0, y: 20.0, width: 600.0, height: 400.0 }));
    let two = t.open_window(wish);
    t.settle();
    assert_eq!(t.all[two].url(), format!("{site}/?two"));
    // A tab that was closed in one can be opened again in the other.
    t.open(two, &format!("{site}/three"));
    t.all[two].close_tab(1, Instant::now());
    t.key(0, "cmd+shift+t");
    t.settle();
    assert!(t.all[0].url().starts_with(&site) && t.all[0].tab_count().0 == 2 && t.all[0].take_wish().is_none());
}

#[test]
fn each_window_keeps_the_screen_on_for_itself() {
    let (at, _) = serve();
    let said = Arc::new(Mutex::new(Vec::new()));
    let log = said.clone();
    let keeper = Keeper(Arc::new(move |page, on| {
        log.lock().unwrap().push((page, on));
        true
    }));
    let mut t = Bench::new(Options { keeper: Some(keeper), ..Options::default() });
    t.open(0, &at);
    t.open_window(Wish::to(&at));
    t.settle();
    // One in a house of its own.
    t.open_window(Wish::fresh(true));
    t.open(2, &at);
    for i in 0..3 {
        assert_eq!(t.ask(i, "navigator.wakeLock.request().then((l) => (window.l = l).type)"), "screen");
        t.until("it", |_| said.lock().unwrap().len() == i + 1);
    }
    let pages: Vec<u64> = said.lock().unwrap().iter().map(|s| s.0).collect();
    assert!(said.lock().unwrap().iter().all(|s| s.1) && pages[0] != pages[1] && pages[1] != pages[2] && pages[0] != pages[2]);
    // One lets go, one is closed: the other goes on.
    assert_eq!(t.ask(0, "l.release()"), "undefined");
    t.until("the first", |_| said.lock().unwrap().len() == 4);
    t.close(2);
    assert_eq!(said.lock().unwrap()[3..], [(pages[0], false), (pages[2], false)]);
    assert_eq!(t.ask(1, "l.released"), "false");
    t.close(1);
    assert_eq!(said.lock().unwrap().last(), Some(&(pages[1], false)));
}

#[test]
fn restart_keeps_history_and_only_ordinary_text() {
    let ((site, _), dir) = (serve(), Dir::new("draft"));
    let profile = Profile::open_with_key(&dir.0, ProfileOptions::default(), [4; 32]).unwrap();
    let options = || Options { profile: Some(profile.clone()), ..Options::default() };
    let mut t = Bench::new(options());
    t.open(0, &format!("{site}/a"));
    for path in ["b", "draft"] {
        t.all[0].navigate(&format!("{site}/{path}"), Instant::now());
        t.settle();
    }
    t.ask(0, "q.focus()");
    t.write(0, "ordinary");
    t.ask(0, "p.focus()");
    t.write(0, "madeup");
    t.settle();
    // A settled layout can still have a coalesced draft pending.
    t.until("the full draft", |all| all[0].saved().to_bytes().windows(8).any(|w| w == b"ordinary"));
    let bytes = t.all[0].saved().to_bytes();
    assert!(bytes.windows(8).any(|w| w == b"ordinary"));
    assert!(!bytes.windows(6).any(|w| w == b"madeup"));
    t.all[0].house().quit();
    t.close(0);
    drop(t);
    let bytes = std::fs::read(dir.0.join("own-session")).unwrap();
    assert!(!bytes.windows(8).any(|w| w == b"ordinary"));
    // A restart after an unclean shutdown.
    profile.write_own("running", b"1").unwrap();
    let mut t = Bench::new(options());
    t.settle();
    assert_eq!(t.ask(0, "q.value+'|'+p.value"), "ordinary|");
    for (delta, path) in [(-1,"b"),(-1,"a"),(1,"b"),(1,"draft")] {
        t.all[0].traverse(delta, Instant::now());
        t.settle();
        assert_eq!(t.all[0].url(), format!("{site}/{path}"));
    }
    assert_eq!(t.ask(0, "q.value+'|'+p.value"), "ordinary|");
}

#[test]
fn all_windows_come_back() {
    let ((site, _), dir) = (serve(), Dir::new("back"));
    let session = dir.0.join("own-session");
    let mark = dir.0.join("own-running");
    let mut t = Bench::new(Options { profile: dir.profile(), ..Options::default() });
    t.open(0, &format!("{site}/a"));
    let two = t.open_window(Wish::to(&format!("{site}/b")));
    let gone = t.open_window(Wish::to(&format!("{site}/gone")));
    t.settle();
    t.close(gone);
    t.until("both in the list", |_| std::fs::read(&session).is_ok_and(|b| [&b"/a"[..], b"/b"].iter().all(|p| b.windows(2).any(|w| w == *p))));
    // One goes, so the program still runs.
    assert!(mark.exists());
    t.all[two].set_place(Placement { x: 5.0, y: 6.0, width: 700.0, height: 500.0 });
    // The end, the one in front first.
    let house = t.all[0].house();
    house.quit();
    t.close(two);
    assert!(mark.exists());
    t.close(0);
    assert!(!mark.exists());
    drop((t, house));

    // As a power cut leaves it.
    std::fs::write(&mark, "1").unwrap();
    let mut t = Bench::new(Options { profile: dir.profile(), ..Options::default() });
    let wish = t.all[0].house().next_waiting().expect("the other one");
    assert!(!wish.is_private() && t.all[0].house().next_waiting().is_none());
    t.open_window(wish);
    t.settle();
    let urls: Vec<&str> = t.all.iter().map(Browser::url).collect();
    assert_eq!(urls, [format!("{site}/b"), format!("{site}/a")], "the one in front is the first");
    drop(t);

    // Whoever can have one window only gets all tabs in it.
    std::fs::write(&mark, "1").unwrap();
    let b = Browser::new(Options { profile: dir.profile(), ..Options::default() }, (600, 400), 1.0, Arc::new(|| {}));
    assert!(b.tab_count().0 >= 1 && b.house().next_waiting().is_none());
}

#[test]
fn a_private_window_knows_nothing_and_leaves_nothing() {
    let ((site, asked), dir, files) = (serve(), Dir::new("private"), Dir::new("private-files"));
    let mut t = Bench::new(Options { profile: dir.profile(), downloads: Some(files.0.clone()), ..Options::default() });
    t.open(0, &format!("{site}/?ordinary"));
    assert_eq!(t.ask(0, COUNT), "1");
    assert_eq!(t.ask(0, "fetch('/kept').then((r) => r.text())"), "kept");
    t.key(0, "cmd+shift+n");
    let p = t.grant(0);
    assert!(t.all[p].is_private() && t.all[p].window_title().ends_with("(Private)") && !t.all[0].window_title().contains("Private"));
    assert_eq!(t.all[p].url(), "about:newtab");

    // It finds nothing, and is not heard.
    let before = asked.lock().unwrap().len();
    assert_eq!(t.open(p, &format!("{site}/zebra?secret")), "||null");
    assert!(asked.lock().unwrap()[before..].iter().any(|a| a == "/zebra?secret "), "no cookie was sent");
    assert_eq!(t.ask(p, "[document.cookie, localStorage.who].join()"), "who=secret,secret");
    assert_eq!(t.ask(p, COUNT), "1", "a worker of its own");
    assert_eq!(t.ask(p, "fetch('/kept').then((r) => r.text())"), "kept");
    assert_eq!(asked.lock().unwrap().iter().filter(|a| a.starts_with("/kept")).count(), 2, "a cache of its own");
    assert_eq!(t.ask(0, PAUSE), "");
    assert_eq!(t.ask(0, "(channel.postMessage('x'), localStorage.who = 'y', [document.cookie, localStorage.who].join())"), "who=ordinary,y");
    assert_eq!(t.ask(p, PAUSE), "");
    // What one makes the other cannot open.
    let blob = t.ask(0, "URL.createObjectURL(new Blob(['b']))");
    assert_eq!(t.ask(p, &format!("fetch('{blob}').then(() => 'open', () => 'closed')")), "closed");

    // Another private one is with it.
    t.key(p, "cmd+shift+n");
    let q = t.grant(p);
    assert_eq!(t.open(q, &format!("{site}/zebra")), "who=secret|secret|null");
    // And from there an ordinary one is possible, which again knows nothing of it.
    t.key(q, "cmd+n");
    let o = t.grant(q);
    assert!(!t.all[o].is_private());
    assert_eq!(t.open(o, &format!("{site}/")), "who=ordinary|y|null");
    t.close(o);

    // A closed tab does not come back, nor does the window, here or elsewhere.
    t.all[q].close_tab(1, Instant::now());
    t.key(q, "cmd+shift+t");
    assert!(t.all[q].take_wish().is_none() && t.all[q].window_title().contains("no closed tab"));
    t.close(q);
    assert_eq!(t.ask(p, "localStorage.who"), "secret", "the first one goes on");
    t.close(p);
    t.key(0, "cmd+shift+t");
    let again = t.grant(0);
    t.settle();
    assert_eq!(t.all[again].url(), format!("{site}/"), "only the ordinary one");
    t.close(again);

    // It is in no suggestion.
    t.open(0, "about:newtab");
    t.write(0, "zebr");
    assert_eq!(t.all[0].address(), "zebr");

    // The next one begins with nothing.
    t.key(0, "cmd+shift+n");
    let p = t.grant(0);
    assert_eq!(t.open(p, &format!("{site}/")), "||null");
    t.close(p);
    let house = t.all[0].house();
    house.quit();
    t.close(0);
    drop((t, house));
    drop(dir.profile());
    assert!(holds(&dir.0, "ordinary"), "what is kept can be found this way");
    assert!(!holds(&dir.0, "zebra") && !holds(&dir.0, "secret"));
}

#[test]
fn private_windows_go_last_or_first() {
    let ((site, _), dir) = (serve(), Dir::new("order"));
    let mut t = Bench::new(Options { profile: dir.profile(), ..Options::default() });
    t.all[0].house().stay();
    t.open(0, &format!("{site}/a"));
    let p = t.open_window(Wish::fresh(true));
    let house = t.all[0].house();
    t.close(0);
    assert_eq!((house.count(), t.all[p - 1].house().count()), (0, 1));
    assert!(!dir.0.join("own-running").exists() && holds(&dir.0, "/a"));
    // An ordinary one is opened from there, with the profile of before.
    t.key(0, "cmd+n");
    let o = t.grant(0);
    assert!(!t.all[o].is_private() && house.count() == 1 && dir.0.join("own-running").exists());
}

#[test]
fn deleting_the_history_takes_closed_tabs_from_all_ordinary_windows() {
    let ((site, _), dir) = (serve(), Dir::new("forget"));
    let mut t = Bench::new(Options { profile: dir.profile(), ..Options::default() });
    t.open(0, &format!("{site}/stays"));
    t.open(0, &format!("{site}/closed"));
    t.all[0].close_tab(1, Instant::now());
    t.key(0, "cmd+shift+n");
    let p = t.grant(0);
    t.all[p].read_aloud(true);
    t.open(p, "about:settings");
    let button = |b: &Browser| b.reading().and_then(|r| r.find("Button", "Delete all")).map(|(id, _)| id);
    t.until("the button", |all| button(&all[p]).is_some());
    let id = button(&t.all[p]).unwrap();
    assert!(t.all[p].reader_wants(id, Touch::Focus, Instant::now()));
    t.settle();
    t.key(p, "Enter");
    let (key, mods) = parse_key("Enter").unwrap();
    t.all[p].key_up(&key, mods);
    t.until("it is deleted", |all| all[p].window_title().contains("History deleted"));
    t.key(0, "cmd+shift+t");
    assert!(t.all[0].take_wish().is_none() && t.all[0].window_title().contains("no closed tab"));
    assert_eq!((t.all[0].tab_count().0, t.all[0].url()), (1, format!("{site}/stays").as_str()));
}

#[test]
fn deleting_all_data_leaves_the_list_of_open_windows() {
    let ((site, _), dir) = (serve(), Dir::new("delete"));
    let session = dir.0.join("own-session");
    let there = |what: &str| std::fs::read(&session).is_ok_and(|b| b.windows(what.len()).any(|w| w == what.as_bytes()));
    let mut t = Bench::new(Options { profile: dir.profile(), ..Options::default() });
    t.open(0, &format!("{site}/first"));
    t.open_window(Wish::to(&format!("{site}/other")));
    t.settle();
    t.until("both in the list", |_| there("/first") && there("/other"));
    t.all[0].clear_data();
    // The other window has something new just now.
    t.open(1, &format!("{site}/later"));
    t.until("the list as it is now", |_| ["/first", "/other", "/later"].iter().all(|w| there(w)));
    // It is there once more when it is deleted without anything new.
    t.all[0].clear_data();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(1) {
        t.step();
    }
    t.until("the list again", |_| there("/first") && there("/later"));
}

#[test]
fn only_pins_return_on_an_ordinary_start() {
    let ((site, _), dir) = (serve(), Dir::new("pins"));
    let start = || {
        Bench::new(Options {
            profile: dir.profile(),
            ..Options::default()
        })
    };
    let mut t = start();
    for i in 0..5 {
        t.open(0, &format!("{site}/{i}"));
        if i < 2 {
            t.key(0, "cmd+alt+t");
            assert!(t.all[0].choose_menu("Pin Tab", Instant::now()));
        }
    }
    t.all[0].house().quit();
    t.close(0);
    drop(t);
    let mut t = start();
    t.settle();
    let saved = t.all[0].saved();
    assert_eq!(saved.tabs.len(), 2);
    for (i, tab) in saved.tabs.iter().enumerate() {
        assert!(tab.pinned);
        assert_eq!(tab.url, format!("{site}/{i}"));
    }
    t.key(0, "cmd+shift+t");
    t.settle();
    assert_eq!(t.all[0].tab_count(), (5, 4));
    assert_eq!(t.all[0].url(), format!("{site}/4"));
}

#[cfg(target_os = "macos")]
#[test]
fn restored_windows_start_only_the_tabs_that_are_shown() {
    use lean_window::recover::{Saved, SavedTab, SavedWindow, Wake};
    use lean_window::TabState;

    let (url, asked) = serve();
    let window = |count: usize| SavedWindow {
        tabs: (0..count).map(|i| SavedTab {
            url: format!("{url}/{count}/{i}"),
            pinned: i == 0,
            wake: if i == 1 { Wake::Asked } else { Wake::Shown },
            ..SavedTab::default()
        }).collect(),
        active: count - 1,
        place: None,
    };
    let saved = Saved::join(vec![window(5), window(20), window(50)]);
    let mut t = Bench::new(Options {
        saved,
        page_processes: true,
        page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()),
        ..Options::default()
    });
    let house = t.all[0].house();
    while let Some(wish) = house.next_waiting() {
        t.open_window(wish);
    }
    t.settle();
    assert_eq!(t.all.len(), 3);
    for b in &t.all {
        assert_eq!(b.page_processes().0, 3);
        assert!(b.tab_memory().iter().rev().skip(1).all(|tab| tab.state == TabState::Discarded));
    }
    let requests = || asked.lock().unwrap().iter().filter(|s| s.starts_with("/50/") || s.starts_with("/20/") || s.starts_with("/5/")).count();
    assert_eq!(requests(), 3);
    t.all[0].select_tab(1, Instant::now());
    t.step();
    assert_eq!(requests(), 3);
    t.all[0].select_tab(0, Instant::now());
    t.settle();
    assert_eq!(requests(), 4);
    let private = t.open_window(Wish::fresh(true));
    t.all[private].navigate(&url, Instant::now());
    t.settle();
    assert!(t.all.iter().all(|b| b.page_processes().0 == 5));
    t.close(private);
    t.until("private helper reaped", |all| all[0].page_processes().0 == 4);
}
