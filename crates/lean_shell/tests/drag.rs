//! Drag and drop, as the browser and a page tell each other about it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_ipc::drag::{Drag, Start, Step, COPY, LINK, MOVE, UNSAID};
use lean_net::Client;
use lean_shell::session::{Arrived, Cancel, Command, Mods, MouseKind, Navigation, PageSession, PickedFile, SessionOptions, Update};
use lean_shell::Viewport;

const ANY: u8 = UNSAID | COPY | LINK | MOVE;

struct Page<'a> {
    s: PageSession<'a>,
    now: Instant,
    updates: Vec<Update>,
}

const TOOLS: &str = "<script>
    const said = [], $ = (id) => document.getElementById(id);
    const log = () => said.splice(0).join(',');
    const hear = (id, ...types) => types.forEach((t) => $(id).addEventListener(t, (e) => { if (e.target.id === id) said.push(`${id}:${t}`); }));
    </script>";

fn with(html: &str, f: impl FnOnce(&mut Page)) {
    let client = Arc::new(Client::new(Default::default()));
    let html = format!("<!doctype html><style>body {{ margin: 0; font: 16px/20px sans-serif }} div {{ height: 40px }}</style>{html}{TOOLS}");
    let coded: String = html.bytes().map(|b| format!("%{b:02x}")).collect();
    let mut options = SessionOptions::default();
    options.load.viewport = Viewport { width: 600.0, height: 400.0, device_pixel_ratio: 1.0 };
    let to = Navigation::to(format!("data:text/html;charset=utf-8,{coded}"));
    let mut arrived = Arrived::fetch(&client, &to, options).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut page = Page { s, now: Instant::now(), updates: Vec::new() };
    page.settle();
    f(&mut page);
}

fn text(words: &str) -> Vec<(String, String)> {
    vec![("text/plain".into(), words.into())]
}

impl Page<'_> {
    fn settle(&mut self) {
        self.now = self.now.max(Instant::now());
        for _ in 0..20 {
            if self.s.wake_at(self.now).is_some_and(|t| t <= self.now) {
                self.s.run(self.now);
            }
            self.s.animate();
            self.s.refresh();
        }
        self.updates.extend(self.s.take_updates());
    }

    fn send(&mut self, c: Command) {
        self.s.command(c, self.now);
        self.settle();
    }

    fn mouse(&mut self, kind: MouseKind, x: f32, y: f32) {
        self.send(Command::Mouse { kind, point: (x, y), mods: Mods::default() });
    }

    /// Presses here and moves a little. Returns what the browser hears of it.
    fn pull(&mut self, x: f32, y: f32) -> Option<Start> {
        self.now += Duration::from_secs(1);
        self.updates.clear();
        self.mouse(MouseKind::Move, x, y);
        self.mouse(MouseKind::Down(0), x, y);
        self.mouse(MouseKind::Move, x + 1.0, y);
        assert!(!self.updates.iter().any(|u| matches!(u, Update::Drag(_))), "too early");
        self.mouse(MouseKind::Move, x + 9.0, y);
        self.updates.iter().find_map(|u| if let Update::Drag(s) = u { Some((**s).clone()) } else { None })
    }

    /// Something happens to a drag. Returns what the page would do, or has done.
    fn drag(&mut self, step: Step, x: f32, y: f32, allowed: u8, items: Vec<(String, String)>, files: Vec<PickedFile>) -> Option<(u8, bool)> {
        self.updates.clear();
        let kinds = files.iter().map(|f| f.kind().to_owned()).collect();
        let drag = Drag { step, point: (x, y), allowed, effect: 0, items, kinds };
        let files = if step == Step::Drop { files } else { Vec::new() };
        self.send(Command::Drag { drag: Box::new(drag), mods: Mods::default(), files });
        self.updates.iter().rev().find_map(|u| if let Update::DragTold { effect, dropped } = u { Some((*effect, *dropped)) } else { None })
    }

    /// Over a place and dropped there.
    fn drop_at(&mut self, x: f32, y: f32, allowed: u8, items: Vec<(String, String)>) -> Option<(u8, bool)> {
        self.drag(Step::Over, x, y, allowed, items.clone(), Vec::new());
        self.drag(Step::Drop, x, y, allowed, items, Vec::new())
    }

    fn eval(&mut self, js: &str) -> String {
        self.send(Command::Eval(js.into()));
        let at = self.updates.iter().rposition(|u| matches!(u, Update::Evaluated(_))).unwrap();
        match self.updates.remove(at) {
            Update::Evaluated(Ok(v)) => v,
            Update::Evaluated(Err(e)) => panic!("{js}: {e}"),
            _ => unreachable!(),
        }
    }
}

