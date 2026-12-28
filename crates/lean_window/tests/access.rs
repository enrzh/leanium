//! What someone hears who does not see the window, and words that are written wrong, with and
//! without page processes. Nothing here turns on VoiceOver or asks the system's checker.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use lean_ipc::access::{state, Touch};
use lean_sys::accesskit::{Action, Role};
use lean_window::input::{Key, Mods};
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Checker, Options, WhenChecked};

const SIZE: (u32, u32) = (700, 500);
/// The colour of the lines below wrong words.
const LINE: u32 = 0x00d9_3025;

fn page(path: &str) -> String {
    match path {
        "/hostile" => format!(
            "<title>hostile</title>{}<script>for (let i = 0; i < 8000; i++) document.body.insertAdjacentHTML('beforeend', '<button id=a>' + i)</script>",
            "<ul><li>".repeat(300)
        ),
        "/spell" => "<title>spell</title><textarea id=t style='width:400px;height:80px'></textarea>
            <script>t.oninput = () => document.title = t.value</script>"
            .into(),
        _ => "<title>one</title><main><h1>News</h1><button id=b onclick='b.textContent = document.title = \"Done\"'>Do it</button>
            <input id=i aria-label=Name onfocus='document.title = \"typing\"'><p>text</p></main>
            <button onclick='document.title = confirm(\"Sure?\")'>Ask</button><div style='height:3000px'></div>"
            .into(),
    }
}

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut got, mut chunk) = (Vec::new(), [0u8; 2048]);
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let path = String::from_utf8_lossy(&got).split(' ').nth(1).unwrap_or("").to_owned();
            let body = format!("<!doctype html><style>*{{margin:0;border:0;padding:0}}</style>{}", page(&path));
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    at
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
}

impl Bench {
    fn new(page_processes: bool) -> Bench {
        Self::with_language(page_processes, Vec::new())
    }

    fn with_language(page_processes: bool, languages: Vec<String>) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let page_program = page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into());
        let options = Options { page_processes, page_program, languages, ..Options::default() };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake }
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
            let parts: Vec<_> = self.b.reading().into_iter().flat_map(|r| r.all()).take(40).map(|(_, n)| format!("{:?} {}", n.role, n.name)).collect();
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}, {parts:#?}", self.b.title());
            self.step();
        }
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.step();
        self.until("the page", |t| t.b.complete() && !t.b.loading() && t.b.url() == url);
    }

    /// The number of a part, once it is there.
    fn part(&mut self, role: &str, text: &str) -> u64 {
        self.until(&format!("{role} {text}"), |t| t.b.reading().is_some_and(|r| r.find(role, text).is_some()));
        self.b.reading().unwrap().find(role, text).unwrap().0
    }

    fn wants(&mut self, role: &str, text: &str, touch: Touch) {
        let id = self.part(role, text);
        assert!(self.b.reader_wants(id, touch, Instant::now()));
    }

    fn lines(&self) -> usize {
        self.pixels.iter().filter(|p| **p & 0x00ff_ffff == LINE).count()
    }
}

/// Runs it both ways.
fn both(f: impl Fn(&mut Bench, &str)) {
    for page_processes in [false, true] {
        f(&mut Bench::new(page_processes), &serve());
    }
}

