//! The caret in text that goes to the left, and in lines that go both ways.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_shell::session::{Arrived, Cancel, Command, Key, Mods, MouseKind, Navigation, PageSession, SessionOptions, Update};
use lean_shell::Viewport;

struct Page<'a> {
    s: PageSession<'a>,
    now: Instant,
    updates: Vec<Update>,
}

const TOOLS: &str = "<script>
    const f = document.querySelector('input,textarea'), e = document.querySelector('[contenteditable]');
    const at = () => String(f ? (f.selectionDirection === 'backward' ? f.selectionStart : f.selectionEnd) : getSelection().focusOffset);
    const put = (i) => { if (f) { f.focus(); f.setSelectionRange(i, i); } else { e.focus(); getSelection().collapse(e.firstChild, i); } };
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

    fn click(&mut self, x: f32, y: f32) {
        self.now += Duration::from_secs(1);
        self.mouse(MouseKind::Move, x, y);
        self.mouse(MouseKind::Down(0), x, y);
        self.mouse(MouseKind::Up(0), x, y);
    }

    fn key(&mut self, key: Key, shift: bool) {
        let mods = Mods { shift, ..Mods::default() };
        self.send(Command::Key { key: key.clone(), mods, down: true, paste: None });
        self.send(Command::Key { key, mods, down: false, paste: None });
    }

    /// Where the caret is after each of so many presses.
    fn walk(&mut self, key: Key, times: usize) -> Vec<String> {
        (0..times).map(|_| {
            self.key(key.clone(), false);
            self.eval("at()")
        }).collect()
    }

    fn caret(&mut self) -> f32 {
        self.s.overlay().caret.expect("a caret").x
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

/// Three letters that go to the left.
const LETTERS: &str = "\u{5d0}\u{5d1}\u{5d2}";
const PLAIN: &str = "width:200px;height:30px;border:0;padding:0;margin:0;font:16px sans-serif";

#[test]
fn a_field_that_is_read_to_the_left() {
    with(&format!("<input dir=rtl value={LETTERS} style='{PLAIN}'>"), |p| {
        p.eval("put(0)");
        let start = p.caret();
        assert!(start > 190.0, "{start}");
        assert_eq!(p.walk(Key::Left, 4), ["1", "2", "3", "3"]);
        assert!(p.caret() < start - 10.0);
        assert_eq!(p.walk(Key::Right, 4), ["2", "1", "0", "0"]);
        assert_eq!((p.walk(Key::End, 1), p.walk(Key::Home, 1)), (vec!["3".to_owned()], vec!["0".to_owned()]));
        // Beside the text, on the left and on the right.
        p.click(5.0, 15.0);
        assert_eq!(p.eval("at()"), "3");
        p.click(198.0, 15.0);
        assert_eq!(p.eval("at()"), "0");
        // What is selected ends on the left; without Shift the caret stays at the side of the key.
        p.key(Key::Left, true);
        p.key(Key::Left, true);
        assert_eq!(p.eval("f.selectionStart + ' ' + f.selectionEnd"), "0 2");
        let marks = p.s.overlay().selection;
        assert!(marks.len() == 1 && marks[0].width > 5.0 && marks[0].right() > 190.0, "{marks:?}");
        p.key(Key::Right, false);
        assert_eq!(p.eval("at()"), "0");
    });
}

#[test]
fn a_field_that_goes_both_ways() {
    with(&format!("<input value='abc {LETTERS} de' style='{PLAIN}'>"), |p| {
        p.eval("put(0)");
        assert_eq!(p.walk(Key::Right, 10), ["1", "2", "3", "6", "5", "4", "8", "9", "10", "10"]);
        p.eval("put(10)");
        assert_eq!(p.walk(Key::Left, 3), ["9", "8", "7"]);
        // From the middle of one piece to that of the other there are two marks.
        p.eval("f.setSelectionRange(1, 5)");
        assert_eq!(p.s.overlay().selection.len(), 2);
        assert_eq!((p.walk(Key::Home, 1), p.walk(Key::End, 1)), (vec!["0".to_owned()], vec!["10".to_owned()]));
    });
}

#[test]
fn an_editor_that_is_read_to_the_left() {
    with(&format!("<div contenteditable dir=rtl style='{PLAIN}'>{LETTERS}</div>"), |p| {
        p.eval("put(0); 0");
        let start = p.caret();
        assert!(start > 190.0, "{start}");
        assert_eq!(p.walk(Key::Left, 3), ["1", "2", "3"]);
        assert!(p.caret() < start - 10.0);
        assert_eq!(p.walk(Key::Right, 3), ["2", "1", "0"]);
        assert_eq!((p.walk(Key::End, 1), p.walk(Key::Home, 1)), (vec!["3".to_owned()], vec!["0".to_owned()]));
    });
}

#[test]
fn an_editor_that_goes_both_ways() {
    with(&format!("<div contenteditable style='{PLAIN}'>abc {LETTERS} de</div>"), |p| {
        p.eval("put(0); 0");
        assert_eq!(p.walk(Key::Right, 9), ["1", "2", "3", "4", "6", "5", "8", "9", "10"]);
    });
}

/// With a rule for `::selection` the page paints what is selected; else that is marked above it.
#[test]
fn selected_text_is_painted_as_the_page_says() {
    let rule = "<style>::selection{background:lime;color:red}</style>";
    for (style, styled) in [("", false), (rule, true), ("<style>i::selection{color:red}</style>", false)] {
        with(&format!("{style}<p style='margin:0'>one two three</p>"), |p| {
            let red = |p: &mut Page| {
                let area = lean_paint::Rect::new(0.0, 0.0, 600.0, 400.0);
                let list = p.s.paint(|l, fonts, _| l.display_list(fonts, area)).unwrap();
                list.text_runs().iter().filter(|r| (r.color.r, r.color.g) == (255, 0)).count()
            };
            let before = p.s.generation();
            p.mouse(MouseKind::Move, 2.0, 10.0);
            p.mouse(MouseKind::Down(0), 2.0, 10.0);
            p.mouse(MouseKind::Move, 60.0, 10.0);
            p.mouse(MouseKind::Up(0), 60.0, 10.0);
            assert_eq!(p.s.overlay().selection.is_empty(), styled, "{style}");
            assert_eq!((red(p) > 0, p.s.generation() != before), (styled, styled), "{style}");
            // It comes to rest, and goes with the selection.
            assert!(!p.s.is_dirty());
            p.click(300.0, 200.0);
            assert!(p.s.overlay().selection.is_empty() && red(p) == 0 && !p.s.is_dirty(), "{style}");
        });
    }
}

/// The same in fields, where the rule is that of the field.
#[test]
fn what_is_selected_in_a_field_is_painted_as_the_page_says() {
    for (style, styled) in [("", false), ("input::selection,textarea::selection{background:lime;color:red}", true), ("p::selection{color:red}", false)] {
        with(&format!("<style>{style}</style><input id=one value='one two'><textarea id=two>one\ntwo</textarea>"), |p| {
            let red = |p: &mut Page| {
                let area = lean_paint::Rect::new(0.0, 0.0, 600.0, 400.0);
                let list = p.s.paint(|l, fonts, _| l.display_list(fonts, area)).unwrap();
                list.text_runs().iter().filter(|r| (r.color.r, r.color.g) == (255, 0)).count()
            };
            for id in ["one", "two"] {
                p.eval(&format!("{id}.focus(); {id}.setSelectionRange(1, 6); 0"));
                assert_eq!(p.s.overlay().selection.is_empty(), styled, "{style} {id}");
                assert_eq!(red(p) > 0, styled, "{style} {id}");
                assert!(!p.s.is_dirty());
                p.eval(&format!("{id}.setSelectionRange(2, 2); 0"));
                assert!(p.s.overlay().selection.is_empty() && red(p) == 0, "{style} {id}");
            }
        });
    }
}

/// Editors put their marks around words with `execCommand`, so that the user can take that back.
#[test]
fn what_a_command_does_in_a_field_can_be_taken_back() {
    with("<textarea id=one></textarea><script>const seen = []; document.addEventListener('input', (e) => seen.push(e.inputType));</script>", |p| {
        p.eval("one.focus(); 0");
        "word".chars().for_each(|c| p.key(Key::Text(c.into()), false));
        assert_eq!(p.eval("one.setSelectionRange(0, 4); document.execCommand('insertText', false, '**word**') + one.value"), "true**word**");
        assert_eq!(p.eval("document.queryCommandEnabled('undo') + '|' + document.execCommand('undo')"), "true|true");
        assert_eq!(p.eval("one.value + '|' + seen.at(-1)"), "word|historyUndo");
        p.eval("document.execCommand('redo'); 0");
        assert_eq!(p.eval("one.value"), "**word**");
        let mods = Mods { meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
        for left in ["word", ""] {
            p.send(Command::Key { key: Key::Text("z".into()), mods, down: true, paste: None });
            assert_eq!(p.eval("one.value"), left);
        }
        p.eval("one.value = 'other'; one.readOnly = true; 0");
        assert_eq!(p.eval("document.execCommand('undo') + one.value"), "falseother");
    });
}

#[test]
fn typing_in_a_field_can_be_taken_back() {
    let html = "<input id=one><textarea id=two></textarea><input id=fixed value=a><script>const seen = [];
        document.addEventListener('beforeinput', (e) => { if (e.target.id === 'fixed' && e.inputType === 'historyUndo') e.preventDefault(); });
        document.addEventListener('input', (e) => seen.push(e.inputType));</script>";
    with(html, |p| {
        let turn = |p: &mut Page, shift: bool| {
            let mods = Mods { shift, meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
            p.send(Command::Key { key: Key::Text("z".into()), mods, down: true, paste: None });
        };
        for id in ["one", "two"] {
            p.eval(&format!("{id}.focus(); 0"));
            for c in ["a", "b", "c"] {
                p.key(Key::Text(c.into()), false);
            }
            p.key(Key::Backspace, false);
            assert_eq!(p.eval(&format!("{id}.value")), "ab");
            turn(p, false);
            assert_eq!(p.eval(&format!("{id}.value")), "abc");
        }
        assert_eq!(p.eval("seen.slice(-2).join()"), "deleteContentBackward,historyUndo");
        // The first field still knows what was typed there.
        p.eval("one.focus(); 0");
        turn(p, false);
        assert_eq!(p.eval("one.value + '|' + two.value"), "|abc");
        turn(p, true);
        assert_eq!(p.eval("one.value + '|' + seen.at(-1)"), "abc|historyRedo");
        // What a script has put there is not ours to change.
        p.eval("one.value = 'other'; 0");
        turn(p, false);
        assert_eq!(p.eval("one.value"), "other");
        p.eval("fixed.focus(); fixed.setSelectionRange(1, 1); 0");
        p.key(Key::Text("b".into()), false);
        turn(p, false);
        assert_eq!(p.eval("fixed.value"), "ab");
    });
}

#[test]
fn of_a_password_nothing_can_be_taken_back() {
    with("<input id=one><input id=two><input id=three type=password>", |p| {
        let turn = |p: &mut Page| {
            let mods = Mods { meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
            p.send(Command::Key { key: Key::Text("z".into()), mods, down: true, paste: None });
        };
        let write = |p: &mut Page, text: &str| text.chars().for_each(|c| p.key(Key::Text(c.into()), false));
        // Neither while it has the focus, nor in one that was left.
        p.eval("one.focus(); 0");
        write(p, "ab");
        p.eval("two.focus(); 0");
        write(p, "cd");
        p.eval("one.type = two.type = 'password'; 0");
        turn(p);
        write(p, "e");
        turn(p);
        assert_eq!(p.eval("two.value"), "cde");
        p.eval("one.focus(); 0");
        turn(p);
        assert_eq!(p.eval("one.value"), "ab");
        // Shown again it still knows nothing of that, but of what comes then.
        p.eval("two.focus(); two.type = 'text'; 0");
        turn(p);
        assert_eq!(p.eval("two.value"), "cde");
        write(p, "f");
        turn(p);
        assert_eq!(p.eval("two.value"), "cde");
        p.eval("three.focus(); 0");
        write(p, "g");
        turn(p);
        assert_eq!(p.eval("three.value"), "g");
    });
}