#[test]
fn an_element_is_dragged_onto_another() {
    with("<div id=a draggable=true>one</div><div id=b>two</div><div id=c>three</div>", |p| {
        p.eval(
            "hear('a', 'dragstart', 'drag', 'dragend', 'mousemove', 'pointercancel', 'mouseup', 'click');
             hear('b', 'dragenter', 'dragover', 'dragleave', 'drop'); hear('c', 'dragenter', 'dragleave', 'drop');
             $('a').addEventListener('dragstart', (e) => { e.dataTransfer.setData('x/own', 'secret'); e.dataTransfer.effectAllowed = 'copyMove'; });
             $('b').addEventListener('dragover', (e) => { said.push(e.dataTransfer.types.join('+') + '=' + e.dataTransfer.getData('x/own')); e.dataTransfer.dropEffect = 'move'; e.preventDefault(); });
             $('b').addEventListener('drop', (e) => { said.push(e.dataTransfer.getData('x/own')); e.preventDefault(); });
             $('a').addEventListener('dragend', (e) => said.push(e.dataTransfer.dropEffect)); 0",
        );
        let start = p.pull(5.0, 5.0).expect("it begins");
        assert_eq!((start.allowed, start.label.as_str()), (COPY | MOVE, "one"));
        assert_eq!(start.items, [("x/own".to_owned(), "secret".to_owned())]);
        assert_eq!(start.image.map(|i| (i[0], i[1], i[3])), Some((5.0, 5.0, 40.0)));
        assert_eq!(p.eval("log()"), "a:mousemove,a:mousemove,a:mousemove,a:dragstart,a:pointercancel");
        // Script gets nothing of it before the drop, even if the browser had said it.
        assert_eq!(p.drag(Step::Over, 5.0, 45.0, start.allowed, start.items.clone(), Vec::new()), Some((MOVE, false)));
        assert_eq!(p.eval("log()"), "b:dragenter,b:dragover,x/own=");
        assert_eq!(p.drag(Step::Over, 5.0, 85.0, start.allowed, start.items.clone(), Vec::new()), Some((0, false)));
        assert_eq!(p.eval("log()"), "c:dragenter,b:dragleave");
        // Where nobody takes it, nobody gets it.
        assert_eq!(p.drag(Step::Drop, 5.0, 85.0, start.allowed, start.items.clone(), Vec::new()), Some((0, true)));
        assert_eq!(p.eval("log()"), "c:dragleave");
        assert_eq!(p.drop_at(5.0, 45.0, start.allowed, start.items), Some((MOVE, true)));
        assert_eq!(p.eval("log()"), "b:dragenter,b:dragover,x/own=,b:drop,secret");
        let end = Drag { step: Step::End, effect: MOVE, allowed: start.allowed, ..Drag::default() };
        p.send(Command::Drag { drag: Box::new(end), mods: Mods::default(), files: Vec::new() });
        assert_eq!(p.eval("log()"), "a:dragend,move");
    });
}

#[test]
fn script_can_keep_it_from_beginning() {
    with("<div id=a draggable=true>one</div><div id=b draggable=false>two</div>", |p| {
        p.eval("$('a').addEventListener('dragstart', (e) => e.preventDefault()); 0");
        assert_eq!(p.pull(5.0, 5.0), None);
        p.mouse(MouseKind::Up(0), 14.0, 5.0);
        assert_eq!(p.pull(5.0, 45.0), None);
    });
}

#[test]
fn links_and_text_can_be_dragged() {
    with("<div><a id=a href='http://a.test/x?a&b'>one two</a></div><div id=t>three four</div>", |p| {
        let start = p.pull(5.0, 5.0).expect("a link");
        let of = |kind: &str| start.items.iter().find(|i| i.0 == kind).map(|i| i.1.as_str());
        assert_eq!((of("text/uri-list"), of("text/plain")), (Some("http://a.test/x?a&b"), Some("http://a.test/x?a&b")));
        assert_eq!(of("text/html"), Some("<a href=\"http://a.test/x?a&amp;b\">one two</a>"));
        assert_eq!((start.allowed, start.label.as_str()), (ANY, "one two"));
        p.drag(Step::End, 0.0, 0.0, 0, Vec::new(), Vec::new());
        // Text only once it is selected. That is over with a click on it.
        assert_eq!(p.pull(1.0, 45.0), None);
        p.mouse(MouseKind::Move, 60.0, 45.0);
        p.mouse(MouseKind::Up(0), 60.0, 45.0);
        let start = p.pull(5.0, 45.0).expect("text");
        assert!(start.items[0].1.starts_with("three"), "{:?}", start.items);
        p.drag(Step::End, 0.0, 0.0, 0, Vec::new(), Vec::new());
        p.now += Duration::from_secs(1);
        p.mouse(MouseKind::Down(0), 5.0, 45.0);
        p.mouse(MouseKind::Up(0), 5.0, 45.0);
        assert_eq!(p.pull(5.0, 45.0), None);
    });
}