#[test]
fn the_window_and_the_page_can_be_read_and_used() {
    both(|t, at| {
        t.open(&format!("{at}/"));
        for _ in 0..20 {
            t.step();
        }
        assert!(t.b.reading().is_none(), "nobody has asked");
        t.b.read_aloud(true);
        t.part("Tab", "one");
        t.part("Button", "Reload");
        t.part("TextField", "127.0.0.1");
        t.part("Heading", "News");
        t.wants("Button", "Do it", Touch::Press);
        t.until("the click", |t| t.b.title() == "Done");
        t.part("Button", "Done");
        t.wants("TextField", "Name", Touch::Focus);
        t.until("the focus", |t| t.b.title() == "typing" && t.b.reading().unwrap().focused().is_some_and(|f| f.1.name == "Name"));
        // The page and its texts are somewhere, and a field can be filled.
        let update = t.b.reading().unwrap().clone().update();
        let bounds = |role: Role| update.nodes.iter().find(|n| n.1.role() == role).unwrap().1.bounds().unwrap();
        let page = bounds(Role::RootWebArea);
        assert_eq!((page.x0, page.y0, page.x1, page.y1), (0.0, f64::from(HEIGHT), f64::from(SIZE.0), f64::from(SIZE.1)));
        for (id, node) in &update.nodes {
            if node.role() == Role::Label {
                let r = node.bounds().unwrap();
                assert!(r.x1 - r.x0 > 1.0 && r.y1 - r.y0 > 1.0 && r.y0 >= page.y0, "{id:?} {node:?}");
            }
        }
        let field = t.part("TextField", "Name");
        assert!(update.nodes.iter().any(|n| n.0 .0 == field && n.1.supports_action(Action::SetValue)));
        t.b.reader_enters(field, "Ada", Instant::now());
        t.until("the text", |t| t.b.reading().unwrap().find("TextField", "Ada").is_some_and(|f| f.0 == field));
        t.wants("TextField", "Address", Touch::Press);
        t.until("the address", |t| t.b.reading().unwrap().focused().is_some_and(|f| f.1.name.starts_with("Address")));
        t.wants("Button", "New Tab", Touch::Press);
        t.until("a tab", |t| t.b.tab_count().0 == 2);
        // Into the first one again.
        t.wants("Tab", "typing", Touch::Press);
        t.until("the first tab", |t| t.b.title() == "typing");
        t.wants("Button", "Ask", Touch::Press);
        t.part("AlertDialog", "says");
        assert!(t.b.reading().unwrap().find("*", "Sure?").is_some());
        t.wants("Button", "OK", Touch::Press);
        t.until("the answer", |t| t.b.title() == "true");
        // What there is not.
        for id in [0, 77, u64::MAX, 1 << 32 | 0xffff_ffff] {
            t.b.reader_enters(id, "x", Instant::now());
            assert!(t.b.reader_wants(id, Touch::Press, Instant::now()));
        }
    });
}

#[test]
fn the_address_can_be_written() {
    let mut t = Bench::new(false);
    t.b.read_aloud(true);
    t.b.open_tab("about:newtab", false, Instant::now());
    let address = t.part("TextField", "");
    t.b.reader_enters(address, "example.test/a", Instant::now());
    t.until("the text", |t| t.b.reading().unwrap().focused().is_some_and(|f| f.1.value == "example.test/a"));
}

#[test]
fn a_part_of_a_tab_never_means_another_tab() {
    let (mut t, at) = (Bench::new(false), serve());
    t.b.read_aloud(true);
    t.open(&format!("{at}/"));
    for path in ["/spell", "/?last"] {
        t.b.open_tab(&format!("{at}{path}"), false, Instant::now());
        t.until("the tab", |t| t.b.complete() && !t.b.loading());
    }
    let (tab, close) = (t.part("Tab", "spell"), t.part("Button", "Close spell"));
    // One before it goes after it was read out.
    assert!(t.b.close_tab(0, Instant::now()));
    assert!(t.b.reader_wants(tab, Touch::Press, Instant::now()));
    assert_eq!(t.b.title(), "spell");
    assert!(t.b.reader_wants(close, Touch::Press, Instant::now()));
    assert_eq!((t.b.tab_count().0, t.b.title()), (1, "one"));
    // It is gone, and the last tab stays.
    assert!(t.b.reader_wants(close, Touch::Press, Instant::now()));
    assert_eq!(t.b.tab_count().0, 1);
}

struct Counts(usize);

impl TreeChangeHandler for Counts {
    fn node_added(&mut self, _: &NodeRef) {
        self.0 += 1;
    }
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
    fn node_removed(&mut self, _: &NodeRef) {}
}

/// `accesskit` ends the program if a tree is not one, so this goes through its own code.
#[test]
fn the_system_can_take_every_tree() {
    both(|t, at| {
        t.b.read_aloud(true);
        t.until("a first reading", |t| t.b.reading().is_some());
        let mut tree = Tree::new(t.b.take_reading().unwrap().update(), true);
        let mut counts = Counts(0);
        for (path, part) in [("/", "Do it"), ("/hostile", "1500"), ("/", "News")] {
            t.open(&format!("{at}{path}"));
            t.part("*", part);
            for y in [300.0, 0.0] {
                t.b.scroll_to(y, Instant::now());
                for _ in 0..40 {
                    t.step();
                    if let Some(reading) = t.b.take_reading() {
                        tree.update_and_process_changes(reading.update(), &mut counts);
                    }
                }
            }
        }
        assert!(counts.0 > 1000, "{} parts were told", counts.0);
    });
}

