//! Files and folders that the user chooses for a page to read and to change, with and without
//! page processes. The dialogs are those of the test, and so are the files.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_window::input::{parse_key, Mods};
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Chooser, FolderChooser, Options, Saver};

const SIZE: (u32, u32) = (700, 400);

const PAGE: &str = "<!doctype html><title>-</title><style>*{margin:0;border:0}button,input{display:block;width:200px;height:50px}</style>
<button id=o>open</button><button id=w>write</button><button id=s>save</button><button id=d>folder</button><input type=file webkitdirectory id=u>
<script>
let count = 0, file;
const say = (what) => document.title = `${++count} ${what}`;
const go = (f) => () => f().then(say, (e) => say(e.name));
const put = async (h, text) => { const w = await h.createWritable({ keepExistingData: true }); await w.seek((await h.getFile()).size); await w.write(text); await w.close(); return (await h.getFile()).text(); };
o.onclick = go(async () => { [file] = await showOpenFilePicker(); const f = await file.getFile(); return `${f.name} ${await f.text()} ${await file.queryPermission({ mode: 'readwrite' })}`; });
w.onclick = go(() => put(file, '+more'));
s.onclick = go(async () => put(await showSaveFilePicker({ suggestedName: '../new.txt' }), 'x'.repeat(1500000)).then((t) => t.length));
d.onclick = go(async () => { const dir = await showDirectoryPicker({ mode: 'readwrite' }); await dir.getFileHandle('made', { create: true }); const all = []; for await (const [n, h] of dir) all.push(n + h.kind[0]); return all.join(); });
u.onchange = () => say([...u.files].map((f) => f.webkitRelativePath).join());
if (location.pathname === '/early') go(() => showOpenFilePicker())();
</script>";

const OPEN: f32 = 25.0;
const WRITE: f32 = 75.0;
const SAVE: f32 = 125.0;
const FOLDER: f32 = 175.0;
const UPLOAD: f32 = 225.0;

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
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{PAGE}", PAGE.len());
        }
    });
    at
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
    dir: PathBuf,
    /// What the user chooses next.
    next: Arc<Mutex<PathBuf>>,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Bench {
    fn new(name: &str, page_processes: bool) -> Bench {
        let dir = std::env::temp_dir().join(format!("lean_window-files-{name}-{page_processes}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("in/deep")).unwrap();
        std::fs::write(dir.join("in/a.txt"), "one").unwrap();
        std::fs::write(dir.join("in/deep/b.txt"), "two").unwrap();
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let next = Arc::new(Mutex::new(dir.join("in/a.txt")));
        let (file, folder, new) = (next.clone(), dir.join("in"), dir.clone());
        let options = Options {
            page_processes,
            page_program: page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into()),
            chooser: Some(Chooser(Arc::new(move |_| vec![file.lock().unwrap().clone()]))),
            saver: Some(Saver(Arc::new(move |name| Some(new.join(name))))),
            folders: Some(FolderChooser(Arc::new(move |_| Some(folder.clone())))),
            windows: true,
            ..Options::default()
        };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake, dir, next }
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

    fn until(&mut self, what: &str, done: impl Fn(&Bench) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}, {:?}", self.b.title(), self.b.permission_question());
            self.step();
        }
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.step();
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

    fn asked(&mut self, at: &str, name: &str) {
        self.asked_for(&format!("{at} wants to change \u{201c}{name}\u{201d}"));
    }

    fn asked_for(&mut self, question: &str) {
        self.until(question, |t| t.b.permission_question().as_deref() == Some(question));
    }
}

#[test]
fn a_page_has_the_files_that_the_user_gives_it() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new("gives", page_processes);
        t.open(&format!("{at}/early"));
        t.titled("1 NotAllowedError");
        t.click(OPEN);
        t.titled("2 a.txt one prompt");
        // It is changed only after his yes, and for this page only.
        t.click(WRITE);
        t.asked(&at, "a.txt");
        assert!(t.b.answer_permission(false));
        t.titled("3 NotAllowedError");
        assert_eq!(std::fs::read_to_string(t.dir.join("in/a.txt")).unwrap(), "one");
        t.click(WRITE);
        t.asked(&at, "a.txt");
        assert!(t.b.answer_permission(true));
        t.titled("4 one+more");
        t.click(WRITE);
        t.titled("5 one+more+more");
        assert_eq!(std::fs::read_to_string(t.dir.join("in/a.txt")).unwrap(), "one+more+more");
        // The dialog to save has asked already. What is long goes in parts.
        t.click(SAVE);
        t.titled("6 1500000");
        assert_eq!(std::fs::metadata(t.dir.join("new.txt")).unwrap().len(), 1_500_000);
        t.click(FOLDER);
        t.asked_for(&format!("{at} wants to change and delete everything in the folder \u{201c}in\u{201d}"));
        assert!(t.b.answer_permission(true));
        t.titled("7 a.txtf,deepd,madef");
        t.click(UPLOAD);
        t.titled("8 in/a.txt,in/made,in/deep/b.txt");
        // Another page has nothing of that.
        t.open(&format!("{at}/other"));
        t.click(WRITE);
        t.titled("1 TypeError");
        assert_eq!(std::fs::read_dir(t.dir.join("in")).unwrap().count(), 3, "no file is left that was not written to its end");
    }
}

