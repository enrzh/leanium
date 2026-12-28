//! What a page in a process of its own asks of the user or the window: lists,
//! files, dialogs, downloads, find, print.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_shell::session::Found;
use lean_window::input::{parse_key, Key, Mods};
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Chooser, Options};

const SIZE: (u32, u32) = (600, 400);

type Pages = &'static [(&'static str, &'static str)];

/// The path and the body of each request with POST.
type Posted = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

fn answer(mut stream: TcpStream, pages: Pages, posted: &Posted) -> std::io::Result<()> {
    let (mut all, mut buffer) = (Vec::new(), [0u8; 16 << 10]);
    let head = loop {
        if let Some(end) = all.windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
        match stream.read(&mut buffer)? {
            0 => return Ok(()),
            n => all.extend_from_slice(&buffer[..n]),
        }
    };
    let text = String::from_utf8_lossy(&all[..head]).into_owned();
    let length = text.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse::<usize>().ok());
    while all.len() < head + length.unwrap_or(0) {
        match stream.read(&mut buffer)? {
            0 => return Ok(()),
            n => all.extend_from_slice(&buffer[..n]),
        }
    }
    let path = text.split(' ').nth(1).unwrap_or("/").to_owned();
    if text.starts_with("POST") {
        posted.lock().unwrap().push((path.clone(), all[head..].to_vec()));
    }
    let body = pages.iter().find(|p| p.0 == path).map_or("", |p| p.1);
    let more = if path == "/attached" { "content-disposition: attachment; filename=\"a.bin\"\r\n" } else { "" };
    let body = if more.is_empty() { format!("<!doctype html><style>*{{margin:0;border:0}}</style>{body}") } else { body.to_owned() };
    write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\n{more}content-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
}

fn serve(pages: Pages) -> (String, Posted) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    let posted = Posted::default();
    let theirs = posted.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let posted = theirs.clone();
            std::thread::spawn(move || answer(stream, pages, &posted));
        }
    });
    (at, posted)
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
    /// A browser with pages in processes, and a folder of its own that somebody
    /// chooses the files from which are there.
    fn new(name: &str) -> Bench {
        Self::mode(name, true)
    }

    fn mode(name: &str, page_processes: bool) -> Bench {
        let dir = std::env::temp_dir().join(format!("lean_window-page-ui-{name}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("chosen")).unwrap();
        std::fs::create_dir_all(dir.join("saved")).unwrap();
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let from = dir.join("chosen");
        let choose = move |_| {
            let mut all: Vec<PathBuf> = std::fs::read_dir(&from).unwrap().map(|f| f.unwrap().path()).collect();
            all.sort();
            all
        };
        let options = Options {
            page_processes,
            page_processes_given: true,
            page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()),
            downloads: Some(dir.join("saved")),
            chooser: Some(Chooser(Arc::new(choose))),
            ..Options::default()
        };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake, dir }
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Browser) -> bool) {
        let start = Instant::now();
        while !done(&mut self.b) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?} {:?}", self.b.title(), self.b.dialog());
            self.step();
        }
    }

    fn titled(&mut self, title: &str) {
        self.until(title, |b| b.title() == title);
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.step();
        self.until("the page", |b| b.complete() && !b.loading());
    }

    /// Clicks at a point of the page.
    fn click(&mut self, x: f32, y: f32) {
        self.b.pointer_moved(x, y + HEIGHT);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    fn key(&mut self, name: &str) {
        let (k, m) = parse_key(name).unwrap();
        self.b.key(&k, m, Instant::now());
        self.b.key_up(&k, m);
    }

    fn eval(&mut self, js: &str) -> String {
        self.b.eval(js);
        let start = Instant::now();
        loop {
            if let Some(r) = self.b.take_evaluated() {
                return r.unwrap_or_else(|e| panic!("{js}: {e}"));
            }
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {js}");
            self.step();
        }
    }

    /// Waits for a file and returns what is in it.
    fn saved(&mut self, name: &str) -> Vec<u8> {
        let path = self.dir.join("saved").join(name);
        self.until(name, |b| path.is_file() && b.downloads().running() == 0);
        std::fs::read(path).unwrap()
    }

    fn write(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.dir.join("chosen").join(name), bytes).unwrap();
    }
}

