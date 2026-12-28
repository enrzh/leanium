//! Frames of another site than the page, which have a process of their own
//! (`--page-processes`). The page is at `127.0.0.1`, the frames at `localhost`.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_window::input::{parse_key, Key, Mods};
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Chooser, Options, TabState};

const SIZE: (u32, u32) = (600, 400);

/// Cookies that the server was sent, by path.
type Sent = Arc<Mutex<Vec<(String, String)>>>;

/// Path, more headers and body. `NEAR`, `FAR` and `THIRD` are the server by its
/// names, each a site.
type Pages = &'static [(&'static str, &'static str, &'static str)];

fn serve(pages: Pages, sent: Sent) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (near, far) = (format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}"));
    let at = near.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (near, far, sent) = (near.clone(), far.clone(), sent.clone());
            // A connection may be made ahead of time and say nothing.
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let first = lines.next().unwrap_or_default();
                let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
                let head: Vec<String> = lines.take_while(|l| !l.is_empty()).collect();
                let cookie = head.iter().find_map(|l| l.split_once(": ").filter(|h| h.0.eq_ignore_ascii_case("cookie")));
                sent.lock().unwrap().push((path.clone(), cookie.map_or(String::new(), |c| c.1.to_owned())));
                let (status, more, body) = pages.iter().find(|p| p.0 == path).map_or(("404 X", "", ""), |p| ("200 OK", p.1, p.2));
                let body = body.replace("NEAR", &near).replace("FAR", &far).replace("THIRD", &format!("http://third.localhost:{port}"));
                let body = format!("<!doctype html><style>*{{margin:0;border:0}} iframe{{display:block}}</style>{body}");
                let head = format!("HTTP/1.1 {status}\r\nconnection: close\r\ncontent-type: text/html; charset=utf-8\r\n{more}");
                let _ = write!(stream, "{head}content-length: {}\r\n\r\n{body}", body.len());
            });
        }
    });
    at
}

/// One at a time: a test ends the process that was started last.
static ALONE: Mutex<()> = Mutex::new(());

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
    sent: Sent,
    /// After the browser.
    _alone: MutexGuard<'static, ()>,
}

impl Bench {
    /// Opens the first page.
    fn open(pages: Pages) -> Bench {
        Bench::with(pages, Options::default())
    }

    fn with(pages: Pages, options: Options) -> Bench {
        Self::mode(pages, options, true)
    }

    fn mode(pages: Pages, options: Options, page_processes: bool) -> Bench {
        let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let sent = Sent::default();
        let at = serve(pages, sent.clone());
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let options = Options { page_processes, page_processes_given: true, page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()), ..options };
        let mut t = Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake, sent, _alone: alone };
        t.b.navigate(&format!("{at}{}", pages[0].0), Instant::now());
        t.step();
        // With its frames: what is for one that has no document yet is lost, as in one
        // process.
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

    #[track_caller]
    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Bench) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}", self.b.title());
            self.step();
        }
    }

    /// So that what is on its way arrives.
    fn steps(&mut self) {
        for _ in 0..40 {
            self.step();
        }
    }

    #[track_caller]
    fn titled(&mut self, title: &str) {
        self.until(title, |t| t.b.title() == title);
    }

    /// Waits for a color, without what is above, at a point of the page.
    fn colored(&mut self, (x, y): (u32, u32), color: u32) {
        let at = ((y + HEIGHT as u32) * SIZE.0 + x) as usize;
        self.until(&format!("{color:06x} at {x},{y}"), |t| t.pixels[at] & 0xff_ffff == color);
    }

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

    /// Has the page run something.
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
}