fn checker() -> Checker {
    // From another thread and late, as the system's.
    let wrong = |text: &str, found: WhenChecked| {
        let all = text.match_indices("wrod").map(|(i, w)| i..i + w.len()).collect();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            found(all);
        });
    };
    Checker { wrong: Rc::new(wrong), guesses: Rc::new(|_| vec!["word".into()]) }
}

#[test]
fn a_wrong_word_is_marked_and_can_be_replaced() {
    both(|t, at| {
        t.b.set_checker(Some(checker()));
        t.open(&format!("{at}/spell"));
        t.b.pointer_moved(20.0, HEIGHT + 20.0);
        t.b.pointer_pressed(Mods::default(), Instant::now());
        t.b.pointer_released(false, Instant::now());
        for c in "wrod is it".chars() {
            let key = Key::Text(c.into());
            t.b.key(&key, Mods::default(), Instant::now());
            t.b.key_up(&key, Mods::default());
        }
        t.until("the mark", |t| t.b.misspelled() == ["wrod"] && t.lines() > 10);
        t.b.pointer_moved(12.0, HEIGHT + 8.0);
        t.b.secondary(true, Mods::default(), Instant::now());
        t.b.secondary(false, Mods::default(), Instant::now());
        t.until("the menu", |t| t.b.menu().is_some());
        assert!(t.b.choose_menu("word", Instant::now()));
        t.until("the word", |t| t.b.title() == "word is it");
        t.until("no mark", |t| t.b.misspelled().is_empty() && t.lines() == 0);
    });
}

#[test]
fn what_can_be_pressed_says_so() {
    let mut t = Bench::new(false);
    t.b.read_aloud(true);
    t.b.open_tab("about:newtab", false, Instant::now());
    t.part("Button", "Back");
    let reading = t.b.reading().unwrap();
    assert!(reading.find("Button", "Back").unwrap().1.is(state::DISABLED));
    assert!(reading.find("Button", "Close").unwrap().1.is(state::PRESSABLE));
}

#[test]
fn selection_round_trips_through_the_page_and_services() {
    both(|t, at| {
        t.open(&format!("{at}/spell"));
        t.b.read_aloud(true);
        let id = t.part("TextArea", "");
        t.b.reader_enters(id, "Hello\nWelt", Instant::now());
        t.part("TextArea", "Welt");
        assert!(t.b.reader_wants(id, Touch::Select(6, 10), Instant::now()));
        t.until("selected second line", |t| t.b.service_selection().is_some_and(|(_, s)| s.text == "Welt"));
        t.until("the range in the tree", |t| t.b.reading().unwrap().focused().is_some_and(|(_, n)| n.selection == Some([6, 10])));
        let tree = Tree::new(t.b.reading().unwrap().update(), true);
        let field = tree.state().focus_in_tree();
        assert_eq!(field.document_start().forward_to_word_start().to_global_utf16_index(), 6);
        assert_eq!(field.line_range_from_index(1).unwrap().text(), "Welt");
        assert_eq!(field.text_selection().unwrap().text(), "Welt");
        let selected = t.b.service_selection().unwrap();
        t.b.service_replace(selected, "World".into(), Instant::now());
        t.part("TextArea", "World");
    });
}

#[test]
fn address_selection_in_both_languages() {
    for (language, name) in [("de-DE", "Adresse und Suche"), ("en-US", "Address and search")] {
        let mut t = Bench::with_language(false, vec![language.into()]);
        t.b.read_aloud(true);
        t.b.open_tab("about:newtab", false, Instant::now());
        let id = t.part("TextField", name);
        t.b.reader_enters(id, "grüße world", Instant::now());
        assert!(t.b.reader_wants(id, Touch::Select(5, 0), Instant::now()));
        let selected = t.b.service_selection().unwrap();
        assert_eq!(selected.1.text, "grüße");
        t.b.service_replace(selected, "hello".into(), Instant::now());
        t.part("TextField", "hello world");
    }
}