#[test]
fn text_goes_into_fields() {
    with("<div><input id=i value=ab style='width:200px'></div><div><input id=r readonly value=x></div><div><input id=p type=password value=secret></div>", |p| {
        p.eval("$('i').addEventListener('input', (e) => said.push(e.inputType, e.data)); 0");
        assert_eq!(p.drop_at(190.0, 10.0, ANY, text("c\nd")), Some((COPY, true)));
        assert_eq!(p.eval("$('i').value + ' ' + log()"), "abcd insertFromDrop,c\nd");
        assert_eq!(p.drop_at(20.0, 50.0, ANY, text("c")), Some((0, true)), "it cannot be changed");
        assert_eq!(p.drop_at(20.0, 10.0, ANY, vec![("x/y".into(), "c".into())]), Some((0, true)));
        // What script prevents does not happen.
        p.eval("$('i').addEventListener('drop', (e) => e.preventDefault()); 0");
        p.drop_at(190.0, 10.0, ANY, text("e"));
        assert_eq!(p.eval("$('i').value"), "abcd");
        p.eval("$('p').focus(); $('p').select(); 0");
        assert_eq!(p.pull(10.0, 90.0), None, "a password stays where it is");
    });
}

#[test]
fn text_moves_within_its_field() {
    with("<div><input id=i value='one two' style='width:200px;font:16px monospace;border:0;padding:0'></div>", |p| {
        p.eval("$('i').focus(); $('i').setSelectionRange(0, 4); 0");
        let start = p.pull(5.0, 10.0).expect("text");
        assert_eq!(start.items, text("one "));
        assert_eq!(p.drop_at(190.0, 10.0, start.allowed, start.items), Some((MOVE, true)));
        p.drag(Step::End, 0.0, 0.0, 0, Vec::new(), Vec::new());
        assert_eq!(p.eval("$('i').value + '|' + $('i').selectionStart"), "twoone |3");
    });
}

#[test]
fn text_moves_within_an_editor() {
    with("<p id=e contenteditable style='margin:0;height:300px'>one <b>two</b> three</p>", |p| {
        p.eval("$('e').focus(); getSelection().setBaseAndExtent($('e').firstChild, 0, $('e').firstChild, 4); $('e').addEventListener('input', (e) => said.push(e.inputType)); 0");
        let start = p.pull(5.0, 10.0).expect("text");
        assert_eq!(p.drop_at(590.0, 10.0, start.allowed, start.items), Some((MOVE, true)));
        p.drag(Step::End, 0.0, 0.0, 0, Vec::new(), Vec::new());
        assert_eq!(p.eval("$('e').textContent.trim().replace(/\\s+/g, ' ') + '|' + log()"), "two threeone|deleteByDrag,insertFromDrop");
        // From elsewhere it is copied, and does no harm.
        let rich = vec![("text/plain".into(), "x".into()), ("text/html".into(), "<i onclick=y()>x</i><script>z()</script>".into())];
        assert_eq!(p.drop_at(590.0, 10.0, ANY, rich), Some((COPY, true)));
        assert_eq!(p.eval("$('e').querySelector('i').outerHTML + document.querySelectorAll('#e script').length"), "<i>x</i>0");
    });
}

/// What is dragged from elsewhere takes nothing away here, whatever may be done with it.
#[test]
fn a_move_from_elsewhere_keeps_what_is_selected() {
    with("<div id=a draggable=true>one</div><div><input id=i value='one two' style='width:200px'></div><p id=e contenteditable style='margin:0'>three four</p>", |p| {
        p.eval("$('a').addEventListener('dragstart', (e) => { e.dataTransfer.setData('text/plain', 'x'); e.dataTransfer.effectAllowed = 'move'; }); $('i').focus(); $('i').setSelectionRange(0, 4); 0");
        let start = p.pull(5.0, 5.0).expect("it begins");
        assert_eq!(start.allowed, MOVE);
        assert_eq!(p.drop_at(190.0, 50.0, start.allowed, start.items), Some((MOVE, true)));
        assert_eq!(p.eval("$('i').value"), "one twox");
        p.drag(Step::End, 0.0, 0.0, 0, Vec::new(), Vec::new());
        p.eval("$('e').focus(); getSelection().setBaseAndExtent($('e').firstChild, 0, $('e').firstChild, 6); 0");
        assert_eq!(p.drop_at(590.0, 90.0, MOVE, text("y")), Some((MOVE, true)));
        assert_eq!(p.eval("$('e').textContent"), "three foury");
    });
}

