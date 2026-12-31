//! `localStorage` and `sessionStorage`: who shares them, who hears of changes,
//! and what is on the disk.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::{AddressSpace, ClearWhat, Client, ClientConfig, Profile};
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions, Update};
use lean_shell::{clear_data, open_profile, TabStorage};

const PAGE: &str = "<!doctype html><script>const heard = [];
    onstorage = e => heard.push([e.key, e.oldValue, e.newValue, e.url.split('/').pop(), e.storageArea === localStorage].join(' '))</script>";
/// Shows what a frame of another site says.
const OUTER: &str = "<!doctype html><script>onmessage = e => { document.title = e.data }</script>
    <iframe src=http://a.test/inner></iframe>";
const INNER: &str = "<!doctype html><script>localStorage.n = +(localStorage.n ?? 0) + 1; parent.postMessage(localStorage.n, '*')</script>";

fn serve() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let lines = BufReader::new(&stream).lines().map_while(Result::ok);
            let path = lines.take_while(|l| !l.is_empty()).next().unwrap_or_default();
            let body = [("/outer", OUTER), ("/inner", INNER)].iter().find(|r| path.contains(r.0)).map_or(PAGE, |r| r.1);
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close";
            let _ = write!(stream, "{head}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        }
    });
    addr
}

fn client(server: SocketAddr, profile: Profile) -> Arc<Client> {
    Arc::new(Client::new(ClientConfig {
        test_address_spaces: vec![(server, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |_, _| Some(vec![server]))),
        profile: Some(profile),
        ..ClientConfig::default()
    }))
}

struct Tab<'a>(PageSession<'a>);

/// Opens a page and closes it after `f`.
fn on<R>(client: &Arc<Client>, url: &str, tab: &TabStorage, f: impl FnOnce(&mut Tab) -> R) -> R {
    let mut options = SessionOptions::default();
    options.load.tab = tab.clone();
    let mut arrived = Arrived::fetch(client, &Navigation::to(url), options).unwrap();
    let mut tab = Tab(PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap());
    tab.wait("document.readyState", "complete");
    f(&mut tab)
}

/// The answer of a page of its own.
fn ask(client: &Arc<Client>, url: &str, tab: &TabStorage, js: &str) -> String {
    on(client, url, tab, |t| t.eval(js))
}