const LIST: &str = "<title>-</title>
<select style='display:block;width:200px;height:40px' onchange='document.title = this.value'><option>a<option>b<option>c</select>";

#[test]
fn a_list_is_shown_by_the_browser() {
    let (at, _) = serve(&[("/list", LIST)]);
    let mut t = Bench::new("list");
    t.open(&format!("{at}/list"));
    t.click(20.0, 20.0);
    // The list is there once the page has asked for it; keys before that are
    // for the page.
    for _ in 0..40 {
        t.step();
    }
    t.key("Down");
    t.key("Enter");
    t.titled("b");
}

const FILES: &str = "<title>-</title><form method=post action=/sent enctype=multipart/form-data>
<input type=file name=f multiple style='display:block;width:300px;height:40px' id=f>
<button style='display:block;width:300px;height:40px'>send</button></form>
<script>f.onchange = async () => {
  const texts = await Promise.all([...f.files].map((x) => x.slice(0, 5).text()));
  document.title = [...f.files].map((x, i) => x.name + ' ' + x.size + ' ' + texts[i]).join('; ');
};</script>";

#[test]
fn a_page_reads_and_sends_what_was_chosen() {
    let (at, posted) = serve(&[("/files", FILES), ("/sent", "<title>sent</title>")]);
    let mut t = Bench::new("files");
    // More than is read at once.
    let big: Vec<u8> = (0..3_000_000).map(|i| (i / 7 % 251) as u8 + 1).collect();
    t.write("a.txt", b"hello");
    t.write("b.bin", &big);
    t.open(&format!("{at}/files"));
    t.click(20.0, 20.0);
    t.until("the files", |b| b.title().starts_with("a.txt 5 hello; b.bin 3000000 "));
    let sum = "(async () => { let n = 0; for (const b of new Uint8Array(await f.files[1].arrayBuffer())) n += b; document.title = 'sum ' + n })(); 0";
    t.eval(sum);
    t.titled(&format!("sum {}", big.iter().map(|b| u64::from(*b)).sum::<u64>()));
    t.click(20.0, 60.0);
    t.titled("sent");
    let posted = posted.lock().unwrap();
    let body = &posted.first().expect("a form").1;
    let head = String::from_utf8_lossy(&body[..300]).into_owned();
    assert!(head.contains("filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nhello\r\n--"), "{head}");
    assert!(body.windows(big.len()).any(|w| w == big), "the other one is whole");
}

/// The old way to send files without leaving the page. The browser asks for them bit by bit.
const INTO: &str = "<title>-</title><form method=post action=/sent enctype=multipart/form-data target=n>
<input type=file name=f multiple style='display:block;width:300px;height:40px' id=f>
<button style='display:block;width:300px;height:40px'>send</button></form>
<iframe name=n onload='document.title = n.document.title || `ready`'></iframe>
<script>f.onchange = () => document.title = `${f.files.length} chosen`</script>";

#[test]
fn files_go_into_a_frame() {
    for separate in [false, true] {
        check_frame_post(separate);
    }
}

fn check_frame_post(separate: bool) {
    let (at, posted) = serve(&[("/into", INTO), ("/sent", "<title>sent</title>")]);
    let mut t = Bench::mode("into", separate);
    let big: Vec<u8> = (0..3_000_000).map(|i| (i / 7 % 251) as u8 + 1).collect();
    t.write("a.txt", b"hello");
    t.write("b.bin", &big);
    t.open(&format!("{at}/into"));
    t.click(20.0, 20.0);
    t.titled("2 chosen");
    t.click(20.0, 60.0);
    t.titled("sent");
    let posted = posted.lock().unwrap();
    let body = &posted.first().expect("a form").1;
    assert!(String::from_utf8_lossy(&body[..300]).contains("filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nhello\r\n--"));
    assert!(body.windows(big.len()).any(|w| w == big), "the other one is whole");
    assert!(body.ends_with(b"--\r\n"), "and so is the end");
}