const PAINTED: Pages = &[
    ("/", "", "<body style='background:#00f'><div style='height:50px'></div>
        <iframe src='FAR/red' width=300 height=200 style='margin-left:20px'></iframe>
        <div style='position:absolute;left:100px;top:100px;width:50px;height:50px;background:#0f0'></div><script>0</script>"),
    ("/red", "", "<body style='background:#f00'>"),
];

#[test]
fn a_far_frame_is_seen_below_what_covers_it() {
    let mut t = Bench::open(PAINTED);
    t.colored((40, 60), 0xff_0000);
    t.colored((10, 60), 0x00_00ff);
    t.colored((325, 60), 0x00_00ff);
    t.colored((120, 120), 0x00_ff00);
    // It moves with the page around it.
    t.eval("document.querySelector('div').style.height = '0'; 0");
    t.colored((40, 10), 0xff_0000);
    t.colored((40, 210), 0x00_00ff);
}

/// The picture of the frame is packed after a second, and what paints lets go after three.
#[test]
fn a_far_frame_at_rest_is_there_for_the_next_row() {
    let mut t = Bench::open(PAINTED);
    t.colored((120, 120), 0x00_ff00);
    let end = Instant::now() + Duration::from_millis(3500);
    while Instant::now() < end {
        t.step();
    }
    // Only the page paints again, and the browser needs all of the frame.
    t.eval("document.querySelectorAll('div')[1].style.left = '200px'; 0");
    t.colored((120, 120), 0xff_0000);
    t.colored((220, 120), 0x00_ff00);
    t.colored((310, 190), 0xff_0000);
}

const MOVED: Pages = &[
    ("/", "", "<title>-</title><body style='background:#00f'>
        <iframe src='FAR/red' width=200 height=100 style='position:absolute;left:50%;top:150px;transform:translate(-50%,-50%)'></iframe>
        <script>onmessage = (e) => document.title = e.data</script>"),
    ("/red", "", "<body style='background:#f00'><script>onmousedown = (e) => parent.postMessage(`press ${e.clientX},${e.clientY}`, '*')</script>"),
];

#[test]
fn a_far_frame_is_where_a_transform_moves_it() {
    let mut t = Bench::open(MOVED);
    let (left, top) = (SIZE.0 / 2 - 100, 100);
    t.colored((left + 5, top + 5), 0xff_0000);
    t.colored((left + 195, top + 95), 0xff_0000);
    t.colored((left - 5, top + 5), 0x00_00ff);
    t.colored((left + 205, top + 95), 0x00_00ff);
    t.click(left as f32 + 30.0, top as f32 + 20.0);
    t.titled("press 30,20");
}

/// Half as large, a quarter to the right, and in a frame of the site of the page that is twice
/// as large.
const TURNED: Pages = &[
    ("/", "", "<title>-</title><body style='background:#00f'>
        <iframe src='FAR/halves' width=200 height=100 style='position:absolute;left:0;top:0;transform-origin:0 0;transform:scale(.5)'></iframe>
        <iframe src='FAR/halves' width=200 height=100 style='position:absolute;left:300px;top:0;transform-origin:0 0;transform:rotate(90deg)'></iframe>
        <iframe src='/near' width=100 height=50 style='position:absolute;left:350px;top:0;transform-origin:0 0;transform:scale(2)'></iframe>
        <script>onmessage = (e) => document.title = e.data</script>"),
    ("/near", "", "<iframe src='FAR/halves' width=200 height=100></iframe>"),
    // The left half is red, the right one green.
    ("/halves", "", "<body style='background:#f00'><div style='position:absolute;left:100px;top:0;width:100px;height:100px;background:#0f0'></div>
        <script>onmousedown = (e) => top.postMessage(`press ${Math.round(e.clientX)},${Math.round(e.clientY)}`, '*')</script>"),
];

#[test]
fn a_far_frame_is_scaled_and_turned() {
    let mut t = Bench::open(TURNED);
    // 100 by 50.
    t.colored((25, 25), 0xff_0000);
    t.colored((75, 25), 0x00_ff00);
    t.colored((25, 60), 0x00_00ff);
    t.click(30.0, 20.0);
    t.titled("press 60,40");
    // From 200 to 300, and 200 down.
    t.colored((250, 50), 0xff_0000);
    t.colored((250, 150), 0x00_ff00);
    t.colored((190, 50), 0x00_00ff);
    t.click(280.0, 60.0);
    t.titled("press 60,20");
    // The upper left quarter of it, as large as the whole.
    t.colored((500, 80), 0xff_0000);
    t.colored((540, 110), 0x00_00ff);
    t.click(370.0, 40.0);
    t.titled("press 10,20");
    // It goes on moving.
    t.eval("document.querySelector('iframe').style.transform = 'none'; 0");
    t.colored((90, 90), 0xff_0000);
}

const INPUT: Pages = &[
    ("/", "", "<title>-</title><div style='height:50px'></div><iframe id=f src='FAR/field' width=300 height=200></iframe>
        <script>onkeydown = () => document.title = 'heard'; onmessage = (e) => document.title = e.data</script>"),
    ("/field", "", "<input id=i style='position:absolute;left:10px;top:10px;width:200px;height:30px'><div style='height:2000px'></div><script>
        i.oninput = () => parent.postMessage('typed ' + i.value, '*');
        onclick = (e) => parent.postMessage(`click ${e.clientX},${e.clientY}`, '*');
        onscroll = () => parent.postMessage(scrollY > 0 ? 'scrolled' : 'top', '*')</script>"),
];

#[test]
fn input_goes_to_the_frame_that_it_is_for() {
    let mut t = Bench::open(INPUT);
    t.colored((250, 150), 0xff_ffff);
    t.click(20.0, 70.0);
    t.titled("click 20,20");
    t.key("a");
    t.titled("typed a");
    t.key("b");
    // The page has not heard any of that.
    t.titled("typed ab");
    t.b.pointer_moved(100.0, 150.0 + HEIGHT);
    for _ in 0..20 {
        t.step();
    }
    t.b.scroll_pixels(0.0, 100.0, Instant::now());
    t.titled("scrolled");
    // A press beside the frame takes the keyboard away from it.
    t.click(500.0, 300.0);
    t.key("c");
    t.titled("heard");
}

/// What is under the pointer keeps the page busy, so the press gets nowhere for a while.
const HASTY: Pages = &[
    ("/", "", "<title>-</title><input id=p style='width:200px;height:30px'><button id=b style='position:absolute;left:300px;top:0;width:50px;height:30px'></button>
        <iframe id=f src='FAR/field' width=300 height=200 style='position:absolute;left:0;top:50px'></iframe><input id=q style='position:absolute;left:0;top:260px'><script>
        let heard = '';
        onkeydown = (e) => heard += e.key;
        onmessage = (e) => document.title = e.data;
        const busy = () => { const start = performance.now(); while (performance.now() - start < 300); };
        f.onpointerover = busy;
        b.onmousedown = (e) => { busy(); e.preventDefault() }</script>"),
    ("/field", "", "<input id=i style='position:absolute;left:10px;top:10px;width:200px;height:30px'><script>
        i.oninput = () => parent.postMessage('typed ' + i.value, '*')</script>"),
];

#[test]
fn what_is_typed_right_after_a_press_goes_where_that_went() {
    let mut t = Bench::open(HASTY);
    // The keyboard is in the page before.
    t.click(20.0, 10.0);
    t.key("x");
    t.until("the page", |t| t.eval("p.value") == "x");
    t.click(20.0, 70.0);
    for key in ["a", "b", "c"] {
        t.key(key);
    }
    t.titled("typed abc");
    assert_eq!(t.eval("p.value + heard"), "xx");
    // A press beside it that leaves the keyboard where it is.
    t.click(320.0, 10.0);
    t.key("d");
    t.titled("typed abcd");
    assert_eq!(t.eval("p.value + heard"), "xx");
    // One that does not.
    t.click(20.0, 10.0);
    t.key("y");
    t.until("the page", |t| t.eval("heard") == "xy");
    assert_eq!(t.b.title(), "typed abcd");
}

#[test]
fn what_is_typed_right_after_tab_goes_where_that_led() {
    let mut t = Bench::open(HASTY);
    t.click(20.0, 10.0);
    // Over the button, into the frame, and out of it.
    for key in ["x", "Tab", "Tab", "a", "b", "Tab", "z"] {
        t.key(key);
    }
    t.titled("typed ab");
    t.until("the page", |t| t.eval("q.value") == "z");
    assert_eq!(t.eval("p.value + heard"), "xxTabTabz");
}

const BUTTONS: Pages = &[
    ("/", "", "<title>-</title><iframe src='FAR/buttons' width=300 height=200></iframe><script>
        const heard = [];
        onmessage = (e) => { heard.push(e.data); document.title = heard.join() }</script>"),
    ("/buttons", "", "<script>
        onmousedown = (e) => parent.postMessage('down ' + e.clientX, '*');
        onmouseup = (e) => parent.postMessage('up ' + e.clientX, '*')</script>"),
];

#[test]
fn a_frame_hears_only_the_end_of_its_own_presses() {
    let mut t = Bench::open(BUTTONS);
    t.b.pointer_moved(500.0, 300.0 + HEIGHT);
    t.b.pointer_pressed(Mods::default(), Instant::now());
    t.b.pointer_moved(50.0, 50.0 + HEIGHT);
    t.b.pointer_released(false, Instant::now());
    t.click(70.0, 50.0);
    t.titled("down 70,up 70");
    t.b.pointer_moved(80.0, 50.0 + HEIGHT);
    t.b.pointer_pressed(Mods::default(), Instant::now());
    t.b.pointer_moved(200.0, 150.0 + HEIGHT);
    t.b.pointer_released(false, Instant::now());
    t.titled("down 70,up 70,down 80,up 200");
}

const ROLLED: Pages = &[
    ("/", "", "<title>-</title><iframe src='FAR/rolls' width=400 height=300></iframe><div style='height:3000px'></div><script>
        const heard = [];
        onmessage = (e) => { heard.push(e.data); document.title = e.data }</script>"),
    ("/rolls", "", "<iframe src='NEAR/still' width=200 height=150></iframe><div style='height:400px'></div><script>
        onscroll = () => parent.postMessage('scrolled ' + scrollY, '*')</script>"),
    ("/still", "", "<body style='background:#f00'>"),
];

#[test]
fn the_wheel_goes_to_the_next_frame_that_can_scroll() {
    let mut t = Bench::open(ROLLED);
    t.colored((100, 50), 0xff_0000);
    t.b.pointer_moved(100.0, 50.0 + HEIGHT);
    for _ in 0..20 {
        t.step();
    }
    t.b.scroll_pixels(0.0, 40.0, Instant::now());
    t.titled("scrolled 40");
    assert_eq!(t.eval("scrollY"), "0");
    // Another movement, up to the end of it, does not move the page yet.
    std::thread::sleep(Duration::from_millis(300));
    t.b.scroll_pixels(0.0, 1000.0, Instant::now());
    t.titled("scrolled 250");
    assert_eq!(t.eval("scrollY"), "0");
    // The next one does. The frame in it is out of sight by then.
    std::thread::sleep(Duration::from_millis(300));
    t.b.scroll_pixels(0.0, 30.0, Instant::now());
    t.until("the page", |t| t.eval("scrollY") == "30");
}

const LETTERS: Pages = &[
    ("/", "", "<title>-</title><iframe name=one src='FAR/letters'></iframe><iframe name=two src='FAR/letters'></iframe><script>
        const heard = [];
        const far = 'FAR', near = 'NEAR';
        onmessage = (e) => {
            heard.push(`${e.source === frames[0] ? 'one' : e.source === frames[1] ? 'two' : '?'} ${e.origin === far} ${e.data}`);
            document.title = heard.length;
        };
        const ask = () => {
            frames[0].postMessage('wrong', near);
            frames[0].postMessage('right', far);
        };</script>"),
    ("/letters", "", "<iframe></iframe><script>
        onmessage = (e) => {
            if (e.source !== parent) return parent.postMessage('sibling ' + e.data + ' ' + (e.origin === 'FAR'), 'NEAR');
            let closed = 'open';
            try { if (parent.document) closed = 'readable' } catch {}
            parent.postMessage([e.data, e.origin === 'NEAR', closed, parent === top, parent.length, self.length].join(' '), 'NEAR');
            parent.postMessage('lost', 'FAR');
            parent.frames[1].postMessage('hello', 'FAR');
        }</script>"),
];

#[test]
fn letters_have_the_origin_that_the_browser_knows() {
    let mut t = Bench::open(LETTERS);
    t.eval("ask(); 0");
    t.titled("2");
    assert_eq!(t.eval("heard.sort().join('; ')"), "one true right true open true 2 1; two true sibling hello true");
    let own = "[frames.length, frames[0].length, frames[0].closed, (() => { try { return frames[0].document ? 'readable' : 'shut' } catch { return 'shut' } })()].join()";
    assert_eq!(t.eval(own), "2,1,false,shut");
}

const TRAVEL: Pages = &[
    ("/", "", "<title>-</title><iframe id=f src='FAR/go' width=300 height=200></iframe><script>
        onmessage = (e) => document.title = e.data + ' ' + (e.origin === location.origin)</script>"),
    ("/go", "", "<body style='background:#f00'><script>
        parent.postMessage('there', '*');
        onclick = () => location = 'NEAR/home'</script>"),
    ("/home", "", "<body style='background:#0f0'><script>
        parent.postMessage('home', '*');
        onclick = () => location = 'FAR/go'</script>"),
];

#[test]
fn a_frame_goes_to_another_site_and_back() {
    let mut t = Bench::open(TRAVEL);
    t.titled("there false");
    t.colored((250, 150), 0xff_0000);
    t.click(50.0, 50.0);
    t.titled("home true");
    t.colored((250, 150), 0x00_ff00);
    assert_eq!(t.eval("f.contentDocument.body.style.background !== ''"), "true");
    t.click(50.0, 50.0);
    t.titled("there false");
    t.colored((250, 150), 0xff_0000);
    // The page may lead it, too, and take it away.
    t.eval("frames[0].location = '/home'; 0");
    t.titled("home true");
    t.eval("f.src = 'http://localhost:' + location.port + '/go'; 0");
    t.titled("there false");
    t.colored((250, 150), 0xff_0000);
    t.eval("f.remove(); 0");
    t.colored((250, 150), 0xff_ffff);
}

const LOST: Pages = &[
    ("/", "", "<title>-</title><iframe id=f src='FAR/red' width=300 height=200></iframe><script>
        onclick = () => document.title = 'alive'</script>"),
    ("/red", "", "<body style='background:#f00'>"),
];

#[test]
fn a_page_outlives_the_process_of_its_frame() {
    let mut t = Bench::open(LOST);
    t.colored((250, 150), 0xff_0000);
    // The process of the page was there before that of the frame.
    let own = std::process::id().to_string();
    let lost = Command::new("/usr/bin/pgrep").args(["-n", "-P", &own, "leanium-page"]).output().unwrap();
    let lost = String::from_utf8_lossy(&lost.stdout).trim().to_owned();
    assert!(!lost.is_empty());
    assert!(Command::new("/bin/kill").args(["-9", &lost]).status().unwrap().success());
    t.colored((250, 150), 0xe0_e0e0);
    t.click(500.0, 300.0);
    t.titled("alive");
}

const RULES: Pages = &[
    ("/", "", "<title>-</title><iframe src='FAR/denied'></iframe><iframe src='FAR/ancestors'></iframe>
        <iframe src='FAR/boxed' sandbox='allow-scripts'></iframe><script>
        const heard = [];
        onmessage = (e) => heard.push(e.data + ' ' + e.origin);
        onload = () => setTimeout(() => document.title = heard.join() || 'nothing', 1000)</script>"),
    ("/denied", "x-frame-options: DENY\r\n", "<script>parent.postMessage('denied', '*')</script>"),
    ("/ancestors", "content-security-policy: frame-ancestors 'self'\r\n", "<script>parent.postMessage('ancestors', '*')</script>"),
    ("/boxed", "", "<script>parent.postMessage('boxed', '*'); try { top.location = 'about:blank' } catch {}</script>"),
];

#[test]
fn the_browser_judges_what_may_be_framed() {
    let mut t = Bench::open(RULES);
    // Those that are refused count as loaded, and the one in the sandbox is nobody.
    t.titled("boxed null");
}

const NESTED: Pages = &[
    ("/", "set-cookie: strict=1; SameSite=Strict\r\nset-cookie: lax=1; SameSite=Lax\r\n", "<title>-</title><body style='background:#00f'><iframe src='FAR/middle' width=400 height=300></iframe><script>
        const heard = [];
        onmessage = (e) => {
            const who = e.source === frames[0] ? 'middle' : e.source === frames[0].frames[0] ? 'inner' : '?';
            heard.push(`${who} ${e.origin === 'NEAR' ? 'near' : e.origin === 'FAR' ? 'far' : e.origin} ${e.data}`);
            document.title = e.data;
        };
        const ask = () => {
            frames[0].frames[0].postMessage('wrong', 'FAR');
            frames[0].frames[0].postMessage('right', 'NEAR');
        };</script>"),
    ("/middle", "", "<body style='background:#ff0'><iframe src='NEAR/inner' width=200 height=150 style='margin:50px 0 0 50px'></iframe>
        <div style='position:absolute;left:60px;top:60px;width:20px;height:20px;background:#0f0'></div>
        <script>onmessage = (e) => parent.postMessage('via ' + e.data + ' ' + (e.source === frames[0]) + ' ' + (e.origin === 'NEAR'), '*')</script>"),
    ("/inner", "", "<body style='background:#f00'><input id=i style='position:absolute;left:0;top:100px;width:100px;height:30px'><script>
        onmessage = (e) => {
            top.postMessage([e.data, e.origin === 'NEAR', e.source === top, parent !== top].join(' '), 'NEAR');
            top.postMessage('lost', 'FAR');
        };
        onclick = (e) => top.postMessage(`click ${e.clientX},${e.clientY}`, '*');
        i.oninput = () => parent.postMessage(i.value, 'FAR')</script>"),
];

#[test]
fn a_far_frame_has_far_frames() {
    let mut t = Bench::open(NESTED);
    // The page, the frame, that of the site of the page in it, and what covers this.
    t.colored((500, 100), 0x00_00ff);
    t.colored((20, 20), 0xff_ff00);
    t.colored((200, 100), 0xff_0000);
    t.colored((70, 70), 0x00_ff00);
    // Script knows what is deeper in frames only once that has written, in one process, too.
    t.click(150.0, 80.0);
    t.titled("click 100,30");
    t.eval("ask(); 0");
    t.titled("right true true true");
    t.click(100.0, 165.0);
    // At once: two processes have to say where the press went.
    t.key("a");
    t.titled("via a true true");
    assert_eq!(
        t.eval("heard.join('; ')"),
        "inner near click 100,30; inner near right true true true; inner near click 50,115; middle far via a true true"
    );
    // It is of the site of the page, but below another one.
    let sent = t.sent.lock().unwrap().clone();
    assert!(sent.iter().any(|s| s.0 == "/inner") && sent.iter().all(|s| s.0 != "/inner" || s.1.is_empty()), "{sent:?}");
}

#[test]
fn a_process_of_frames_takes_only_what_is_in_it_along() {
    let mut t = Bench::open(NESTED);
    t.colored((200, 100), 0xff_0000);
    t.eval("frames[0].location = '/none'; 0");
    t.until("the frames are gone", |t| t.pixels[((100 + HEIGHT as u32) * SIZE.0 + 200) as usize] & 0xff_ffff != 0xff_0000);
    assert_eq!(t.eval("frames[0].length"), "0");
}

const CHAIN: Pages = &[
    ("/", "", "<title>-</title><iframe src='FAR/around' width=500 height=300></iframe><script>
        const heard = [];
        onmessage = (e) => heard.push(e.data);
        onload = () => setTimeout(() => document.title = heard.sort().join() || 'nothing', 1500)</script>"),
    ("/around", "", "<iframe src='NEAR/same'></iframe><iframe src='NEAR/self'></iframe><iframe src='NEAR/both'></iframe>"),
    // Asked about the page alone, both would be shown.
    ("/same", "x-frame-options: SAMEORIGIN\r\n", "<script>top.postMessage('same', '*')</script>"),
    ("/self", "content-security-policy: frame-ancestors 'self'\r\n", "<script>top.postMessage('self', '*')</script>"),
    ("/both", "content-security-policy: frame-ancestors 'self' http://localhost:*\r\n", "<script>top.postMessage('both', '*')</script>"),
];

#[test]
fn all_that_are_around_a_frame_count() {
    let mut t = Bench::open(CHAIN);
    t.titled("both");
}

const DEEP: Pages = &[
    ("/", "", "<title>-</title><iframe src='FAR/1' width=500 height=300></iframe><script>
        const heard = [];
        onmessage = (e) => { heard.push(e.data); document.title = heard.join() }</script>"),
    ("/1", "", "<iframe src='NEAR/2' width=400 height=250></iframe><script>top.postMessage(1, '*')</script>"),
    ("/2", "", "<iframe src='FAR/3' width=300 height=200></iframe><script>top.postMessage(2, '*')</script>"),
    ("/3", "", "<iframe src='NEAR/4' width=200 height=150></iframe><script>top.postMessage(3, '*')</script>"),
    ("/4", "", "<iframe src='FAR/5' width=100 height=100></iframe><script>top.postMessage(4, '*')</script>"),
    ("/5", "", "<script>top.postMessage(5, '*')</script>"),
];

#[test]
fn far_frames_are_only_so_deep() {
    let mut t = Bench::open(DEEP);
    t.titled("1,2,3,4");
    for _ in 0..200 {
        t.step();
    }
    assert_eq!(t.b.title(), "1,2,3,4");
}

/// A frame of the page's own site, which has one of another site.
const BETWEEN: Pages = &[
    ("/", "", "<title>-</title><body style='background:#00f'><iframe id=f src='/between' width=400 height=200 style='margin:20px 0 0 30px'></iframe><script>
        onmessage = (e) => document.title = e.data;
        onclick = () => document.title = 'page'</script>"),
    ("/between", "", "<body style='background:#ff0'><iframe src='FAR/deep' width=300 height=150 style='margin:100px 0 0 50px'></iframe><div style='height:1000px'></div><script>
        onmessage = (e) => top.postMessage(['between', e.data, e.source === frames[0], e.origin === 'FAR'].join(' '), '*')</script>"),
    ("/deep", "", "<body style='background:#f00'><input id=i style='position:absolute;left:0;top:100px;width:100px;height:30px'><script>
        onmessage = (e) => top.postMessage([e.data, e.origin === 'NEAR', e.source === top].join(' '), 'NEAR');
        onclick = (e) => top.postMessage(`click ${e.clientX},${e.clientY} ${parent !== top && parent.parent === top}`, '*');
        i.oninput = () => parent.postMessage(i.value, 'NEAR')</script>"),
];

#[test]
fn a_frame_of_the_page_has_far_frames() {
    let mut t = Bench::open(BETWEEN);
    t.colored((10, 10), 0x00_00ff);
    t.colored((40, 40), 0xff_ff00);
    t.colored((395, 150), 0xff_ff00);
    t.colored((100, 150), 0xff_0000);
    // It ends where the frame around it does, and so does what is for it.
    t.colored((100, 230), 0x00_00ff);
    t.click(100.0, 140.0);
    t.titled("click 20,20 true");
    t.click(100.0, 230.0);
    t.titled("page");
    // It moves when that is scrolled.
    t.eval("frames[0].scrollTo(0, 60); 0");
    t.colored((100, 70), 0xff_0000);
    t.colored((100, 215), 0xff_ff00);
    t.click(100.0, 140.0);
    t.titled("click 20,80 true");
    t.click(100.0, 175.0);
    t.titled("click 20,115 true");
    t.key("a");
    t.titled("between a true true");
    // A press beside it takes the keyboard away.
    t.click(550.0, 300.0);
    t.titled("page");
    t.key("b");
    t.eval("const far = 'http://localhost:' + location.port; frames[0].frames[0].postMessage('wrong', location.origin); frames[0].frames[0].postMessage('right', far); 0");
    t.titled("right true true");
    t.eval("f.remove(); 0");
    t.colored((100, 150), 0x00_00ff);
}

/// The same in a far frame, with a third site.
const THIRD: Pages = &[
    ("/", "", "<title>-</title><iframe src='FAR/outer' width=400 height=300></iframe><script>onmessage = (e) => document.title = e.data</script>"),
    ("/outer", "", "<body style='background:#f00'><iframe src='/mid' width=300 height=100 style='margin:40px 0 0 40px'></iframe>"),
    ("/mid", "", "<body style='background:#ff0'><iframe src='THIRD/third' width=200 height=150 style='margin:30px 0 0 30px'></iframe><script>
        onmessage = (e) => top.postMessage(['mid', e.data, e.source === frames[0], e.origin === 'THIRD'].join(' '), '*')</script>"),
    ("/third", "", "<body style='background:#0f0'><script>
        onmessage = (e) => parent.postMessage(e.data + ' ' + (e.origin === 'NEAR'), 'FAR');
        onclick = (e) => top.postMessage(`click ${e.clientX},${e.clientY} ${parent.parent !== top && parent.parent.parent === top}`, '*')</script>"),
];

#[test]
fn a_frame_in_a_far_frame_has_far_frames() {
    let mut t = Bench::open(THIRD);
    t.colored((20, 20), 0xff_0000);
    t.colored((50, 50), 0xff_ff00);
    t.colored((100, 100), 0x00_ff00);
    t.colored((100, 150), 0xff_0000);
    t.click(100.0, 100.0);
    t.titled("click 30,30 true");
    t.eval("frames[0].frames[0].frames[0].postMessage('hello', '*'); 0");
    t.titled("mid hello true true true");
}

const WITHIN: Pages = &[
    ("/", "", "<title>-</title><iframe src='/holds' width=500 height=300></iframe><script>
        const heard = [];
        onmessage = (e) => heard.push(e.data);
        onload = () => setTimeout(() => document.title = heard.sort().join() || 'nothing', 1500)</script>"),
    ("/holds", "", "<iframe src='FAR/same'></iframe><iframe src='FAR/self'></iframe><iframe src='FAR/named'></iframe>"),
    ("/same", "x-frame-options: SAMEORIGIN\r\n", "<script>top.postMessage('same', '*')</script>"),
    ("/self", "content-security-policy: frame-ancestors 'self'\r\n", "<script>top.postMessage('self', '*')</script>"),
    ("/named", "content-security-policy: frame-ancestors http://127.0.0.1:*\r\n", "<script>top.postMessage('named', '*')</script>"),
];

#[test]
fn what_is_around_a_frame_in_a_frame_is_asked() {
    let mut t = Bench::open(WITHIN);
    t.titled("named");
}

const ASKS: Pages = &[
    ("/", "", "<title>-</title><iframe id=f src='FAR/asks' width=300 height=200></iframe>
        <iframe src='FAR/boxed' sandbox='allow-scripts' width=200 height=100></iframe><script>
        onmessage = (e) => document.title = e.data</script>"),
    // Nothing of this comes to anything before there is a click.
    ("/asks", "", "<input id=i type=file style='display:none'><script>
        // One link for all: it leads where it did when it was clicked.
        const a = document.createElement('a');
        const save = (text) => {
            a.download = 'made.txt';
            a.href = URL.createObjectURL(new Blob([text]));
            document.body.append(a);
            a.click();
            URL.revokeObjectURL(a.href);
        };
        save('unasked');
        const ask = confirm('unasked');
        parent.postMessage('begins ' + ask, '*');
        i.onchange = async () => parent.postMessage(i.files[0].name + ' ' + await i.files[0].text(), '*');
        onclick = (e) => {
            if (e.target.download || e.target === i) return;
            if (e.clientY < 50) parent.postMessage('said ' + confirm('really?'), '*');
            else if (e.clientY < 100) i.click();
            else { save('asked'); save('too much') }
        }</script>"),
    ("/boxed", "", "<script>onclick = () => parent.postMessage('boxed ' + confirm('no'), '*')</script>"),
];

#[test]
fn a_far_frame_asks_only_after_a_click_in_it() {
    let dir = std::env::temp_dir().join(format!("lean_window-far-asks-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("saved")).unwrap();
    let chosen = dir.join("chosen.txt");
    std::fs::write(&chosen, "content").unwrap();
    let options = Options {
        downloads: Some(dir.join("saved")),
        chooser: Some(Chooser(Arc::new(move |_| vec![chosen.clone()]))),
        ..Options::default()
    };
    let mut t = Bench::with(ASKS, options);
    t.titled("begins false");
    // A dialog not even then: no frame of another origin than the page has any, in
    // whatever process it is.
    t.click(20.0, 20.0);
    t.titled("said false");
    assert!(t.b.dialog().is_none());
    t.click(20.0, 70.0);
    t.titled("chosen.txt content");
    t.click(20.0, 150.0);
    let made = dir.join("saved/made.txt");
    t.until("the file", |t| made.is_file() && t.b.downloads().running() == 0);
    assert_eq!(std::fs::read_to_string(&made).unwrap(), "asked");
    assert_eq!(t.b.downloads().rows().len(), 1);
    // The sandbox forbids it, click or not.
    t.click(20.0, 220.0);
    t.titled("boxed false");
    std::fs::remove_dir_all(dir).unwrap();
}

const MENUS: Pages = &[
    ("/", "", "<title>-</title><iframe src='FAR/menus' width=300 height=200></iframe><script>onmessage = (e) => document.title = e.data</script>"),
    ("/menus", "", "<body style='background:#fff'><a href='/next' style='display:block;height:40px'>link</a>
        <p style='height:40px'>text</p>
        <script>const say = () => parent.postMessage(`${devicePixelRatio}`, '*'); onresize = say; onload = say;</script>"),
];

#[test]
fn a_far_frame_has_a_menu_and_the_size_of_the_page() {
    let mut t = Bench::open(MENUS);
    t.titled("1");
    let far = t.b.url().replace("127.0.0.1", "localhost");
    let menu = |t: &mut Bench, x: f32, y: f32| {
        t.b.pointer_moved(x, y + HEIGHT);
        t.b.secondary(true, Mods::default(), Instant::now());
        t.b.secondary(false, Mods::default(), Instant::now());
        t.until("a menu", |t| t.b.menu().is_some());
        let all: Vec<String> = t.b.menu().unwrap().into_iter().map(|e| e.0).collect();
        t.key("Escape");
        all
    };
    assert_eq!(menu(&mut t, 5.0, 20.0)[..2], [format!("{far}next"), "Open Link in New Tab".into()]);
    assert_eq!(menu(&mut t, 200.0, 60.0)[2], "Reload");
    // More than 8 device pixels for each of the page.
    t.b.resize(SIZE, 2.0, Instant::now());
    for _ in 0..12 {
        t.key("cmd+=");
    }
    t.titled("10");
}

const MARKED: Pages = &[
    ("/", "", "<title>-</title><iframe src='FAR/long' width=300 height=140></iframe><iframe src='/long' width=300 height=140></iframe>"),
    ("/long", "", "<body style='background:#fff'><video controls style='position:absolute;left:0;top:60px;width:200px;height:60px'></video><div style='height:2000px'>"),
];

const BAR: u32 = 0x06_0707;

#[test]
fn the_window_draws_scrollbars_and_players_in_frames() {
    let mut t = Bench::open(MARKED);
    // The bar of the controls, over the dark ground of an empty player.
    t.colored((2, 90), BAR);
    t.colored((2, 230), BAR);
    t.colored((290, 60), 0xff_ffff);
    t.b.pointer_moved(250.0, 50.0 + HEIGHT);
    t.step();
    t.b.scroll_pixels(0.0, 40.0, Instant::now());
    // It moves with the frame, and the end of that has a scrollbar.
    t.colored((2, 50), BAR);
    let seen = |t: &mut Bench| (0..140).flat_map(|y| (286..300).map(move |x| (x, y))).any(|(x, y)| t.pixels[((y + HEIGHT as u32) * SIZE.0 + x) as usize] & 0xff_ffff != 0xff_ffff);
    t.until("the scrollbar", seen);
}

#[test]
fn controls_turn_with_the_frame_even_at_unit_scale() {
    let mut t = Bench::open(MARKED);
    t.colored((2, 90), BAR);
    t.eval("document.querySelector('iframe').style.transform = 'rotate(180deg)'; 0");
    t.colored((297, 49), BAR);
    t.colored((2, 90), 0xff_ffff);
    t.eval("document.querySelector('iframe').style.transform = 'none'; 0");
    t.colored((2, 90), BAR);
    t.colored((297, 49), 0xff_ffff);
}

const HISTORY: Pages = &[
    ("/", "", "<title>-</title><iframe src='/start' width=300 height=200></iframe><script>onmessage = (e) => document.title = e.data</script>"),
    ("/start", "", "<script>parent.postMessage('start', '*'); onclick = () => location = 'FAR/one'</script>"),
    ("/one", "", "<script>parent.postMessage('one', '*'); onclick = () => location = 'THIRD/two'; onmessage = () => history.back()</script>"),
    ("/two", "", "<script>parent.postMessage('two', '*'); onmessage = () => history.back()</script>"),
];

#[test]
fn a_frame_goes_back_over_changes_of_site() {
    let mut t = Bench::open(HISTORY);
    t.titled("start");
    t.click(50.0, 50.0);
    t.titled("one");
    t.click(50.0, 50.0);
    t.titled("two");
    let back = "frames[0].postMessage('back', '*'); 0";
    t.eval(back);
    t.titled("one");
    t.eval(back);
    // That is in the process of the page again.
    t.titled("start");
    t.eval("frames[0].history.forward(); 0");
    t.titled("one");
}

#[test]
fn replacing_a_frame_across_sites_skips_the_replaced_document() {
    for pages in [REPLACE_AWAY, REPLACE_HOME] {
        for separate in [false, true] {
            let mut t = Bench::mode(pages, Options::default(), separate);
            t.titled("start");
            t.click(50.0, 50.0);
            t.titled("one");
            t.click(50.0, 50.0);
            t.titled("two");
            t.eval("frames[0].postMessage('back', '*'); 0");
            t.titled("start");
        }
    }
}

const REPLACE_AWAY: Pages = &[
    HISTORY[0], HISTORY[1],
    ("/one", "", "<script>parent.postMessage('one', '*'); onclick = () => location.replace('THIRD/two')</script>"),
    HISTORY[3],
];

const REPLACE_HOME: Pages = &[
    HISTORY[0], HISTORY[1],
    ("/one", "", "<script>parent.postMessage('one', '*'); onclick = () => location.replace('NEAR/two')</script>"),
    HISTORY[3],
];

const CLEAR: Pages = &[
    ("/", "", "<title>-</title><body style='background:#fff'><div style='background:#00f'><iframe src='FAR/clear' width=300 height=200></iframe></div>"),
    ("/clear", "", "<div style='width:100px;height:100px;background:#f00'></div><div style='width:100px;height:50px;background:rgba(255,0,0,0.5)'>"),
];

#[test]
fn the_page_is_seen_through_a_far_frame() {
    let sample = |separate| {
        let mut t = Bench::mode(CLEAR, Options::default(), separate);
        check_transparency(&mut t);
        // Compare the entire interior, leaving out antialiased edges.
        let mut pixels = Vec::new();
        for y in 1..199 {
            let start = (y + HEIGHT as usize) * SIZE.0 as usize + 1;
            pixels.extend(t.pixels[start..start + 298].iter().map(|p| *p & 0xff_ffff));
        }
        pixels
    };
    let (here, there) = (sample(false), sample(true));
    assert!(here.iter().zip(there).all(|(&a, b)| [0, 8, 16].into_iter().all(|n| ((a >> n) & 255u32).abs_diff((b >> n) & 255u32) <= 1)));
}

fn check_transparency(t: &mut Bench) {
    t.colored((50, 50), 0xff_0000);
    t.colored((200, 50), 0x00_00ff);
    t.until("half of each", |t| {
        let c = t.pixels[((120 + HEIGHT as u32) * SIZE.0 + 50) as usize];
        let (red, blue) = (c >> 16 & 0xff, c & 0xff);
        c >> 8 & 0xff == 0 && (125..=130).contains(&red) && (125..=130).contains(&blue)
    });
}

/// Each frame says what became of it; `/player` fills the screen at a click.
const PLAYERS: Pages = &[
    ("/", "", "<title>-</title><div style='height:50px'></div>
        <iframe src='FAR/player' width=300 height=100 allow='fullscreen'></iframe>
        <iframe src='FAR/player' width=300 height=100></iframe>
        <iframe src='FAR/outer' width=300 height=100 allowfullscreen></iframe><div style='height:3000px'></div>
        <script>onmessage = (e) => document.title = e.data;
        document.onfullscreenchange = () => document.body.dataset.is = document.fullscreenElement ? document.fullscreenElement.tagName : 'none'</script>"),
    ("/outer", "", "<iframe src='THIRD/player' width=200 height=50 allow='fullscreen'></iframe><iframe src='THIRD/player' width=200 height=50></iframe>"),
    ("/player", "", "<body style='background:#f00'><div id=a style='height:20px;background:#0a0'></div><script>
        const say = (what) => top.postMessage(what, '*');
        onmousedown = () => a.requestFullscreen().catch(() => say('refused'));
        document.onfullscreenchange = () => say(document.fullscreenElement ? 'fills' : 'left')</script>"),
];

/// Whom the notice names, the page first, without ports.
fn filler(b: &Browser) -> Vec<String> {
    let bare = |s: &String| s.split(':').next().unwrap_or_default().to_owned();
    b.fullscreen().map(|n| [Some(&n.page), n.frame.as_ref(), Some(&n.asker)].into_iter().flatten().map(bare).collect()).unwrap_or_default()
}

#[test]
fn a_far_frame_fills_the_screen_if_all_around_let_it() {
    let mut t = Bench::open(PLAYERS);
    t.colored((10, 60), 0x00_aa00);
    t.colored((10, 100), 0xff_0000);
    for _ in 0..2 {
        t.click(100.0, 100.0);
        t.titled("fills");
        assert_eq!(filler(&t.b), ["127.0.0.1", "localhost", "localhost"]);
        t.colored((500, 300), 0x00_aa00);
        assert_eq!(t.eval("document.body.dataset.is"), "IFRAME");
        t.key("Escape");
        // Nobody is asked.
        assert!(t.b.fullscreen().is_none());
        t.titled("left");
        t.colored((500, 300), 0xff_ffff);
        assert_eq!(t.eval("document.body.dataset.is"), "none");
    }
    // This one is not let,
    t.click(100.0, 200.0);
    t.titled("refused");
    assert!(t.b.fullscreen().is_none());
    // and in the last one, one of the two is.
    t.eval("document.title = '-'; 0");
    t.click(100.0, 290.0);
    t.titled("fills");
    assert_eq!(filler(&t.b), ["127.0.0.1", "localhost", "third.localhost"]);
    t.colored((500, 300), 0x00_aa00);
    t.key("Escape");
    t.titled("left");
    // The frames are where they were, also those in the frame, whose process hears it last.
    t.colored((500, 300), 0xff_ffff);
    t.colored((10, 290), 0xff_0000);
    t.colored((10, 310), 0x00_aa00);
    // A press only counts in a frame that has settled where it is.
    t.steps();
    t.click(100.0, 315.0);
    t.titled("refused");
    assert!(t.b.fullscreen().is_none());
}

/// The frame goes away, and the page takes it out.
#[test]
fn nothing_fills_the_screen_when_its_frame_is_gone() {
    for end in ["document.querySelector('iframe').remove(); 0", "document.exitFullscreen(); 0"] {
        let mut t = Bench::open(PLAYERS);
        t.click(100.0, 100.0);
        t.titled("fills");
        t.eval(end);
        t.until("the end", |t| t.b.fullscreen().is_none());
        t.colored((500, 300), 0xff_ffff);
    }
}

const FORBIDS: Pages = &[
    ("/", "permissions-policy: fullscreen=(self)\r\n", "<title>-</title><iframe src='FAR/player' width=300 height=100 allow='fullscreen *' allowfullscreen></iframe>
        <div id=a style='width:100px;height:100px;background:#00f'></div>
        <script>onmessage = (e) => document.title = e.data; a.onmousedown = () => a.requestFullscreen()</script>"),
    PLAYERS[2],
];

#[test]
fn the_header_of_the_page_counts_for_far_frames() {
    let mut t = Bench::open(FORBIDS);
    t.click(100.0, 50.0);
    t.titled("refused");
    assert!(t.b.fullscreen().is_none());
    // The page itself may.
    t.click(50.0, 150.0);
    t.until("the page", |t| t.b.fullscreen().is_some());
    assert_eq!(filler(&t.b), ["127.0.0.1", "127.0.0.1"]);
    t.colored((500, 300), 0x00_00ff);
    t.key("Escape");
    t.colored((500, 300), 0xff_ffff);
}

/// `one` and `two` are other sites, which say what they hear.
const GIVEN: Pages = &[
    ("/", "", "<title>-</title><input id=p style='width:200px;height:30px'><button id=b style='position:absolute;left:300px;top:0;width:50px;height:30px'></button>
        <iframe id=one src='FAR/keys' width=300 height=100 style='position:absolute;left:0;top:50px'></iframe>
        <iframe id=two src='THIRD/keys' width=300 height=100 style='position:absolute;left:0;top:150px'></iframe><script>
        const heard = { one: '', two: '' };
        onmessage = (e) => heard[e.source === one.contentWindow ? 'one' : 'two'] += e.data;
        const all = () => `${p.value}|${heard.one}|${heard.two}`</script>"),
    ("/keys", "", "<input><script>onkeydown = (e) => parent.postMessage(e.key, '*')</script>"),
];

#[test]
fn script_gives_the_keyboard_to_a_far_frame() {
    let mut t = Bench::open(GIVEN);
    t.eval("one.focus(); 0");
    t.steps();
    t.key("a");
    t.until("one", |t| t.eval("all()") == "|a|");
    // Another one does not get what was typed into this.
    t.eval("two.contentWindow.focus(); document.activeElement.id");
    t.steps();
    t.key("b");
    t.steps();
    assert_eq!(t.eval("all()"), "|a|");
    // After a press in the page it does, also if the press is what script answers to.
    t.eval("b.onmousedown = (e) => { e.preventDefault(); b.focus(); two.contentWindow.focus() }; 0");
    t.click(320.0, 10.0);
    t.key("c");
    t.until("two", |t| t.eval("all()") == "|a|c");
    // The page may have it back.
    t.eval("p.focus(); 0");
    t.steps();
    t.key("d");
    t.until("the page", |t| t.eval("all()") == "d|a|c");
    // Tab from a field to the next one keeps nobody waiting.
    t.click(20.0, 10.0);
    t.key("Tab");
    t.key("Tab");
    t.key("e");
    t.until("one", |t| t.eval("all()") == "d|ae|c");
}

/// The page takes a second to say what was pressed.
const SLOW: Pages = &[
    ("/", "", "<title>-</title><iframe id=f src='FAR/field' width=300 height=200 style='position:absolute;left:0;top:50px'></iframe><script>
        onmessage = (e) => document.title = e.data;
        const busy = (ms) => { const start = performance.now(); while (performance.now() - start < ms); };
        f.onpointerover = () => busy(1000);
        onresize = () => f.dataset.width = innerWidth</script>"),
    ("/field", "", "<input id=i style='position:absolute;left:10px;top:10px;width:200px;height:30px'><script>
        i.oninput = () => parent.postMessage('typed ' + i.value, '*')</script>"),
    ("/next", "", "<title>next</title><body><script>0</script>"),
];

#[test]
fn a_size_and_the_way_out_do_not_wait_for_keys() {
    let mut t = Bench::open(SLOW);
    t.click(20.0, 70.0);
    for key in ["a", "b"] {
        t.key(key);
    }
    // The keys still go where the press went, in their order.
    let size = (SIZE.0 - 40, SIZE.1);
    t.b.resize(size, 1.0, Instant::now());
    t.pixels = vec![0; (size.0 * size.1) as usize];
    t.key("c");
    t.titled("typed abc");
    t.until("the size", |t| t.eval("f.dataset.width === `${innerWidth}`") == "true");
    let next = t.eval("location.origin + '/next'");
    t.click(20.0, 70.0);
    t.key("d");
    t.b.navigate(&next, Instant::now());
    t.titled("next");
    // Nothing of it is typed there.
    t.key("e");
    assert_eq!(t.eval("document.body.textContent"), "0");
}

/// Three times in the page, and twice in the frame far below.
const SOUGHT: Pages = &[
    ("/", "", "<title>-</title><p>Apple</p><p>apple pie</p><div style='height:3000px'></div>
        <iframe src='FAR/words' width=300 height=100></iframe><p>apple</p><div style='height:1000px'></div><script>
        onmessage = (e) => document.title = e.data</script>"),
    ("/words", "", "<p>an apple</p><div style='height:500px'></div><p>and an apple</p><script>
        onscroll = () => parent.postMessage('scrolled', '*')</script>"),
];

#[test]
fn what_the_user_looks_for_is_found_in_far_frames() {
    let mut t = Bench::open(SOUGHT);
    let mods = Mods { meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
    t.b.key(&Key::Text("f".into()), mods, Instant::now());
    for c in "apple".chars() {
        t.key(&c.to_string());
    }
    let finds = |t: &mut Bench, count: usize, at: Option<usize>| {
        t.until(&format!("{count} at {at:?}"), |t| t.b.found().is_some_and(|f| (f.count, f.at) == (count, at)));
    };
    finds(&mut t, 5, None);
    // First those in the page.
    for at in 0..3 {
        t.key("Enter");
        finds(&mut t, 5, Some(at));
    }
    // Then the frame, which the page scrolls to and which scrolls itself.
    t.key("Enter");
    finds(&mut t, 5, Some(3));
    t.until("the frame", |t| t.eval("const r = document.querySelector('iframe').getBoundingClientRect(); r.top < innerHeight && r.bottom > 0") == "true");
    t.key("Enter");
    finds(&mut t, 5, Some(4));
    t.titled("scrolled");
    // And around.
    t.key("Enter");
    finds(&mut t, 5, Some(0));
    // The frame goes, and what is in it.
    t.eval("document.querySelector('iframe').remove(); 0");
    finds(&mut t, 3, Some(0));
}

/// The first frame is half seen through, and so is a box around the second one.
const FAINT: Pages = &[
    ("/", "", "<body style='background:#00f'><iframe src='FAR/red' width=100 height=100 style='position:absolute;left:0;top:0;opacity:.5'></iframe>
        <div style='position:absolute;left:200px;top:0;background:#0f0;opacity:.5'><iframe src='FAR/red' width=100 height=100></iframe></div>
        <div style='position:absolute;left:0;top:50px;width:100px;height:50px;background:#0f0;z-index:-1'></div>"),
    ("/red", "", "<body style='background:#f00'>"),
];

#[test]
fn a_far_frame_may_be_faint() {
    let mut t = Bench::open(FAINT);
    let mut near = |x: u32, y: u32, color: [i32; 3]| {
        let at = ((y + HEIGHT as u32) * SIZE.0 + x) as usize;
        t.until(&format!("{color:?} at {x},{y}"), |t| {
            let [_, r, g, b] = t.pixels[at].to_be_bytes();
            [r, g, b].iter().zip(color).all(|(is, to)| (i32::from(*is) - to).abs() < 4)
        });
    };
    near(20, 20, [127, 0, 127]);
    // What the page has behind it is seen, too.
    near(20, 80, [127, 127, 0]);
    near(220, 20, [127, 0, 127]);
}

const STAYS: Pages = &[
    ("/page", "", "<body style='height:3000px'><div style='position:fixed;left:100px;top:50px;width:200px;height:100px;background:#0000ff'>
        <iframe src='FAR/in' width=100 height=60></iframe></div>
        <iframe src='FAR/in' width=100 height=60 style='position:sticky;top:200px'></iframe>
        <script>onmessage = (e) => document.title = e.data</script>"),
    ("/in", "", "<body style='background:#ff0000'><script>onclick = (e) => top.postMessage(`click ${e.clientX},${e.clientY}`, '*')</script>"),
];

#[test]
fn a_far_frame_stays_with_the_box_around_it() {
    let mut t = Bench::open(STAYS);
    t.colored((120, 70), 0xff_0000);
    t.colored((250, 70), 0x00_00ff);
    t.b.scroll_to(500.0, Instant::now());
    t.colored((120, 70), 0xff_0000);
    t.colored((250, 70), 0x00_00ff);
    // It sticks and is painted with the page.
    t.colored((20, 220), 0xff_0000);
    t.click(120.0, 70.0);
    t.titled("click 20,20");
}

/// A far frame with one of a third site in it, and one that is out of sight.
const PRINTED: Pages = &[
    ("/", "", "<title>sheets</title><style>@page{size:360px 40px;margin:0}</style><body style='background:#00f'><iframe src='FAR/red' width=300 height=200 style='margin:50px 0 0 20px'></iframe>
        <iframe src='FAR/yellow' width=300 height=100 style='margin:1800px 0 200px 20px'></iframe>
        <canvas id=stamp width=20 height=20 style='position:absolute;top:450px;left:10px'></canvas>
        <script>const ctx=document.querySelector('#stamp').getContext('2d');
        ctx.fillStyle='#ff00ff';ctx.fillRect(0,0,20,20);
        addEventListener('afterprint',()=>{ctx.clearRect(0,0,20,20);window.finished=true})</script>"),
    ("/red", "", "<body style='background:#f00'><iframe src='THIRD/green' width=100 height=100 style='margin:50px'></iframe>"),
    ("/green", "", "<body style='background:#0f0'>"),
    ("/yellow", "", "<body style='background:#ff0'>"),
];

/// The pictures of a PDF file, one for each sheet, as pixels.
fn sheets(pdf: &[u8]) -> Vec<lean_paint::Pixmap> {
    let find = |from: usize, what: &[u8]| pdf[from..].windows(what.len()).position(|w| w == what).map(|at| from + at);
    let number = |from: usize, what: &str| {
        let at = find(from, what.as_bytes()).unwrap() + what.len();
        pdf[at..].iter().take_while(|b| b.is_ascii_digit()).fold(0u32, |n, b| n * 10 + u32::from(b - b'0'))
    };
    let (mut all, mut at) = (Vec::new(), 0);
    while let Some(image) = find(at, b"/Subtype /Image") {
        let (width, height, length) = (number(image, "/Width "), number(image, "/Height "), number(image, "/Length ") as usize);
        let from = find(image, b"stream\n").unwrap() + 7;
        // What is in there is what a PNG file has.
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |name: &[u8], data: &[u8]| {
            png.extend((data.len() as u32).to_be_bytes());
            let start = png.len();
            png.extend([name, data].concat());
            let sum = !png[start..].iter().fold(!0u32, |sum, b| (0..8).fold(sum ^ u32::from(*b), |s, _| (s >> 1) ^ (0xedb8_8320 & (s & 1).wrapping_neg())));
            png.extend(sum.to_be_bytes());
        };
        let head = [&width.to_be_bytes()[..], &height.to_be_bytes(), &[8, 2, 0, 0, 0]].concat();
        chunk(b"IHDR", &head);
        chunk(b"IDAT", &pdf[from..from + length]);
        chunk(b"IEND", &[]);
        let images = lean_paint::ImageStore::new(0);
        let id = images.add(png).unwrap();
        let mut list = lean_paint::DisplayList::new();
        list.image(id, lean_paint::Rect::new(0.0, 0.0, width as f32, height as f32), None, lean_paint::Sampling::Pixelated);
        all.push(lean_paint::render(&list, &images, &lean_paint::FontContext::new(), width, height, 1.0, lean_paint::Color::WHITE).unwrap());
        at = from + length;
    }
    all
}

#[test]
fn far_frames_are_printed_with_the_page() {
    for separate in [false, true] {
        check_print(separate);
    }
}

fn check_print(separate: bool) {
    let dir = std::env::temp_dir().join(format!("lean_window-far-print-{separate}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut t = Bench::mode(PRINTED, Options { downloads: Some(dir.clone()), ..Options::default() }, separate);
    t.colored((30, 60), 0xff_0000);
    t.key("cmd+p");
    let path = dir.join("sheets.pdf");
    t.until("the file", |t| path.is_file() && t.b.downloads().running() == 0);
    let sheets = sheets(&std::fs::read(&path).unwrap());
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(sheets.len() > 40);
    assert_eq!(sheets[0].width(), 540);
    // One and a half pixels for each of the page, and hardly any at the edges is mixed.
    let count = |color: [u8; 3]| sheets.iter().flat_map(|s| s.data().chunks(4)).filter(|p| p[..3] == color).count() as f32 / 2.25;
    for (color, area) in [([255, 0, 0], 300.0 * 200.0 - 100.0 * 100.0), ([0, 255, 0], 100.0 * 100.0), ([255, 255, 0], 300.0 * 100.0)] {
        let is = count(color);
        assert!((is / area - 1.0f32).abs() < 0.05, "{color:?}: {is} instead of {area}");
    }
    assert!(count([255, 0, 255]) > 300., "canvas before afterprint");
    assert_eq!(t.eval("String(window.finished)"), "true");
    // The page goes on, and so do its frames.
    assert_eq!(t.eval("document.title"), "sheets");
    t.colored((30, 60), 0xff_0000);
}

const AWAY: Pages = &[
    ("/", "", "<title>-</title><body style='margin:0;height:9000px'><iframe src='FAR/red' style='border:0' width=300 height=200></iframe>
        <div id=d style='position:absolute;left:0;top:0;width:50px;height:50px;background:#00f'></div><script>0</script>"),
    ("/red", "", "<body style='background:#f00'>"),
];

const LAZY: Pages = &[
    ("/", "", "<title>-</title><body style='margin:0;height:9000px'><iframe src='FAR/red' loading=lazy style='border:0;position:absolute;left:0;top:7000px' width=300 height=200></iframe><script>0</script>"),
    ("/red", "", "<body style='background:#f00'>"),
];

#[test]
fn a_lazy_far_frame_is_only_asked_for_once_it_is_near() {
    let mut t = Bench::open(LAZY);
    t.colored((250, 150), 0xff_ffff);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(t.eval("document.title"), "-");
    assert!(t.sent.lock().unwrap().iter().all(|s| s.0 != "/red"));
    t.eval("scrollTo(0, 7000); 0");
    t.colored((250, 150), 0xff_0000);
}

#[test]
fn a_far_frame_that_was_out_of_sight_is_seen_again() {
    let mut t = Bench::open(AWAY);
    t.colored((250, 150), 0xff_0000);
    t.eval("scrollTo(0, 8000); 0");
    t.colored((250, 150), 0xff_ffff);
    // Its row is made anew, for which its picture is needed again.
    t.eval("d.style.background = '#0f0'; 0");
    t.eval("scrollTo(0, 0); 0");
    t.colored((20, 20), 0x00_ff00);
    t.colored((250, 150), 0xff_0000);
}

/// The processes of pages and frames that this one has.
fn processes() -> usize {
    let own = std::process::id().to_string();
    let all = Command::new("/usr/bin/pgrep").args(["-P", &own, "leanium-page"]).output().unwrap();
    String::from_utf8_lossy(&all.stdout).lines().count()
}

const BOXES: Pages = &[
    ("/", "", "<title>-</title><iframe src='FAR/open'></iframe><script>
        const heard = [];
        onmessage = (e) => heard.push(`${e.origin === 'FAR' ? 'far' : e.origin} ${e.data}`);
        const add = (path) => {
            const f = document.createElement('iframe');
            f.sandbox = 'allow-scripts';
            f.src = 'FAR' + path;
            document.body.append(f);
        };</script>"),
    ("/open", "", "<script>onmessage = () => {}; const c = new BroadcastChannel('c'); c.onmessage = (e) => parent.postMessage('heard ' + e.data, '*')</script>"),
    ("/boxed", "", "<script>
        const c = new BroadcastChannel('c'), can = [];
        c.onmessage = (e) => parent.postMessage('heard ' + e.data, '*');
        const may = (what, f) => { try { f(); can.push(what); } catch {} };
        onmessage = (e) => {
            if (typeof e.data !== 'number') return parent.postMessage('got ' + e.data + ' ' + e.origin, '*');
            c.postMessage('cast');
            const other = parent.frames[e.data];
            may('document', () => other.document.title);
            may('script', () => other.eval('1'));
            may('storage', () => localStorage.length);
            may('url', () => other.location.href);
            other.postMessage('named', location.origin);
            other.postMessage('named', 'FAR');
            other.postMessage('any', '*');
            parent.postMessage('can ' + can.join(), '*');
        };</script>"),
];

#[test]
fn sandboxed_frames_share_a_process_and_nothing_else() {
    let mut t = Bench::open(BOXES);
    t.steps();
    let before = processes();
    t.eval("add('/boxed'); add('/boxed'); 0");
    t.until("the frames", |t| t.b.complete() && t.b.settled() && t.sent.lock().unwrap().iter().filter(|s| s.0 == "/boxed").count() == 2);
    t.steps();
    assert_eq!(processes(), before + 1, "not with the one that has an origin, but with each other");
    t.eval("frames[1].postMessage(2, '*'); frames[2].postMessage(1, '*'); 0");
    t.until("the answers", |t| t.eval("heard.length") == "4");
    t.steps();
    assert_eq!(t.eval("heard.sort().join('; ')"), "null can ; null can ; null got any null; null got any null");
}

const MANY: Pages = &[
    ("/", "", "<title>-</title><body style='height:27000px'><script>
        const loads = [];
        for (let n = 0; n < 14; n++) {
            const f = document.createElement('iframe');
            loads[n] = 0;
            f.onload = () => loads[n]++;
            f.setAttribute('style', `position:absolute;left:0;top:${n * 2000}px;width:300px;height:200px`);
            f.src = `http://s${n}.localhost:${location.port}/red`;
            document.body.append(f);
        }</script>"),
    ("/red", "", "<body style='background:#f00'>"),
];

#[test]
fn a_frame_that_the_user_looks_at_does_not_wait() {
    // There are more sites than processes for them; the page has loaded all the same.
    let mut t = Bench::open(MANY);
    t.colored((250, 150), 0xff_0000);
    for n in [13, 12, 6, 0] {
        t.eval(&format!("scrollTo(0, {}); 0", n * 2000));
        t.colored((250, 150), 0xff_0000);
        assert_eq!(t.eval("scrollY"), (n * 2000).to_string());
    }
    // That of the page, one that may be ready for the next, and those that are ending.
    t.until("no more processes than that", |_| processes() <= 14);
    // Which of them had to wait or go is not for the page to know.
    t.steps();
    assert_eq!(t.eval("loads.every((n) => n === 1) || loads.join()"), "true");
}

const HOLDS: Pages = &[
    ("/", "", "<title>-</title><body><script>
        for (let n = 0; n < 12; n++) {
            const f = document.createElement('iframe'), form = document.createElement('form');
            f.name = form.target = 'f' + n;
            form.method = 'post';
            form.action = `http://h${n}.localhost:${location.port}/post`;
            document.body.append(f, form);
            form.submit();
        }</script>"),
    ("/post", "", "<body style='background:#ff0'>"),
    ("/one", "", "<title>-</title><iframe src='FAR/red' width=300 height=200></iframe>"),
    ("/red", "", "<body style='background:#f00'>"),
];

#[test]
fn tabs_in_the_background_do_not_hold_all_processes() {
    let mut t = Bench::open(HOLDS);
    t.until("the first tab", |_| processes() >= 13);
    let at = t.eval("location.href");
    t.b.open_tab(&at, false, Instant::now());
    t.until("the second tab", |_| processes() >= 26);
    // Nobody has used any of these frames, but all of them are answers to forms.
    t.b.open_tab(&format!("{at}one"), false, Instant::now());
    t.colored((250, 150), 0xff_0000);
}

const RESTS: Pages = &[
    ("/", "", "<title>-</title><body style='margin:0'><iframe src='FAR/red' width=300 height=200></iframe>
        <script>onmessage = () => document.title = 'heard'</script><iframe src='THIRD/writes' width=300 height=50></iframe>
        <script>const f = document.createElement('iframe'); f.width = f.height = 0; f.src = `http://hidden.localhost:${location.port}/red`; document.body.append(f)</script>"),
    ("/red", "", "<body style='background:#f00'>"),
    ("/writes", "", "<script>parent.postMessage(1, '*')</script>"),
    ("/other", "", "<title>other</title>"),
];

/// Those that have written to somebody or cannot be seen stay, as they may be needed.
#[test]
fn a_tab_that_has_stopped_ends_the_processes_of_its_frames() {
    let mut t = Bench::open(RESTS);
    t.titled("heard");
    t.colored((250, 150), 0xff_0000);
    let at = t.eval("location.href");
    t.b.open_tab(&format!("{at}other"), false, Instant::now());
    t.titled("other");
    // Two pages and three frames.
    t.until("all processes", |_| processes() == 5);
    t.steps();
    assert_eq!(processes(), 5);
    t.b.retire(TabState::Frozen);
    t.until("one has ended", |_| processes() == 4);
    t.steps();
    assert_eq!(processes(), 4);
    t.b.select_tab(0, Instant::now());
    // The picture that was kept is there before the process is.
    t.colored((250, 150), 0xff_0000);
    t.until("all processes again", |_| processes() == 5);
    t.steps();
    t.colored((250, 150), 0xff_0000);
    assert_eq!(processes(), 5);
}

const NEEDED: Pages = &[
    ("/", "", "<title>-</title><body><form id=form method=post target=posted></form><script>
        const at = (n) => `http://s${n}.localhost:${location.port}`;
        for (let n = 0; n < 14; n++) {
            const f = document.createElement('iframe');
            f.setAttribute('style', `position:absolute;left:0;top:${n * 2000}px;width:300px;height:200px`);
            if (n === 1) f.name = 'posted'; else f.src = at(n) + '/red' + (n ? '' : '0');
            document.body.append(f);
        }
        form.action = at(1) + '/post';
        form.submit()</script>"),
    ("/red0", "", "<body style='background:#f00'><script>onmousedown = () => document.body.style.background = '#0f0'</script>"),
    ("/red", "", "<body style='background:#f00'><script>onmousedown = () => document.body.style.background = '#0f0'</script>"),
    ("/post", "", "<body style='background:#ff0'>"),
];

#[test]
fn a_frame_that_is_needed_keeps_its_process() {
    let mut t = Bench::open(NEEDED);
    let times = |t: &Bench, path: &str| t.sent.lock().unwrap().iter().filter(|s| s.0 == path).count();
    t.colored((250, 150), 0xff_0000);
    t.click(100.0, 100.0);
    t.colored((250, 150), 0x00_ff00);
    t.eval("scrollTo(0, 2000); 0");
    t.colored((250, 150), 0xff_ff00);
    // All others come and go meanwhile.
    for n in (2..14).chain(2..14) {
        t.eval(&format!("scrollTo(0, {}); 0", n * 2000));
        t.colored((250, 150), 0xff_0000);
    }
    assert!(times(&t, "/red") > 12);
    t.eval("scrollTo(0, 0); 0");
    t.colored((250, 150), 0x00_ff00);
    t.eval("scrollTo(0, 2000); 0");
    t.colored((250, 150), 0xff_ff00);
    assert_eq!((times(&t, "/red0"), times(&t, "/post")), (1, 1));
    // With one more pressed in each of ten others nobody can go: the next one waits.
    for n in 2..12 {
        t.eval(&format!("scrollTo(0, {}); 0", n * 2000));
        t.colored((250, 150), 0xff_0000);
        t.click(100.0, 100.0);
        t.colored((250, 150), 0x00_ff00);
    }
    t.eval("scrollTo(0, 24000); 0");
    t.steps();
    std::thread::sleep(Duration::from_secs(1));
    t.steps();
    t.colored((250, 150), 0xff_ffff);
    // Until one is taken away.
    t.eval("document.querySelector('iframe').remove(); 0");
    t.colored((250, 150), 0xff_0000);
}

#[test]
fn a_frame_can_veto_discard_of_the_whole_tab() {
    let mut t = Bench::open(INPUT);
    assert_eq!(t.b.page_processes().0, 2);
    t.click(20.0, 70.0);
    t.titled("click 20,20");
    t.key("a");
    t.titled("typed a");
    let at = t.eval("location.href");
    t.b.open_tab(&at, false, Instant::now());
    t.titled("-");
    t.b.retire(TabState::Frozen);
    t.steps();
    t.b.retire(TabState::Discarded);
    t.steps();
    assert_ne!(t.b.tab_memory()[0].state, TabState::Discarded);
    t.b.select_tab(0, Instant::now());
    t.click(50.0, 70.0);
    t.titled("click 50,20");
    t.key("b");
    t.titled("typed ab");
}

#[test]
fn a_posted_frame_is_not_replayed_by_discard() {
    const PAGES: Pages = &[
        ("/", "", "<body><iframe name=f></iframe><form id=form action='FAR/post' method=post target=f></form><script>form.submit()</script>"),
        ("/post", "", "<body style='background:red'>"),
        ("/other", "", "<title>other</title>"),
    ];
    let mut t = Bench::open(PAGES);
    t.colored((100, 100), 0xff_0000);
    let at = t.eval("location.href");
    t.b.open_tab(&format!("{at}other"), false, Instant::now());
    t.titled("other");
    t.b.retire(TabState::Discarded);
    t.steps();
    assert_ne!(t.b.tab_memory()[0].state, TabState::Discarded);
    t.b.select_tab(0, Instant::now());
    t.colored((100, 100), 0xff_0000);
    assert_eq!(t.sent.lock().unwrap().iter().filter(|s| s.0 == "/post").count(), 1);
}

#[test]
fn playing_audio_keeps_a_far_frame_but_an_idle_frame_can_go() {
    const PAGES: Pages = &[
        ("/", "", "<body><iframe id=f src='FAR/sound'></iframe><script>onmessage=e=>document.title=e.data</script>"),
        ("/sound", "", "<body style='background:red'><audio></audio><script>
            const a = document.querySelector('audio');
            Object.defineProperty(a, 'paused', {value:false, configurable:true});
            onmessage = () => { delete a.paused; parent.postMessage('idle', '*') }</script>"),
        ("/other", "", "<title>other</title>"),
    ];
    let mut t = Bench::open(PAGES);
    t.colored((100, 100), 0xff_0000);
    let at = t.eval("location.href");
    t.b.open_tab(&format!("{at}other"), false, Instant::now());
    t.titled("other");
    t.b.retire(TabState::Discarded);
    t.steps();
    assert_ne!(t.b.tab_memory()[0].state, TabState::Discarded);
    assert_eq!(t.b.page_processes().0, 3);
    t.b.select_tab(0, Instant::now());
    t.eval("f.contentWindow.postMessage('stop','*'); 0");
    t.titled("idle");
    t.b.select_tab(1, Instant::now());
    t.b.retire(TabState::Discarded);
    t.until("the page and frame have ended", |t| t.b.tab_memory()[0].state == TabState::Discarded && t.b.page_processes().0 == 1);
}