impl Tab<'_> {
    fn eval(&mut self, js: &str) -> String {
        self.0.command(Command::Eval(js.into()), Instant::now());
        self.turn();
        let answer = self.0.take_updates().into_iter().rev().find_map(|u| match u {
            Update::Evaluated(r) => Some(r.unwrap_or_else(|e| panic!("{js}: {e}"))),
            _ => None,
        });
        answer.unwrap()
    }

    fn turn(&mut self) {
        self.0.run(Instant::now());
        self.0.refresh();
    }

    fn wait(&mut self, js: &str, want: &str) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let got = self.eval(js);
            if got == want {
                return;
            }
            assert!(Instant::now() < end, "{js}: {got}, not {want}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `exec` in another test would hold the lock of the profile for a moment.
static ONE: Mutex<()> = Mutex::new(());

#[test]
fn storage_across_ports_and_tabs() {
    let c = client(serve(), Profile::ephemeral());
    let (a, b) = ("http://a.test:8080/", "http://a.test:8081/");
    let tab = TabStorage::default();
    let read = "sessionStorage.s + ' ' + localStorage.l";
    assert_eq!(ask(&c, a, &tab, "sessionStorage.s = 'sa'; localStorage.l = 'la'"), "la");
    on(&c, b, &tab, |page| {
        assert_eq!(page.eval(read), "undefined undefined");
        page.eval("sessionStorage.s = 'sb'; localStorage.l = 'lb'");
        assert_eq!(page.eval(read), "sb lb");
    });
    assert_eq!(ask(&c, a, &tab, read), "sa la");
    let fresh = TabStorage::default();
    assert_eq!(ask(&c, a, &fresh, read), "undefined la");
    assert_eq!(ask(&c, b, &fresh, read), "undefined lb");
}

#[test]
fn tabs_share_what_is_local_and_hear_of_changes() {
    let server = serve();
    let c = client(server, Profile::ephemeral());
    let (first, second) = (TabStorage::default(), TabStorage::default());
    on(&c, "http://a.test/one", &first, |a| {
        on(&c, "http://a.test/two", &second, |b| on(&c, "http://b.test/", &second, |other| hear(a, b, other)))
    });
    // The next page of the tab, but not of another one.
    assert_eq!(ask(&c, "http://a.test/three", &first, "sessionStorage.s"), "mine");
    assert_eq!(ask(&c, "http://a.test/three", &second, "sessionStorage.length"), "0");
}

fn hear(a: &mut Tab, b: &mut Tab, other: &mut Tab) {
    a.eval("localStorage.x = '1'; localStorage.setItem('x', 'zwei \\ud800'); sessionStorage.s = 'mine'; 0");
    b.wait("heard.length", "2");
    assert_eq!(b.eval("heard[0]"), "x  1 one true");
    assert_eq!(b.eval("localStorage.x === 'zwei \\ud800' && localStorage.length === 1"), "true");
    assert_eq!(a.eval("heard.length"), "0", "who changes it does not hear of it");
    assert_eq!(b.eval("sessionStorage.s"), "undefined");
    assert_eq!(b.eval("localStorage.removeItem('x'); localStorage.y = 'a\\nb'; localStorage.length"), "1");
    a.wait("heard.length", "2");
    assert_eq!(a.eval("localStorage.x + localStorage.y"), "undefineda\nb");
    b.eval("localStorage.clear(), 0");
    a.wait("heard.length", "3");
    assert_eq!(a.eval("heard[2] + localStorage.length"), "   two true0");
    assert_eq!(other.eval("localStorage.length + heard.length"), "0");
}

/// Halves of characters are texts like others.
#[test]
fn halves_of_characters_are_kept() {
    let c = client(serve(), Profile::ephemeral());
    let tab = TabStorage::default();
    let all = "['\\ud800', '\\udc00x', 'a\\ud83d\\ude00\\ud83d', '\\n\\0\\u2028\"\\\\']";
    ask(&c, "http://a.test/", &tab, &format!("for (const a of [localStorage, sessionStorage]) for (const t of {all}) a[t + 1] = t; 0"));
    let same = format!("[localStorage, sessionStorage].every((a) => a.length === 4 && {all}.every((t) => a[t + 1] === t))");
    assert_eq!(ask(&c, "http://a.test/", &tab, &same), "true");
}

#[test]
fn one_that_sleeps_through_many_changes_reads_them_later() {
    let c = client(serve(), Profile::ephemeral());
    let tab = TabStorage::default();
    on(&c, "http://a.test/", &tab, |a| {
        on(&c, "http://a.test/", &tab, |b| {
            assert_eq!(b.eval("localStorage.length"), "0");
            a.eval("for (let i = 0; i < 2000; i++) localStorage.n = i; 0");
            b.wait("localStorage.n", "1999");
            assert_eq!(b.eval("heard.length < 600"), "true");
        });
    });
}

#[test]
fn what_is_local_lasts_unless_the_window_is_private() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let server = serve();
    let dir = Dir(std::env::temp_dir().join(format!("lean_shell-storage-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    let start = || client(server, open_profile(&dir.0, Some([7; 32])).unwrap());
    let tab = TabStorage::default();
    let c = start();
    assert_eq!(ask(&c, "http://a.test/", &tab, "localStorage.getItem('a')"), "null");
    assert!(!dir.0.join("databases").exists(), "nothing is made for a look");
    ask(&c, "http://a.test/", &tab, "localStorage.secret = 'very private'; sessionStorage.a = 1");
    on(&c, "http://b.test/outer", &tab, |t| t.wait("document.title", "1"));
    drop(c);
    let c = start();
    assert_eq!(ask(&c, "http://a.test/", &tab, "localStorage.secret + localStorage.n"), "very privateundefined");
    on(&c, "http://b.test/outer", &tab, |t| t.wait("document.title", "2"));
    on(&c, "http://c.test/outer", &tab, |t| t.wait("document.title", "1"));
    let mut files = vec![dir.0.clone()];
    while let Some(path) = files.pop() {
        match std::fs::read_dir(&path) {
            Ok(entries) => files.extend(entries.flatten().map(|e| e.path())),
            Err(_) => assert!(!std::fs::read(&path).unwrap().windows(12).any(|w| w == b"very private"), "{path:?}"),
        }
    }
    on(&c, "http://a.test/", &tab, |still| {
        clear_data(&c, ClearWhat::All, None).unwrap();
        still.eval("localStorage.late = 1");
        assert_eq!(ask(&c, "http://a.test/", &tab, "localStorage.length"), "0");
    });
    drop(c);

    let private = || client(server, Profile::ephemeral());
    let c = private();
    ask(&c, "http://a.test/", &tab, "localStorage.a = 1");
    assert_eq!(ask(&c, "http://a.test/", &tab, "localStorage.a"), "1");
    assert_eq!(ask(&private(), "http://a.test/", &tab, "localStorage.length"), "0");
}