#[test]
fn a_script_alone_gets_no_files() {
    let (at, _) = serve(&[("/files", FILES)]);
    let mut t = Bench::new("alone");
    t.write("a.txt", b"hello");
    t.open(&format!("{at}/files"));
    t.eval("f.click(); 0");
    for _ in 0..40 {
        t.step();
    }
    assert_eq!(t.eval("f.files.length"), "0");
}

const ASKS: &str = "<title>-</title><script>
setTimeout(() => {
  alert('one');
  const two = confirm('two');
  const three = prompt('three', 'old');
  const four = confirm('four');
  document.title = [two, three, four].join();
}, 50);
</script>";

#[test]
fn a_script_waits_for_each_answer() {
    for separate in [false, true] {
        check_answers(separate);
    }
}

fn check_answers(separate: bool) {
    let (at, _) = serve(&[("/asks", ASKS)]);
    let mut t = Bench::mode("asks", separate);
    t.b.navigate(&format!("{at}/asks"), Instant::now());
    let asks = |t: &mut Bench, message: &str| t.until(message, |b| b.dialog().is_some_and(|d| d.1 == message));
    asks(&mut t, "one");
    // Who asks is known to the browser.
    assert_eq!(t.b.dialog().map(|d| format!("http://{}", d.0)), Some(at));
    t.key("Enter");
    asks(&mut t, "two");
    t.key("Enter");
    asks(&mut t, "three");
    t.key("n");
    t.key("Enter");
    asks(&mut t, "four");
    t.key("Escape");
    t.titled("true,n,false");
}

/// The strip has another colour once the button is down. The page itself is white, and
/// so is a row that is missing.
const BEHIND: &str = "<title>-</title><style>#s { position: absolute; left: 0; top: 200px; width: 50px; height: 120px; background: #123456 } button { display: block; width: 200px; height: 100px }</style>
<button onmousedown='s.style.background = `#654321`' onclick='alert(`pressed`)'>x</button><div id=s></div>
<script>setTimeout(() => alert('early'), 300)</script>";

#[test]
fn the_page_is_seen_behind_a_dialog() {
    let (at, _) = serve(&[("/behind", BEHIND)]);
    let mut t = Bench::new("behind");
    t.b.navigate(&format!("{at}/behind"), Instant::now());
    // In the strip, beside the dialog.
    let color = |t: &Bench| t.pixels[(290 + HEIGHT as usize) * SIZE.0 as usize + 5] & 0xff_ffff;
    // The window may be darker behind the dialog, but the channels keep their order.
    let ordered = |c: u32, up: bool| {
        let (r, g, b) = (c >> 16, c >> 8 & 0xff, c & 0xff);
        if up { r < g && g < b } else { r > g && g > b }
    };
    let shows = |t: &mut Bench, message: &str, up: bool| {
        t.until(message, |b| b.dialog().is_some_and(|d| d.1 == message));
        let start = Instant::now();
        while t.b.loading() || !ordered(color(t), up) {
            assert!(start.elapsed() < Duration::from_secs(20), "{message}: {:06x}", color(t));
            t.step();
        }
        assert!(t.b.dialog().is_some());
    };
    shows(&mut t, "early", true);
    t.key("Enter");
    t.until("no dialog", |b| b.dialog().is_none());
    t.click(20.0, 20.0);
    shows(&mut t, "pressed", false);
}

/// Every row has another size after each step, and the script is long enough for the
/// browser to ask for rows of the layout before meanwhile.
const GROWS: &str = "<title>grows</title><div id=g style='height:9000px;width:700px;background:#123456'></div><script>
let n = 0;
const step = () => {
  const end = performance.now() + 15;
  while (performance.now() < end);
  g.style.width = 700 + n % 7 * 40 + 'px';
  g.style.height = 9000 - n % 5 * 100 + 'px';
  if (++n < 60) setTimeout(step, 5); else document.title = 'grown';
};
setTimeout(step, 50);</script>";