/// Script that hears of the focus leads it to another editor.
#[test]
fn nothing_is_put_where_it_was_not_dropped() {
    with("<p id=e contenteditable style='margin:0;height:40px'>one</p><p id=f contenteditable style='margin:0;height:40px'>two</p>", |p| {
        p.eval("$('e').addEventListener('focus', () => $('f').focus()); 0");
        assert_eq!(p.drop_at(590.0, 5.0, ANY, text("x")), Some((0, true)));
        assert_eq!(p.eval("$('e').textContent + ' ' + $('f').textContent"), "one two");
    });
}

#[test]
fn files_have_names_only_after_the_drop() {
    let dir = std::env::temp_dir().join(format!("lean_shell-drag-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.txt");
    std::fs::write(&path, "hello").unwrap();
    let files = || vec![PickedFile::new(path.clone())];
    with("<div id=a>here</div><div><input id=f type=file></div>", |p| {
        p.eval(
            "const look = (e) => { const t = e.dataTransfer; said.push(e.type, t.types.join(), t.files.length, t.items[0].kind, t.items[0].getAsFile()?.name); e.preventDefault(); };
             $('a').addEventListener('dragover', look);
             $('a').addEventListener('drop', (e) => { look(e); const f = e.dataTransfer.files[0]; e.dataTransfer.items[0].webkitGetAsEntry().file((g) => said.push(g === f)); f.text().then((t) => said.push(t)); }); 0",
        );
        assert_eq!(p.drag(Step::Over, 5.0, 5.0, COPY, Vec::new(), files()), Some((COPY, false)));
        assert_eq!(p.eval("log()"), "dragover,Files,0,file,");
        assert_eq!(p.drag(Step::Drop, 5.0, 5.0, COPY, Vec::new(), files()), Some((COPY, true)));
        p.settle();
        assert_eq!(p.eval("said.sort().join() + log().length * 0"), "1,Files,a.txt,drop,file,hello,true0");
        // A control for files takes them by itself.
        p.eval("$('f').addEventListener('change', () => said.push($('f').files[0].name)); 0");
        assert_eq!(p.drag(Step::Over, 20.0, 50.0, COPY, Vec::new(), files()), Some((COPY, false)));
        assert_eq!(p.drag(Step::Drop, 20.0, 50.0, COPY, Vec::new(), files()), Some((COPY, true)));
        assert_eq!(p.eval("log()"), "a.txt");
    });
}

/// A document in a frame hears only of what is over it, where that is in it. What is dropped
/// beside it, it never gets.
#[test]
fn a_frame_gets_what_is_dropped_there() {
    let inner = "<body style='margin:0;height:80px'><script>addEventListener('dragover', (e) => { e.preventDefault(); parent.postMessage('over ' + e.clientX + e.dataTransfer.getData('text'), '*'); }); addEventListener('drop', (e) => { parent.postMessage('drop ' + e.dataTransfer.getData('text'), '*'); });</script>";
    with(&format!("<div id=a>one</div><iframe style='border:0;width:200px;height:80px' srcdoc=\"{inner}\"></iframe>"), |p| {
        p.eval("addEventListener('message', (e) => said.push(e.data)); 0");
        let wait = |p: &mut Page| {
            for _ in 0..50 {
                std::thread::sleep(Duration::from_millis(10));
                p.settle();
            }
        };
        wait(p);
        p.drag(Step::Over, 7.0, 45.0, ANY, text("x"), Vec::new());
        wait(p);
        assert_eq!(p.eval("log()"), "over 7");
        assert!(p.updates.iter().any(|u| *u == Update::DragTold { effect: COPY, dropped: false }));
        p.drag(Step::Drop, 7.0, 45.0, ANY, text("x"), Vec::new());
        wait(p);
        assert_eq!(p.eval("log()"), "drop x");
        p.drop_at(7.0, 5.0, ANY, text("x"));
        wait(p);
        assert_eq!(p.eval("log()"), "");
    });
}