/// What a page has put into a database is there for the next page of the site, which gets to read
/// it when the user agrees.
#[test]
fn a_database_keeps_files_for_the_next_page() {
    const DATABASE: &str = "globalThis.db = (f) => new Promise((done, fail) => { const r = indexedDB.open('d'); r.onerror = () => fail(r.error); r.onupgradeneeded = () => r.result.createObjectStore('s');
        r.onsuccess = () => { const q = f(r.result.transaction('s', 'readwrite').objectStore('s')); q.onerror = () => fail(q.error); q.onsuccess = () => done(q.result); }; }); 0";
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new("keeps", page_processes);
        t.open(&format!("{at}/"));
        t.click(OPEN);
        t.titled("1 a.txt one prompt");
        t.b.eval(DATABASE);
        t.b.eval("db((s) => s.put(file, 1)).then(() => file.isSameEntry(file)).then(say, (e) => say(e.name)); 0");
        t.titled("2 true");
        t.open(&format!("{at}/next"));
        t.b.eval(DATABASE);
        t.b.eval("db((s) => s.get(1)).then(async (f) => { file = f; return f.name + ' ' + await f.queryPermission() + ' ' + await f.getFile().catch((e) => e.name); }).then(say, (e) => say(e.name)); 0");
        t.titled("1 a.txt prompt NotAllowedError");
        // Without a click nobody is asked.
        t.b.eval("w.onclick = go(async () => { const may = await file.requestPermission(); return may + ' ' + (may === 'granted' ? await (await file.getFile()).text() : ''); }); w.onclick(); 0");
        t.titled("2 NotAllowedError");
        t.click(WRITE);
        t.asked_for(&format!("{at} wants to read \u{201c}a.txt\u{201d}"));
        assert!(t.b.answer_permission(true));
        t.titled("3 granted one");
        // Another site has another database, and nothing of this.
        let other = serve();
        t.open(&format!("{other}/"));
        t.b.eval(DATABASE);
        t.b.eval("db((s) => s.get(1)).then((f) => say(String(f))); 0");
        t.titled("1 undefined");
    }
}

#[test]
fn files_go_along_to_another_window() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new("moves", page_processes);
        t.open(&format!("{at}/early"));
        t.open_beside(&format!("{at}/"));
        t.click(OPEN);
        t.titled("1 a.txt one prompt");
        t.click(WRITE);
        t.asked(&at, "a.txt");
        assert!(t.b.answer_permission(true));
        t.titled("2 one+more");
        t.b.eval("globalThis.first = file; first.createWritable().then(async (w) => { globalThis.begun = w; await w.write('under way'); say('begun'); }); 0");
        t.titled("3 begun");
        let old = t.move_tab();
        // What was begun there ends here.
        t.b.eval("begun.close().then(() => say('closed'), (e) => say(e.name)); 0");
        t.titled("4 closed");
        assert_eq!(std::fs::read_to_string(t.dir.join("in/a.txt")).unwrap(), "under way");
        // What is chosen here is not taken for what was chosen there.
        *t.next.lock().unwrap() = t.dir.join("in/deep/b.txt");
        t.click(OPEN);
        t.titled("5 b.txt two prompt");
        t.click(WRITE);
        t.asked(&at, "b.txt");
        assert!(t.b.answer_permission(true));
        t.titled("6 two+more");
        t.b.eval("put(first, '!').then(say, (e) => say(e.name)); 0");
        t.titled("7 under way!");
        assert_eq!(std::fs::read_to_string(t.dir.join("in/deep/b.txt")).unwrap(), "two+more");
        drop(old);
    }
}