#[test]
fn a_page_that_changes_its_size_meanwhile_is_kept() {
    let (at, _) = serve(&[("/grows", GROWS)]);
    let mut t = Bench::new("grows");
    t.b.navigate(&format!("{at}/grows"), Instant::now());
    let (start, mut turn) = (Instant::now(), 0);
    while t.b.title() != "grown" {
        assert!(start.elapsed() < Duration::from_secs(30), "the page is given up: {:?}", t.b.title());
        turn += 1;
        // New rows are wanted all the time, and the window changes its size, too.
        t.b.scroll_to((turn * 97 % 8000) as f32, Instant::now());
        if turn % 10 == 0 {
            let size = (SIZE.0 + turn / 10 % 3 * 50, SIZE.1);
            t.b.resize(size, 1.0, Instant::now());
            t.pixels.resize((size.0 * size.1) as usize, 0);
        }
        t.step();
    }
    assert_eq!(t.eval("n"), "60");
    t.b.scroll_to(0.0, Instant::now());
    t.until("all rows", |b| b.complete());
}

const AROUND: &str = "<title>-</title><script>onmessage = (e) => { document.title = e.data };</script>
<iframe src=/inner style='display:block;width:300px;height:200px'></iframe>";
const INNER: &str = "<a href=/data download='mine.txt' style='display:block;width:200px;height:40px'>x</a>
<script>setTimeout(() => parent.postMessage('said ' + confirm('in a frame'), '*'), 50)</script>";

#[test]
fn a_frame_asks_and_saves_as_itself() {
    let (at, _) = serve(&[("/around", AROUND), ("/inner", INNER), ("/data", "the data")]);
    let mut t = Bench::new("frame");
    t.b.navigate(&format!("{at}/around"), Instant::now());
    t.until("the dialog", |b| b.dialog().is_some_and(|d| d.1 == "in a frame"));
    assert_eq!(t.b.dialog().map(|d| format!("http://{}", d.0)), Some(at));
    t.key("Enter");
    t.titled("said true");
    t.click(20.0, 20.0);
    assert!(t.saved("mine.txt").ends_with(b"the data"));
}

const LOOPS: &str = "<title>-</title><script>
setTimeout(() => { for (let i = 0; i < 100; i++) alert('again'); document.title = 'out'; }, 50);
</script>";

#[test]
fn the_user_can_have_no_more_dialogs() {
    let (at, _) = serve(&[("/loops", LOOPS)]);
    let mut t = Bench::new("loops");
    t.b.navigate(&format!("{at}/loops"), Instant::now());
    t.until("the dialog", |b| b.dialog().is_some());
    assert!(t.b.answer_dialog(false, true));
    t.titled("out");
    assert!(t.b.dialog().is_none());
}

const MINDS: &str = "<title>minds</title><p style='height:100px'>x</p><script>
onbeforeunload = (e) => { alert('not now'); e.preventDefault(); };</script>";

#[test]
fn a_page_that_was_used_is_asked_before_it_is_left() {
    let (at, _) = serve(&[("/minds", MINDS), ("/next", "<title>next</title>")]);
    let mut t = Bench::new("minds");
    // One that nobody has used is not.
    t.open(&format!("{at}/minds"));
    for _ in 0..40 {
        t.step();
    }
    assert!(!t.b.minds_quitting());
    t.b.navigate(&format!("{at}/next"), Instant::now());
    t.titled("next");
    assert!(!t.b.minds_quitting());
    t.open(&format!("{at}/minds"));
    t.click(20.0, 20.0);
    t.until("a page that minds", |b| b.minds_quitting());
    t.b.navigate(&format!("{at}/next"), Instant::now());
    t.until("the question", |b| b.dialog().is_some_and(|d| d.1.starts_with("Leave this page?")));
    t.key("Escape");
    for _ in 0..40 {
        t.step();
    }
    assert_eq!(t.b.title(), "minds");
    t.b.navigate(&format!("{at}/next"), Instant::now());
    t.until("the question again", |b| b.dialog().is_some());
    t.key("Enter");
    t.titled("next");
}

const LINKS: &str = "<title>links</title><style>a{display:block;width:200px;height:40px}</style>
<a href=/data download='mine.txt'>x</a><a id=b download='made.txt'>x</a><a href=/attached>x</a>
<script>
const big = new Uint8Array(1000000).fill(97);
b.href = URL.createObjectURL(new Blob([big], { type: 'text/plain' }));
</script>";

