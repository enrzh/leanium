//! Typing into pages that can be edited: `contenteditable` and `designMode`.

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

/// Notes the events of an editor, and shows its markup with the caret as `|`.
const TOOLS: &str = "<script>
    const said = [], e = document.querySelector('[contenteditable]') ?? document.body;
    for (const type of ['beforeinput', 'input', 'compositionstart', 'compositionupdate', 'compositionend'])
        e.addEventListener(type, (v) => said.push([type, v.inputType, v.data].filter((x) => x != null).join(' ')));
    const log = () => said.splice(0).join(',');
    const show = () => {
        const s = getSelection(), c = e.cloneNode(true);
        const way = [];
        for (let n = s.focusNode; n !== e; n = n.parentNode) way.unshift([...n.parentNode.childNodes].indexOf(n));
        let n = c;
        for (const i of way) n = n.childNodes[i];
        if (n.nodeType === 3) n.insertData(s.focusOffset, '|');
        else n.insertBefore(document.createTextNode('|'), n.childNodes[s.focusOffset] ?? null);
        return c.innerHTML;
    };</script>";

fn with(html: &str, f: impl FnOnce(&mut Page)) {
    let client = Arc::new(Client::new(Default::default()));
    let html = format!("<!doctype html><style>body, p {{ margin: 0; font: 16px/20px sans-serif }}</style>{html}");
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

/// An editor with this in it, clicked at its first line.
fn editor(inside: &str, f: impl FnOnce(&mut Page)) {
    with(&format!("<div contenteditable style='height:300px'>{inside}</div>{TOOLS}"), |p| {
        p.click(1.0, 10.0);
        p.eval("log()");
        f(p);
    });
}

const WORD: Mods = Mods { alt: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), shift: false, meta: false };
const MAIN: Mods = Mods { meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), shift: false, alt: false };
const SHIFT: Mods = Mods { shift: true, meta: false, ctrl: false, alt: false };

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

    fn paste(&mut self, mods: Mods, text: &str) {
        self.send(Command::Key { key: Key::Text("v".into()), mods, down: true, paste: Some(text.into()) });
    }

    fn paste_rich(&mut self, mods: Mods, text: &str, html: &str) {
        self.send(Command::Paste {
            key: Key::Text("v".into()),
            mods,
            text: text.into(),
            html: html.into(),
            files: Vec::new(),
        });
    }

    /// What was copied since the last time: text, and markup if there is any.
    fn copied(&mut self) -> Option<(String, String)> {
        let copied = self.updates.iter().rev().find_map(|u| match u {
            Update::Copied(both) => Some((**both).clone()),
            Update::Clipboard(text) => Some((text.clone(), String::new())),
            _ => None,
        });
        self.updates.clear();
        copied
    }

    fn key(&mut self, key: Key, mods: Mods) {
        self.send(Command::Key { key: key.clone(), mods, down: true, paste: None });
        self.send(Command::Key { key, mods, down: false, paste: None });
    }

    fn letter(&mut self, letter: &str, mods: Mods) {
        self.key(Key::Text(letter.into()), mods);
    }

    fn write(&mut self, text: &str) {
        for c in text.chars() {
            self.letter(&c.to_string(), Mods::default());
        }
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

    #[track_caller]
    fn shows(&mut self, want: &str) {
        assert_eq!(self.eval("show()"), want);
    }
}

#[test]
fn mail_is_written() {
    editor("<div><br></div>", |p| {
        p.write("Hi");
        p.shows("<div>Hi|</div>");
        assert_eq!(p.eval("log()"), "beforeinput insertText H,input insertText H,beforeinput insertText i,input insertText i");
        p.key(Key::Enter, Mods::default());
        assert_eq!(p.eval("log()"), "beforeinput insertParagraph,input insertParagraph");
        p.write("you");
        p.key(Key::Enter, SHIFT);
        p.write("x");
        p.shows("<div>Hi</div><div>you<br>x|</div>");
        for _ in 0..3 {
            p.key(Key::Backspace, WORD);
        }
        assert!(p.eval("e.textContent").starts_with("Hi"));
        p.key(Key::Backspace, MAIN);
        assert!(p.s.overlay().caret.is_some());
    });
}

#[test]
fn spaces_are_seen() {
    editor("a", |p| {
        p.key(Key::End, Mods::default());
        p.write("  b");
        assert_eq!(p.eval("e.textContent.replaceAll('\\u00a0', '_')").len(), 4);
        assert!(p.eval("e.innerHTML").contains("&nbsp;"));
    });
}