#[test]
fn links_save_files() {
    let (at, _) = serve(&[("/links", LINKS), ("/data", "the data"), ("/attached", "attached")]);
    let mut t = Bench::new("links");
    t.open(&format!("{at}/links"));
    t.click(20.0, 20.0);
    assert!(t.saved("mine.txt").ends_with(b"the data"));
    // What comes within 50 ms counts as the same press, which saves one file.
    std::thread::sleep(Duration::from_millis(80));
    t.click(20.0, 60.0);
    let made = t.saved("made.txt");
    assert!(made.len() == 1_000_000 && made.iter().all(|b| *b == b'a'));
    std::thread::sleep(Duration::from_millis(80));
    t.click(20.0, 100.0);
    assert_eq!(t.saved("a.bin"), b"attached");
    assert_eq!(t.b.title(), "links", "the page stays");
}

/// A script uses one link for two files: each click counts for what the link said then.
#[test]
fn one_link_saves_what_it_said_at_the_click() {
    const AGAIN: &str = "<title>again</title><div id=go style='width:200px;height:40px'>go</div><a id=k></a><script>
        go.onclick = () => {
            k.href = URL.createObjectURL(new Blob(['one'])); k.download = '1.txt'; k.click(); URL.revokeObjectURL(k.href);
            k.href = '/data'; k.download = '2.txt'; k.click();
            k.removeAttribute('href');
        };</script>";
    let (at, _) = serve(&[("/again", AGAIN), ("/data", "the data")]);
    let mut t = Bench::new("again");
    t.open(&format!("{at}/again"));
    t.click(20.0, 20.0);
    assert_eq!(t.saved("1.txt"), b"one");
    // There was one press, so the other one waits for the user.
    t.until("the second", |b| b.downloads().rows().len() == 2);
    t.b.downloads().act(0, lean_window::downloads::Act::Save);
    assert!(t.saved("2.txt").ends_with(b"the data"));
}

#[test]
fn what_a_script_saves_waits_for_the_user() {
    let (at, _) = serve(&[("/links", LINKS)]);
    let mut t = Bench::new("unasked");
    t.open(&format!("{at}/links"));
    t.eval("b.click(); 0");
    t.until("the entry", |b| !b.downloads().is_empty());
    for _ in 0..40 {
        t.step();
    }
    assert!(!t.dir.join("saved/made.txt").exists());
    t.b.downloads().act(0, lean_window::downloads::Act::Save);
    assert_eq!(t.saved("made.txt").len(), 1_000_000);
}

const LARGE: &str = "<title>large</title><style>a{display:block;width:200px;height:40px}</style>
<a id=a download='long.txt'>x</a><a id=b download='huge.bin'>x</a>
<script>
a.href = 'data:text/plain,' + 'a'.repeat(3000000);
b.href = URL.createObjectURL(new Blob(Array(130).fill(new Uint8Array(1 << 20))));
</script>";

#[test]
fn what_is_too_large_is_on_the_list() {
    let (at, _) = serve(&[("/large", LARGE)]);
    let mut t = Bench::new("large");
    t.open(&format!("{at}/large"));
    t.click(20.0, 20.0);
    assert_eq!(t.saved("long.txt").len(), 3_000_000);
    t.click(20.0, 60.0);
    t.until("the entry", |b| b.downloads().rows().iter().any(|r| r.name == "huge.bin" && r.state.contains("128 MB")));
    assert!(!t.dir.join("saved/huge.bin").exists());
    // More of the same do not fill the list.
    t.eval("for (let i = 0; i < 20; i++) b.click(); 0");
    for _ in 0..40 {
        t.step();
    }
    assert!(t.b.downloads().rows().iter().filter(|r| r.name == "huge.bin").count() <= 5);
}

/// A box that scrolls, with a bar that the window draws, and a player.
const INSIDE: &str = "<title>inside</title><body style='background:#fff' onmousedown='n++'><script>n=0</script>
<div id=b style='position:absolute;left:0;top:0;width:200px;height:200px;overflow:auto'><div style='height:1000px'></div></div>
<video id=v controls src=/red.mp4 style='position:absolute;left:300px;top:0;width:250px;height:150px'></video>";

#[test]
fn boxes_have_scrollbars_and_players_controls() {
    let (at, _) = serve(&[("/inside", INSIDE)]);
    let mut t = Bench::new("inside");
    t.open(&format!("{at}/inside"));
    let color = |t: &Bench, x: usize, y: usize| t.pixels[(y + HEIGHT as usize) * SIZE.0 as usize + x] & 0xff_ffff;
    let wait = |t: &mut Bench, what: &str, done: &dyn Fn(&Bench) -> bool| {
        let start = Instant::now();
        while !done(t) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}");
            t.step();
        }
    };
    // The bar of the player is dark, right of the button and left of the line.
    wait(&mut t, "the controls", &|t| (0x20..0x60).contains(&(color(t, 340, 118) & 0xff)));
    t.b.pointer_moved(100.0, HEIGHT + 100.0);
    for _ in 0..40 {
        t.step();
    }
    let there = |t: &Bench| color(t, 195, 20) != 0xffffff;
    assert!(!there(&t));
    t.b.scroll_pixels(0.0, 5.0, Instant::now());
    wait(&mut t, "the scrollbar", &there);
    assert_eq!(t.eval("b.scrollTop"), "5");
    wait(&mut t, "fading", &|t| !there(t));
    t.b.scroll_pixels(0.0, -5.0, Instant::now());
    wait(&mut t, "the scrollbar again", &there);
    t.b.pointer_moved(195.0, HEIGHT + 10.0);
    t.b.pointer_pressed(Mods::default(), Instant::now());
    t.b.pointer_moved(195.0, HEIGHT + 190.0);
    t.b.pointer_released(false, Instant::now());
    let start = Instant::now();
    while t.eval("b.scrollTop") != "800" {
        assert!(start.elapsed() < Duration::from_secs(20), "the thumb is not dragged");
    }
    assert_eq!(t.eval("n"), "0", "script does not see it");
}

const NEEDLES: &str = "<title>needles</title><style>p { font: 20px/30px sans-serif; margin-bottom: 700px }</style>
<p>One needle</p><p>nee<b>dle</b> two</p>";

#[test]
fn the_user_finds_text() {
    let (at, _) = serve(&[("/needles", NEEDLES)]);
    let mut t = Bench::new("find");
    t.open(&format!("{at}/needles"));
    let finds = |t: &mut Bench, count, at| {
        t.until("matches", |b| b.found() == Some(Found { count, more: false, at }));
    };
    t.key("cmd+f");
    for c in "needle".chars() {
        t.b.key(&Key::Text(c.to_string()), Mods::default(), Instant::now());
    }
    finds(&mut t, 2, None);
    t.key("Enter");
    finds(&mut t, 2, Some(0));
    t.key("Enter");
    finds(&mut t, 2, Some(1));
    t.until("the second one", |b| b.scroll().0.1 > 300.0);
    t.key("Escape");
    assert_eq!(t.b.found(), None);
}

/// With a script, or nothing could be asked of the page afterwards.
const PRINTED: &str = "<title>needles</title><style>p { font: 20px/30px sans-serif; margin-bottom: 700px }</style>
<p>One needle</p><p>nee<b>dle</b> two</p><script>0</script>";

#[test]
fn the_user_saves_a_page_as_pdf() {
    let (at, _) = serve(&[("/needles", PRINTED)]);
    let mut t = Bench::new("print");
    t.open(&format!("{at}/needles"));
    t.key("cmd+p");
    assert!(t.saved("needles.pdf").starts_with(b"%PDF-"));
    // The page is as it was, and is still there.
    assert_eq!(t.eval("document.title"), "needles");
}

const STAYS: &str = "<title>-</title><style>body { height: 3000px } button { display: block }</style>
<button style='position:fixed;left:0;top:0;width:600px;height:40px;background:#ff0000' onclick='document.title = `fixed ` + scrollY'></button>
<div style='height:100px'></div>
<div style='height:1000px;width:100px'><button style='position:sticky;top:50px;width:100px;height:30px;background:#0000ff' onclick='document.title = `sticky`'></button></div>
<div style='position:absolute;left:300px;top:100px;width:100px;height:1000px'>
<button style='position:sticky;top:50px;width:100px;height:30px;background:#00ff00'></button>
<div style='position:absolute;left:0;top:0;width:10px;height:1000px;background:#ffff00;z-index:1'></div></div>";