#[test]
fn pages_without_scripts_are_edited_too() {
    with("<div contenteditable style='height:100px'>word</div>", |p| {
        p.click(1.0, 10.0);
        p.key(Key::End, Mods::default());
        let before = p.s.overlay().caret.expect("a caret");
        p.write("s");
        let after = p.s.overlay().caret.expect("a caret");
        assert!(after.x > before.x, "{before:?} {after:?}");
        p.letter("z", MAIN);
        assert_eq!(p.s.overlay().caret.map(|r| r.x), Some(before.x));
    });
}

#[test]
fn the_caret_moves() {
    editor("<p>one two</p><p><br></p><p>three</p>", |p| {
        assert!(p.s.overlay().caret.is_some());
        p.key(Key::Right, WORD);
        p.shows("<p>one| two</p><p><br></p><p>three</p>");
        p.key(Key::End, Mods::default());
        p.shows("<p>one two|</p><p><br></p><p>three</p>");
        let top = p.s.overlay().caret.unwrap();
        p.key(Key::Down, Mods::default());
        p.shows("<p>one two</p><p>|<br></p><p>three</p>");
        let empty = p.s.overlay().caret.unwrap();
        assert!(empty.y > top.y && empty.x < top.x, "{top:?} {empty:?}");
        // The column is kept over the empty line.
        p.key(Key::Down, Mods::default());
        p.shows("<p>one two</p><p><br></p><p>three|</p>");
        p.key(Key::Up, Mods::default());
        p.key(Key::Up, Mods::default());
        p.shows("<p>one two|</p><p><br></p><p>three</p>");
        p.key(Key::Left, SHIFT);
        p.key(Key::Left, SHIFT);
        assert_eq!(p.eval("getSelection().toString()"), "wo");
        assert!(!p.s.overlay().selection.is_empty());
        p.write("X");
        p.shows("<p>one tX|</p><p><br></p><p>three</p>");
        // By a click into the empty line.
        let y = p.eval("const r = e.children[1].getBoundingClientRect(); r.y + r.height / 2").parse().unwrap();
        p.click(50.0, y);
        p.write("Y");
        p.shows("<p>one tX</p><p>Y|</p><p>three</p>");
    });
}

#[test]
fn the_pointer_selects() {
    editor("one two", |p| {
        // Not the second one of a double click, which would select words.
        p.now += Duration::from_secs(1);
        p.mouse(MouseKind::Down(0), 1.0, 10.0);
        p.mouse(MouseKind::Move, 500.0, 10.0);
        p.mouse(MouseKind::Up(0), 500.0, 10.0);
        assert_eq!(p.eval("getSelection().toString()"), "one two");
        p.key(Key::Backspace, Mods::default());
        assert_eq!(p.eval("e.textContent"), "");
        p.write("z");
        assert_eq!(p.eval("e.textContent"), "z");
    });
}

/// As editors do that keep a document of their own.
#[test]
fn script_that_does_it_itself() {
    editor("<p>ab</p>", |p| {
        p.eval("globalThis.ranges = ''; e.addEventListener('beforeinput', (v) => {
            const r = v.getTargetRanges()[0];
            ranges = r.startOffset + '-' + r.endOffset;
            v.preventDefault();
            if (v.inputType !== 'insertText') return;
            const p = document.createElement('p');
            p.textContent = '[' + v.data + ']';
            e.replaceChildren(p);
            getSelection().collapse(p.firstChild, 2);
        }); 0");
        p.write("c");
        p.shows("<p>[c|]</p>");
        assert_eq!(p.eval("log()"), "beforeinput insertText c");
        p.key(Key::Backspace, Mods::default());
        assert_eq!(p.eval("ranges"), "1-2");
        p.shows("<p>[c|]</p>");
    });
}