impl Bench {
    /// Waits for a color at a point of the page.
    fn colored(&mut self, (x, y): (usize, usize), color: u32) {
        let at = (y + HEIGHT as usize) * SIZE.0 as usize + x;
        let start = Instant::now();
        while self.pixels[at] & 0xff_ffff != color {
            assert!(start.elapsed() < Duration::from_secs(20), "{color:06x} at {x},{y}: {:06x}", self.pixels[at] & 0xff_ffff);
            self.step();
        }
    }
}

#[test]
fn what_is_fixed_or_sticks_stays_and_can_be_clicked() {
    let (at, _) = serve(&[("/stays", STAYS)]);
    let mut t = Bench::new("stays");
    t.open(&format!("{at}/stays"));
    t.colored((20, 20), 0xff_0000);
    t.colored((20, 110), 0x00_00ff);
    t.colored((350, 110), 0x00_ff00);
    t.b.scroll_to(400.0, Instant::now());
    t.colored((20, 20), 0xff_0000);
    t.colored((20, 60), 0x00_00ff);
    // Something is painted over this one, so it is painted with the page.
    t.colored((350, 60), 0x00_ff00);
    t.colored((303, 60), 0xff_ff00);
    t.colored((350, 110), 0xff_ffff);
    // Not where the yellow strip lies over it.
    t.click(100.0, 20.0);
    t.titled("fixed 400");
    t.click(20.0, 60.0);
    t.titled("sticky");
    // Behind its box it goes on with the page.
    t.b.scroll_to(1600.0, Instant::now());
    t.colored((20, 20), 0xff_0000);
    t.colored((20, 60), 0xff_ffff);
}

const DIALOG: &str = "<title>-</title><style>body { height: 3000px; background: #00ff00 } button { display: block; width: 100px; height: 50px; background: #0000ff }</style>
<div id=d style='display:none;position:fixed;inset:0;background:#ff0000'><button onclick='d.style.display = `none`; document.title = `closed`'></button></div>";

#[test]
fn a_fixed_box_comes_and_goes() {
    let (at, _) = serve(&[("/dialog", DIALOG)]);
    let mut t = Bench::new("dialog");
    t.open(&format!("{at}/dialog"));
    t.b.scroll_to(700.0, Instant::now());
    t.colored((300, 200), 0x00_ff00);
    t.eval("d.style.display = 'block'; 0");
    t.colored((300, 200), 0xff_0000);
    t.colored((20, 20), 0x00_00ff);
    // The same after the tab was away.
    t.b.open_tab(&format!("{at}/dialog"), false, Instant::now());
    t.colored((300, 200), 0x00_ff00);
    t.b.select_tab(0, Instant::now());
    t.pixels.fill(0);
    t.colored((300, 200), 0xff_0000);
    t.click(20.0, 20.0);
    t.titled("closed");
    t.colored((300, 200), 0x00_ff00);
}

const BOXES: &str = "<title>-</title><style>.b { width: 200px; height: 100px; overflow: auto } .b div { height: 100px }</style>
<div class=b id=b onscroll='document.title = `top ` + b.scrollTop'><div style='background:#ff0000'></div><div style='background:#0000ff'></div></div>
<div class=b id=f style='position:fixed;left:300px;top:0'><div style='background:#ff0000'></div><div style='background:#0000ff'></div></div>
<div style='height:3000px'></div>";

#[test]
fn boxes_scroll_on_the_page_and_in_the_window() {
    let (at, _) = serve(&[("/boxes", BOXES)]);
    let mut t = Bench::new("boxes");
    t.open(&format!("{at}/boxes"));
    t.colored((20, 50), 0xff_0000);
    t.colored((320, 50), 0xff_0000);
    t.eval("b.scrollTop = 100; f.scrollTop = 100; 0");
    t.titled("top 100");
    t.colored((20, 50), 0x00_00ff);
    t.colored((320, 50), 0x00_00ff);
}