/// As editors do that let the browser change the text and read it with an observer.
#[test]
fn script_that_looks_on() {
    editor("<p>ab</p>", |p| {
        p.eval("globalThis.seen = []; new MutationObserver((all) => seen.push(...all.map((m) => m.type)))
            .observe(e, { characterData: true, childList: true, subtree: true }); 0");
        p.write("c");
        assert_eq!(p.eval("seen.join()"), "characterData");
        p.shows("<p>c|ab</p>");
    });
}

#[test]
fn script_in_an_event_may_take_everything_away() {
    for what in ["e.remove()", "e.contentEditable = 'false'", "e.replaceChildren()", "getSelection().removeAllRanges()", "e.blur()", "document.body.replaceChildren()"] {
        for event in ["keydown", "beforeinput", "input", "selectionchange"] {
            editor("<p>ab</p><p>cd</p>", |p| {
                p.eval(&format!("document.addEventListener('{event}', () => {{ {what}; }}, true); 0"));
                p.write("x");
                p.key(Key::Enter, Mods::default());
                p.key(Key::Backspace, Mods::default());
                p.letter("z", MAIN);
                p.s.overlay();
            });
        }
    }
}

#[test]
fn what_cannot_be_edited_stays() {
    editor("a<span contenteditable=false>BB</span>c", |p| {
        p.key(Key::End, Mods::default());
        p.key(Key::Left, Mods::default());
        p.key(Key::Left, Mods::default());
        p.write("x");
        assert_eq!(p.eval("e.innerHTML"), "ax<span contenteditable=\"false\">BB</span>c");
        p.key(Key::Delete, Mods::default());
        assert_eq!(p.eval("e.innerHTML"), "axc");
    });
}

#[test]
fn an_input_method_composes() {
    editor("<p>a</p>", |p| {
        let send = |p: &mut Page, text: &str, done| p.send(Command::Compose { text: text.into(), caret: None, done, acts: true });
        p.key(Key::End, Mods::default());
        send(p, "n", false);
        send(p, "ni", false);
        p.shows("<p>ani|</p>");
        assert_eq!(p.s.overlay().composed.len(), 1);
        send(p, "\u{4f60}", true);
        p.shows("<p>a\u{4f60}|</p>");
        assert!(p.s.overlay().composed.is_empty());
        let log = p.eval("log()");
        assert!(log.starts_with("compositionstart ,beforeinput insertCompositionText n,compositionupdate n,input insertCompositionText n"), "{log}");
        assert!(log.ends_with("compositionend \u{4f60}"), "{log}");
        p.letter("z", MAIN);
        p.shows("<p>a|</p>");
    });
}

#[test]
fn the_clipboard() {
    editor("<p>one <b>two</b></p>", |p| {
        p.letter("a", MAIN);
        p.updates.clear();
        p.letter("c", MAIN);
        let both = p.updates.iter().find_map(|u| match u {
            Update::Copied(both) => Some(both.clone()),
            _ => None,
        });
        let both = both.expect("markup");
        assert!(both.0.trim() == "one two" && both.1.contains("<b>two</b>"), "{both:?}");
        p.letter("x", MAIN);
        assert_eq!(p.eval("e.textContent"), "");
        assert!(p.eval("log()").ends_with("beforeinput deleteByCut,input deleteByCut"));
        let html = "<b onclick='evil()'>fat</b><script>evil()</script><img src=x onerror='evil()'><a href='javascript:evil()'>l</a>";
        p.paste_rich(MAIN, "fat", html);
        let now = p.eval("e.innerHTML");
        assert!(now.contains("<b>fat</b>") && !now.contains("evil"), "{now}");
        assert_eq!(p.eval("log()"), "beforeinput insertFromPaste,input insertFromPaste");
        // With Shift it is text, and what was sent for one key is not for the next.
        p.letter("a", MAIN);
        p.paste_rich(Mods { shift: true, ..MAIN }, "yes", "<i>no</i>");
        p.paste(MAIN, "too");
        assert_eq!(p.eval("e.textContent + e.querySelectorAll('i').length"), "yestoo0");
    });
    // Only text.
    with(&format!("<div contenteditable=plaintext-only style='height:100px'></div>{TOOLS}"), |p| {
        p.click(5.0, 10.0);
        p.paste_rich(MAIN, "yes", "<i>no</i>");
        p.letter("b", MAIN);
        assert_eq!(p.eval("e.innerHTML"), "yes");
    });
}

#[test]
fn back_and_forth() {
    editor("<p>a</p>", |p| {
        p.key(Key::End, Mods::default());
        p.write("bcd");
        p.key(Key::Enter, Mods::default());
        p.write("e");
        p.eval("log()");
        for _ in 0..4 {
            p.letter("z", MAIN);
        }
        p.shows("<p>a|</p>");
        assert!(p.eval("log()").starts_with("beforeinput historyUndo,input historyUndo"));
        for _ in 0..4 {
            p.letter("z", Mods { shift: true, ..MAIN });
        }
        p.shows("<p>abcd</p><p>e|</p>");
        p.letter("a", MAIN);
        p.letter("b", MAIN);
        assert_eq!(p.eval("e.querySelectorAll('b, strong').length > 0"), "true");
    });
}

#[test]
fn the_whole_document() {
    with(&format!("<p>x</p>{TOOLS}"), |p| {
        p.eval("document.designMode = 'on'");
        p.click(1.0, 26.0);
        p.key(Key::End, Mods::default());
        p.write("y");
        assert_eq!(p.eval("document.querySelector('p').textContent"), "xy");
        p.eval("document.designMode = 'off'");
        p.write("z");
        assert_eq!(p.eval("document.querySelector('p').textContent"), "xy");
    });
}

#[test]
fn a_link_is_text_there() {
    editor("<a href='#there'>link</a>", |p| {
        assert_eq!(p.eval("document.activeElement === e"), "true");
        p.write("x");
        assert!(p.eval("e.textContent").contains('x'));
        assert_eq!(p.eval("location.hash"), "");
    });
}

#[test]
fn only_what_is_seen_is_copied() {
    let hidden = "<b style='display:none'>1</b><b style='visibility:hidden'>2<i style='visibility:visible'>b</i></b><b style='user-select:none'>3</b>";
    let html = format!("<div contenteditable><p>a{hidden}<u>c</u></p></div>{TOOLS}");
    with(&html, |p| {
        p.click(1.0, 10.0);
        p.letter("a", MAIN);
        p.updates.clear();
        p.letter("c", MAIN);
        let (text, html) = p.copied().expect("copied");
        assert_eq!(text.trim(), "abc");
        assert!(html.contains("<i") && html.contains("<u>c</u>") && !html.contains(['1', '2', '3']), "{html}");
    });
    // The same on a page that cannot be edited. The line is about 30 pixels long, and
    // the pointer ends far beside it.
    with(&format!("<p style='margin:0;font:30px/30px sans-serif'>a{hidden}<u>c</u></p>"), |p| {
        p.mouse(MouseKind::Down(0), 0.0, 10.0);
        p.mouse(MouseKind::Move, 590.0, 10.0);
        p.mouse(MouseKind::Up(0), 590.0, 10.0);
        p.updates.clear();
        p.letter("c", MAIN);
        let (text, html) = p.copied().expect("copied");
        assert_eq!(text.trim(), "abc");
        assert!(!html.contains(['1', '2', '3']), "{html}");
    });
}

#[test]
fn a_listener_without_text_or_markup_leaves_the_clipboard() {
    editor("<p>one</p>", |p| {
        p.eval("e.addEventListener('copy', (v) => { v.clipboardData.setData('text/html', 'plain'); v.preventDefault(); }); 0");
        p.letter("a", MAIN);
        p.updates.clear();
        p.letter("c", MAIN);
        assert_eq!(p.copied(), None);
    });
}

#[test]
fn a_page_has_the_caret_right_after_the_focus() {
    with(&format!("<div contenteditable><p>abc</p></div>{TOOLS}"), |p| {
        assert_eq!(p.eval("e.focus(); getSelection().rangeCount + show()"), "1<p>|abc</p>");
        p.letter("x", Mods::default());
        p.shows("<p>x|abc</p>");
    });
}

#[test]
fn three_clicks_take_the_block() {
    let inside = "<p style='margin:0'>one <b>two</b> three</p><div>four<br>five<p style='margin:0'>six</p></div>";
    editor(inside, |p| {
        for (y, text) in [(10.0, "one two three"), (30.0, "four"), (50.0, "five"), (70.0, "six")] {
            p.click(3.0, y);
            for _ in 0..2 {
                p.mouse(MouseKind::Down(0), 3.0, y);
                p.mouse(MouseKind::Up(0), 3.0, y);
            }
            assert_eq!(p.eval("getSelection().toString()"), text);
        }
        p.letter("x", Mods::default());
        assert_eq!(p.eval("e.lastChild.lastChild.textContent"), "x");
    });
    // On a page as well.
    with("<p style='margin:0'>one <b>two</b> three</p>", |p| {
        p.click(3.0, 10.0);
        for _ in 0..2 {
            p.mouse(MouseKind::Down(0), 3.0, 10.0);
            p.mouse(MouseKind::Up(0), 3.0, 10.0);
        }
        p.letter("c", MAIN);
        assert_eq!(p.copied().map(|c| c.0), Some("one two three".into()));
    });
}

#[test]
fn copied_text_has_a_line_for_every_block() {
    editor("a<div>b</div>c<br><br>d <i style='display:inline-block'>e</i> f\n<p>g</p>\n", |p| {
        p.letter("a", MAIN);
        p.updates.clear();
        p.letter("c", MAIN);
        assert_eq!(p.copied().expect("copied").0.trim(), "a\nb\nc\n\nd e f\ng");
    });
}

#[test]
fn a_caret_leaves_the_clipboard() {
    editor("<p><b>one</b></p>", |p| {
        p.key(Key::Right, Mods::default());
        p.updates.clear();
        p.letter("c", MAIN);
        p.letter("x", MAIN);
        assert_eq!(p.copied(), None);
        p.shows("<p><b>o|ne</b></p>");
    });
}

#[test]
fn script_selects_something_else_to_cut() {
    editor("<p>abc</p>", |p| {
        p.eval("e.addEventListener('cut', () => { const t = e.firstChild.firstChild; getSelection().setBaseAndExtent(t, 1, t, 2); }, { once: true }); 0");
        p.letter("a", MAIN);
        p.updates.clear();
        p.letter("x", MAIN);
        // What is gone is in the clipboard.
        assert_eq!(p.copied().expect("copied").0, "b");
        p.shows("<p>a|c</p>");
    });
    editor("<p>abc</p>", |p| {
        p.eval("e.addEventListener('beforeinput', () => getSelection().collapseToEnd()); 0");
        p.letter("a", MAIN);
        p.letter("x", MAIN);
        assert_eq!(p.eval("e.textContent"), "abc");
    });
    with("<input id=i value=abc><script>i.addEventListener('cut', () => i.setSelectionRange(1, 2))</script>", |p| {
        p.eval("i.focus(); i.select(); 0");
        p.updates.clear();
        p.letter("x", MAIN);
        assert_eq!(p.copied().expect("copied").0, "b");
        assert_eq!(p.eval("i.value"), "ac");
    });
}

#[test]
fn script_catches_what_is_pasted() {
    let html = format!("<div contenteditable>a</div><div id=o contenteditable=plaintext-only></div><textarea id=t></textarea>{TOOLS}");
    for (to, value) in [("o", "o.innerHTML"), ("t", "t.value")] {
        with(&html, |p| {
            p.eval(&format!("e.addEventListener('paste', () => {to}.focus()); e.focus(); 0"));
            p.paste_rich(MAIN, "fat", "<b>fat</b>");
            assert_eq!(p.eval(&format!("e.innerHTML + ' ' + {value}")), "a fat");
        });
    }
    // The other way it may have a look.
    with(&html, |p| {
        p.eval("t.addEventListener('paste', () => e.focus()); t.focus(); 0");
        p.paste_rich(MAIN, "fat", "<b>fat</b>");
        assert_eq!(p.eval("e.innerHTML + t.value"), "<b>fat</b>a");
    });
}

#[test]
fn a_letter_does_not_carry_text_to_another_field() {
    with("<input id=i><input id=o value=xy><script>i.addEventListener('beforeinput', () => o.focus())</script>", |p| {
        p.eval("i.focus(); 0");
        p.write("z");
        assert_eq!(p.eval("i.value + ' ' + o.value"), " xy");
    });
}

#[test]
fn an_input_method_leaves_what_script_has_written() {
    let send = |p: &mut Page, text: &str, done| p.send(Command::Compose { text: text.into(), caret: None, done, acts: true });
    editor("<p>a</p>", |p| {
        p.key(Key::End, Mods::default());
        send(p, "ni", false);
        p.eval("{ const t = e.firstChild.firstChild; t.data = 'xyz'; getSelection().collapse(t, 3); } 0");
        send(p, "\u{4f60}", true);
        p.shows("<p>xyz\u{4f60}|</p>");
    });
    // A space at the end is another one in the document.
    editor("<p>a</p>", |p| {
        p.key(Key::End, Mods::default());
        send(p, "n ", false);
        send(p, "\u{4f60}", true);
        p.shows("<p>a\u{4f60}|</p>");
    });
    // An `input` listener that takes the keyboard away ends it, and what was sent stays.
    with(&format!("<div contenteditable><p>a</p></div><input id=o>{TOOLS}"), |p| {
        p.eval("e.addEventListener('input', () => o.focus(), { once: true }); e.focus(); getSelection().collapse(e.firstChild.firstChild, 1); 0");
        send(p, "ni", false);
        p.eval("e.focus(); 0");
        send(p, "ha", false);
        assert!(p.eval("e.textContent").contains("ni"));
    });
    with("<input id=i><script>0</script>", |p| {
        p.eval("i.focus(); 0");
        send(p, "ni", false);
        p.eval("i.value = 'xy'; i.setSelectionRange(2, 2); 0");
        send(p, "\u{4f60}", true);
        assert_eq!(p.eval("i.value"), "xy\u{4f60}");
    });
    // What does not fit in between does not matter.
    with("<input id=i maxlength=1><script>0</script>", |p| {
        p.eval("i.focus(); 0");
        send(p, "n", false);
        send(p, "ni", false);
        assert_eq!(p.eval("i.value"), "n");
        send(p, "\u{4f60}", true);
        assert_eq!(p.eval("i.value"), "\u{4f60}");
    });
}

#[test]
fn clipboard_files_can_be_taken_or_inserted() {
    let png = lean_paint::encode_png(&lean_paint::Pixmap::new(1, 1).unwrap());
    let paste = |name: &str, data: &[u8]| Command::Paste {
        key: Key::Text("v".into()),
        mods: MAIN,
        text: String::new(),
        html: String::new(),
        files: vec![(name.into(), data.into())],
    };
    editor("", |p| {
        p.eval("window.info = ''; e.onpaste = v => {
            v.preventDefault();
            const d = v.clipboardData, f = d.files[0], i = d.items[0];
            info = [d.types.join(), d.files.length, i.kind, i.type, i.getAsFile() === f, f.name, f.size].join('|');
            f.bytes().then(b => info += '|' + b[0]);
        }; 0");
        p.send(paste("image.png", &png));
        assert_eq!(
            p.eval("info"),
            format!("Files|1|file|image/png|true|image.png|{}|137", png.len())
        );
        assert_eq!(p.eval("e.querySelectorAll('img').length"), "0");
        p.eval("e.onpaste = null; 0");
        p.send(paste("image.png", &png));
        assert_eq!(
            p.eval(
                "e.querySelector('img').getAttribute('src').startsWith('data:image/png;base64,')"
            ),
            "true"
        );
        assert_eq!(
            p.eval("log()"),
            "beforeinput insertFromPaste,input insertFromPaste"
        );
    });
    with("<script>document.addEventListener('paste', e => { e.clipboardData.files[0].text().then(t => document.title = t) })</script>", |p| {
        p.send(paste("notes.txt", b"from a file"));
        assert_eq!(p.eval("document.title"), "from a file");
    });
}

const FIXED_EDITOR: &str = include_str!("fixtures/fixed-editor.html");

#[test]
fn select_all_replaces_only_the_editor_after_a_page_selection() {
    with(FIXED_EDITOR, |p| {
        p.mouse(MouseKind::Down(0), 1.0, 10.0);
        p.mouse(MouseKind::Move, 150.0, 10.0);
        p.mouse(MouseKind::Up(0), 150.0, 10.0);
        assert!(!p.s.overlay().selection.is_empty());
        p.send(Command::Scroll(0.0, 180.0));
        p.click(56.0, 330.0);
        assert!(p.s.overlay().selection.is_empty());
        p.letter("a", MAIN);
        assert_eq!(p.eval("box.contains(getSelection().anchorNode) && box.contains(getSelection().focusNode)"), "true");
        p.letter("c", MAIN);
        assert_eq!(p.copied().unwrap().0.trim(), "Alpha\nBravo\nCharlie\nDelta\nEcho\nFoxtrot\nGolf\nHotel\nIndia\nJuliet");
        p.write("R");
        assert_eq!(p.eval("box.textContent"), "R");
        assert_eq!(p.eval("article.textContent === 'Outside the editor. A paragraph of unrelated text. '.repeat(120)"), "true");
        p.click(340.0, 340.0);
        p.letter("a", MAIN);
        p.letter("c", MAIN);
        assert_eq!(p.copied().unwrap().0, "Neighbour");
        let o = p.s.overlay();
        assert!(o.fixed && !o.selection.is_empty() && o.selection.iter().all(|r| r.x >= 320.0));
    });
}

#[test]
fn selection_follows_the_inner_scroll_only() {
    with(FIXED_EDITOR, |p| {
        p.send(Command::Scroll(0.0, 180.0));
        p.click(56.0, 330.0);
        p.letter("a", MAIN);
        assert_eq!(p.eval("box.scrollTop = 45; box.scrollTop"), "45");
        let o = p.s.overlay();
        let rows: Vec<_> = o.selection.iter().map(|r| (r.y, r.height)).collect();
        assert_eq!(rows, [(320.0, 15.0), (335.0, 20.0), (355.0, 20.0), (375.0, 5.0)]);
        assert!(o.fixed && o.caret.is_none());
        assert!(o.selection.iter().all(|r| r.x == 52.0 && r.width > 0.0 && r.right() <= 280.0));
        p.send(Command::Scroll(0.0, 260.0));
        assert_eq!(p.s.overlay().selection, o.selection);
        let delta = o.selection[1].width;
        // The parent cuts off part of the editor as well.
        p.eval("box.parentNode.style.height = '50px'; box.scrollTop = 60; 0");
        let o = p.s.overlay();
        assert!(o.fixed);
        assert_eq!(o.selection.len(), 3);
        assert_eq!((o.selection[0].y, o.selection[2].bottom()), (330.0, 380.0));
        assert_eq!(o.selection[0].width, delta);
    });
}

#[test]
fn long_paste_and_spelling_stay_in_the_fixed_scrollport() {
    with(FIXED_EDITOR, |p| {
        p.send(Command::Spell(true));
        p.click(56.0, 330.0);
        p.letter("a", MAIN);
        let text = (0..60).map(|i| format!("Wrod{i}")).collect::<Vec<_>>().join("\n");
        p.paste(MAIN, &text);
        p.letter("a", MAIN);
        p.letter("c", MAIN);
        assert_eq!(p.copied().unwrap().0.trim(), text);
        assert_eq!(p.eval("box.scrollTop = 400; box.scrollTop"), "400");
        std::thread::sleep(Duration::from_millis(450));
        p.settle();
        let words = p.updates.iter().rev().find_map(|u| match u {
            Update::Words(Some(w)) => Some(w),
            _ => None,
        }).expect("visible words after scrolling");
        assert!(words.fixed);
        let visible: Vec<_> = words.words.iter().map(|w| &words.text[w.from as usize..w.to as usize]).collect();
        assert_eq!(visible, ["Wrod20", "Wrod21", "Wrod22"]);
        let o = p.s.overlay();
        assert!(o.fixed);
        assert_eq!(o.selection.len(), 3);
        for (word, r) in words.words.iter().zip(o.selection) {
            assert_eq!(word.areas, [[r.x, r.y, r.width, r.height]]);
            assert!(r.y >= 320.0 && r.bottom() <= 380.0);
        }

        p.updates.clear();
        p.eval("box.scrollTop = 500; 0");
        assert!(p.updates.iter().any(|u| matches!(u, Update::Words(None))));
        std::thread::sleep(Duration::from_millis(250));
        p.settle();
        let moved = p.updates.iter().rev().find_map(|u| match u {
            Update::Words(Some(w)) => Some(w),
            _ => None,
        }).expect("new words after scrolling again");
        let visible: Vec<_> = moved.words.iter().map(|w| &moved.text[w.from as usize..w.to as usize]).collect();
        assert_eq!(visible, ["Wrod25", "Wrod26", "Wrod27"]);
    });
}

#[test]
fn an_editor_in_a_scrolling_parent_keeps_page_coordinates() {
    with("<div style='height:500px'>Before</div>
          <div id=port style='overflow:auto;width:120px;height:40px;border:2px solid'>
          <div contenteditable style='white-space:pre;width:300px'>abcdefghijklmnopqrstuvwxyz<br>abcdefghijklmnopqrstuvwxyz<br>abcdefghijklmnopqrstuvwxyz</div>
          </div><div style='height:800px'>After</div><script>0</script>", |p| {
        p.send(Command::Scroll(0.0, 400.0));
        p.click(12.0, 110.0);
        p.letter("a", MAIN);
        p.eval("port.scrollTop = 10; port.scrollLeft = 30; 0");
        let o = p.s.overlay();
        assert!(!o.fixed);
        assert_eq!(o.selection.len(), 3);
        assert_eq!((o.selection[0].y, o.selection[2].bottom()), (502.0, 542.0));
        assert!(o.selection.iter().all(|r| r.x == 2.0 && r.right() == 122.0));
    });
}
