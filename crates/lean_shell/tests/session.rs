//! Pages that stay alive: input, timers, default actions.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_shell::session::{
    Arrived, Cancel, Command, Key, Mods, MouseKind, Navigation, PageSession, SessionOptions, Update,
};
use lean_shell::Viewport;

struct Page<'a> {
    s: PageSession<'a>,
    now: Instant,
    updates: Vec<Update>,
}

fn data(html: &str) -> String {
    let coded: String = html.bytes().map(|b| format!("%{b:02x}")).collect();
    format!("data:text/html;charset=utf-8,{coded}")
}

fn options() -> SessionOptions {
    let mut o = SessionOptions::default();
    o.load.viewport = Viewport { width: 600.0, height: 400.0, device_pixel_ratio: 1.0 };
    o
}

fn with(html: &str, f: impl FnOnce(&mut Page)) {
    with_options(html, options(), f);
}

fn with_options(html: &str, options: SessionOptions, f: impl FnOnce(&mut Page)) {
    let client = Arc::new(Client::new(Default::default()));
    let html = format!("<!doctype html><style>body {{ margin: 0; font: 16px/20px sans-serif }}</style>{html}");
    let mut arrived = Arrived::fetch(&client, &Navigation::to(data(&html)), options).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut page = Page { s, now: Instant::now(), updates: Vec::new() };
    page.settle();
    f(&mut page);
}

#[test]
fn visual_viewport_updates_its_original_object_after_replacement() {
    with("<body><script>0</script>", |p| {
        assert_eq!(
            p.eval("var lens = visualViewport; window.visualViewport = {}; lens.width"),
            "600"
        );
        p.send(Command::Look {
            scale: 2.0,
            left: 12.0,
            top: 8.0,
        });
        assert_eq!(
            p.eval("[lens.width, lens.height, lens.offsetLeft, lens.offsetTop, lens.scale, Object.hasOwn(lens, 'width')].join()"),
            "300,200,12,8,2,false"
        );
    });
}

impl Page<'_> {
    fn settle(&mut self) {
        self.now = self.now.max(Instant::now());
        for _ in 0..20 {
            if self.s.wake_at(self.now).is_some_and(|t| t <= self.now) {
                self.s.run(self.now);
            }
            // As once per frame.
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
        self.click_again(x, y);
    }

    fn click_again(&mut self, x: f32, y: f32) {
        self.mouse(MouseKind::Move, x, y);
        self.mouse(MouseKind::Down(0), x, y);
        self.mouse(MouseKind::Up(0), x, y);
    }

    fn key(&mut self, key: Key) {
        self.key_with(key, Mods::default());
    }

    fn key_with(&mut self, key: Key, mods: Mods) {
        self.send(Command::Key { key: key.clone(), mods, down: true, paste: None });
        self.send(Command::Key { key, mods, down: false, paste: None });
    }

    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            self.key(Key::Text(c.to_string()));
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

    /// Centre of an element.
    fn at(&mut self, selector: &str) -> (f32, f32) {
        let js = format!(
            "(()=>{{const r=document.querySelector('{selector}').getBoundingClientRect();return (r.x+r.width/2)+' '+(r.y+r.height/2)}})()"
        );
        let text = self.eval(&js);
        let mut n = text.split(' ').map(|v| v.parse::<f32>().unwrap());
        (n.next().unwrap(), n.next().unwrap())
    }

    fn click_on(&mut self, selector: &str) {
        let (x, y) = self.at(selector);
        self.click(x, y);
    }

    fn shows(&mut self, text: &str) -> bool {
        self.send(Command::Contains(text.into()));
        let at = self.updates.iter().rposition(|u| matches!(u, Update::Contains(_))).unwrap();
        self.updates.remove(at) == Update::Contains(true)
    }

    fn navigations(&self) -> Vec<(String, bool)> {
        let one = |u: &Update| match u {
            Update::Navigate { to, new_tab, .. } => Some((to.url.clone(), *new_tab)),
            _ => None,
        };
        self.updates.iter().filter_map(one).collect()
    }
}

const LOG: &str = "<script>const log=[];const note=(...a)=>log.push(a.join(':'));</script>";

#[test]
fn script_click_respects_the_fieldset_and_ignores_reentry() {
    with(
        "<fieldset disabled><legend><button>ok</button></legend><button>no</button></fieldset><script>0</script>",
        |p| {
            assert_eq!(
                p.eval("const [a,b] = document.querySelectorAll('button'); let n = 0; a.onclick = () => { if (++n === 1) a.click() }; b.onclick = () => n++; a.click(); b.click(); n"),
                "1"
            );
        },
    );
}

#[test]
fn a_button_counts() {
    with(
        "<button id=b>+</button><p id=n>0</p><script>let n=0;b.onclick=()=>{n+=1;document.getElementById('n').textContent='count '+n}</script>",
        |p| {
            let before = p.s.generation();
            p.click_on("#b");
            p.click_on("#b");
            assert!(p.shows("count 2"));
            assert!(p.s.generation() > before);
            let rest = p.s.generation();
            p.settle();
            assert_eq!(p.s.generation(), rest);
            assert!(!p.s.is_dirty());
            assert_eq!(p.s.wake_at(p.now), None);
        },
    );
}

#[test]
fn events_of_a_click_come_in_order_and_are_typed() {
    let html = format!(
        "{LOG}<div id=o style='height:100px'><button id=b style='width:100px;height:40px'>x</button></div><script>
        for (const t of ['pointerdown','mousedown','focusin','focus','pointerup','mouseup','click','dblclick','contextmenu'])
          document.addEventListener(t, e => note(t, e.constructor.name, e.target.id, e.isTrusted, e.button, e.detail, e.clientX), true);
        </script>"
    );
    with(&html, |p| {
        p.click(10.0, 10.0);
        assert_eq!(
            p.eval("log.join(' ')"),
            "pointerdown:PointerEvent:b:true:0:0:10 mousedown:MouseEvent:b:true:0:1:10 focus:FocusEvent:b:true::0: \
             focusin:FocusEvent:b:true::0: pointerup:PointerEvent:b:true:0:0:10 mouseup:MouseEvent:b:true:0:1:10 \
             click:PointerEvent:b:true:0:1:10"
        );
        p.eval("log.length=0");
        p.click_again(10.0, 10.0);
        assert!(p.eval("log.join(' ')").ends_with("dblclick:MouseEvent:b:true:0:2:10"));
        p.eval("log.length=0");
        p.mouse(MouseKind::Down(2), 10.0, 10.0);
        p.mouse(MouseKind::Up(2), 10.0, 10.0);
        assert!(p.eval("log.join(' ')").contains("contextmenu:PointerEvent:b"));
    });
}

#[test]
fn crossing_boxes() {
    let html = format!(
        "{LOG}<style>div{{width:100px;height:50px}} #a:hover{{color:rgb(255,0,0)}}</style><div id=a>a</div><div id=b>b</div><script>
        for (const e of [a,b]) for (const t of ['mouseenter','mouseleave','mouseover','mouseout'])
          e.addEventListener(t, ev => note(e.id, t.slice(5), ev.relatedTarget?.id ?? '-'));</script>"
    );
    with(&html, |p| {
        p.mouse(MouseKind::Move, 10.0, 10.0);
        assert_eq!(p.eval("getComputedStyle(a).color"), "rgb(255, 0, 0)");
        p.mouse(MouseKind::Move, 10.0, 60.0);
        assert_eq!(p.eval("getComputedStyle(a).color"), "rgb(0, 0, 0)");
        assert_eq!(p.eval("log.slice(-4).join(' ')"), "a:out:b a:leave:b b:over:a b:enter:a");
    });
}

#[test]
fn text_goes_into_fields() {
    let html = format!(
        "{LOG}<input id=i><p id=m></p><textarea id=t></textarea><script>
        i.addEventListener('input', e => {{ m.textContent = 'mirror ' + i.value; note(e.constructor.name, e.inputType, e.data) }});
        i.addEventListener('change', () => note('change', i.value));
        i.addEventListener('keydown', e => {{ note(e.key, e.code, e.keyCode); if (e.key === 'x') e.preventDefault(); }});
        </script>"
    );
    with(&html, |p| {
        p.click_on("#i");
        assert_eq!(p.eval("document.activeElement.id"), "i");
        assert!(p.s.overlay().caret.is_some());
        p.type_text("héx");
        assert_eq!(p.eval("log.join(' ')"), "h:KeyH:72 InputEvent:insertText:h é::0 InputEvent:insertText:é x:KeyX:88");
        assert!(p.shows("mirror hé"));
        p.key(Key::Left);
        p.type_text("a");
        p.key(Key::Backspace);
        p.type_text("b");
        assert_eq!(p.eval("i.value+i.selectionStart"), "hbé2");
        p.eval("log.length=0");
        p.key(Key::Tab);
        assert_eq!(p.eval("document.activeElement.id"), "t");
        assert!(p.eval("log.join(' ')").ends_with("change:hbé"));
        p.type_text("one");
        p.key(Key::Enter);
        p.type_text("two");
        assert_eq!(p.eval("JSON.stringify(t.value)"), "\"one\\ntwo\"");
        p.key_with(Key::Tab, Mods { shift: true, ..Mods::default() });
        assert_eq!(p.eval("document.activeElement.id"), "i");
        // The whole field is selected now.
        p.type_text("z");
        assert_eq!(p.eval("i.value"), "z");
        // Script clears it, as after sending a message.
        p.eval("i.value=''");
        p.type_text("q");
        assert_eq!(p.eval("i.value"), "q");
    });
}

/// `text-transform` can show more characters than there are, or fewer.
#[test]
fn the_caret_is_right_in_a_text_of_another_length() {
    let style = "font:20px Helvetica;padding:0;border:0;position:absolute;left:0;top:0;width:300px;height:24px";
    let page = format!(
        "<style>#m{{font:20px Helvetica;position:absolute;top:300px;white-space:pre}}</style>\
        <input id=i style='{style}'><span id=m></span><script>\
        const wide = (text) => {{ m.textContent = text; return m.getBoundingClientRect().width }}</script>"
    );
    with(&page, |p| {
        for (kind, lang, case, value, before, shown) in [
            ("text", "de", "uppercase", "Straße 5 ßx", "Straße ", "STRASSE "),
            ("text", "de", "uppercase", "Straße 5 ßx", "Straße 5 ß", "STRASSE 5 SS"),
            ("text", "de", "capitalize", "ßa ßb", "ßa ß", "Ssa Ss"),
            ("text", "el", "uppercase", "α\u{301}β γν", "α\u{301}β γ", "ΑΒ Γ"),
            ("password", "de", "uppercase", "ßßab", "ßßa", "•••"),
        ] {
            p.eval(&format!("i.blur(); i.type = '{kind}'; i.lang = '{lang}'; i.style.textTransform = '{case}'; i.value = {value:?}; 1"));
            let x = p.eval(&format!("wide({shown:?})")).parse::<f32>().unwrap();
            p.click(x + 1.0, 8.0);
            let caret = p.s.overlay().caret.unwrap();
            assert!((caret.x - x).abs() < 1.5, "{value} {case}: {caret:?}, want {x}");
            p.type_text("|");
            assert_eq!(p.eval("i.value"), value.replacen(before, &format!("{before}|"), 1));
        }
        p.eval("i.blur(); i.type = 'text'; i.lang = 'de'; i.style.webkitTextSecurity = 'disc'; i.value = 'ßß ab'; 1");
        let x = p.eval("wide('\u{2022}\u{2022}\u{2022}')").parse::<f32>().unwrap();
        p.click(x + 1.0, 8.0);
        p.type_text("|");
        assert_eq!(p.eval("const it = i.value; i.style.webkitTextSecurity = ''; it"), "ßß |ab");
        // The selection is as long as what is seen.
        p.eval("i.blur(); i.type = 'text'; i.lang = 'de'; i.style.textTransform = 'uppercase'; i.value = 'aßb'; 1");
        p.eval("i.focus(); 1");
        p.eval("i.setSelectionRange(1, 2); 1");
        let (from, to) = (p.eval("wide('A')").parse::<f32>().unwrap(), p.eval("wide('ASS')").parse::<f32>().unwrap());
        let marked = p.s.overlay().selection;
        assert_eq!(marked.len(), 1);
        assert!((marked[0].x - from).abs() < 1.5 && (marked[0].right() - to).abs() < 1.5, "{marked:?}, want {from} to {to}");
    });
}

#[test]
fn the_caret_follows_the_pointer() {
    with("<h1 style='position:absolute;top:60px'>other text</h1><input id=i value='WWWWWWWWWW' style='width:300px'>", |p| {
        let caret = |p: &mut Page| p.s.overlay().caret.map(|r| r.x);
        p.click(200.0, 10.0);
        let end = caret(p).unwrap();
        assert!(p.s.overlay().caret.unwrap().y < 10.0);
        p.click(4.0, 10.0);
        let start = caret(p).unwrap();
        p.click((start + end) / 2.0, 10.0);
        let middle = caret(p).unwrap();
        assert!(start < middle && middle < end, "{start} {middle} {end}");
        p.mouse(MouseKind::Down(0), start + 1.0, 10.0);
        p.mouse(MouseKind::Move, 290.0, 10.0);
        assert_eq!(p.s.overlay().selection.len(), 1);
        p.mouse(MouseKind::Up(0), 290.0, 10.0);
    });
}

/// Spaces are characters, too, and two letters can share a glyph.
#[test]
fn what_is_typed_goes_where_the_caret_is_seen() {
    let style = "font:20px Helvetica;padding:0;border:0;position:absolute;left:0;width:200px";
    let page = format!(
        "<style>#m{{font:20px Helvetica;position:absolute;top:300px;white-space:pre}}</style><input id=i style='{style};top:0;height:24px'>\
        <textarea id=t style='{style};top:50px;height:120px'></textarea><span id=m></span><script>\
        const wide = (text) => {{ m.textContent = text; return m.getBoundingClientRect().width }}</script>"
    );
    with(&page, |p| {
        let mut wide = |p: &mut Page, text: &str| p.eval(&format!("wide({text:?})")).parse::<f32>().unwrap();
        for (id, top, value, before, line) in [
            ("i", 0.0, "a b c finest", "a b c fine", 0.0),
            ("i", 0.0, "a b  c ", "a b  ", 0.0),
            // One that is wrapped, an empty one, and one after it.
            ("t", 50.0, "one two three four five six\n\nx y z", "si", 1.0),
            ("t", 50.0, "one two three four five six\n\nx y z", "x y ", 3.0),
        ] {
            p.eval(&format!("{id}.value = {value:?}"));
            let x = wide(p, before);
            let high = 24.0;
            p.click(x + 1.0, top + line * high + 8.0);
            let caret = p.s.overlay().caret.unwrap();
            assert!((caret.x - x).abs() < 1.5, "{before}: {caret:?}, want {x}");
            p.type_text("|");
            assert_eq!(p.eval(&format!("{id}.value")), value.replacen(before, &format!("{before}|"), 1));
        }
    });
}

/// Script can nest elements deeper than the parser does.
#[test]
fn what_script_nests_deep_is_shown() {
    let page = "<style>span:has(b){color:rgb(1,2,3)}</style><p id=p>first</p><div id=r></div><script>
        const nest = (tag, n, text) => {
            let at = r;
            for (let i = 0; i < n; i++) at = at.appendChild(document.createElement(tag));
            at.textContent = text;
            return at;
        };</script>";
    for (tag, n) in [("div", 520), ("span", 3000), ("div", 9000)] {
        with(page, |p| {
            p.eval(&format!("globalThis.last = nest('{tag}', {n}, 'at the bottom'); 0"));
            assert!(p.shows("at the bottom"), "{tag} {n}");
            let high = p.eval("r.getBoundingClientRect().height").parse::<f32>().unwrap();
            assert!((high - 20.0).abs() < 1.0, "{tag} {n}: {high}");
            // Up to a limit each has its own box.
            if tag == "div" {
                let deep = "(() => { let at = r; for (let i = 0; i < 515; i++) at = at.firstChild; return at.offsetWidth + ' ' + at.offsetHeight })()";
                assert_eq!(p.eval(deep), "600 20");
            }
            if n == 520 {
                p.eval("last.style.cssText = 'height:30px;background:red'; 0");
                assert_eq!(p.eval("last.offsetHeight + ' ' + r.offsetHeight"), "30 30");
                p.eval("last.style.cssText = ''; 0");
                assert_eq!(p.eval("last.offsetHeight + ' ' + r.offsetHeight"), "20 20");
            }
            // The page goes on: down there, and elsewhere.
            p.eval("last.textContent = 'another text'; p.style.height = '70px'; 0");
            assert!(p.shows("another text"), "{tag} {n}");
            assert_eq!(p.eval("p.offsetHeight"), "70");
            assert!(p.s.paint(|l, fonts, _| l.display_list(fonts, lean_layout::Rect::new(0.0, 0.0, 600.0, 400.0)).text_runs().len()).unwrap() >= 2);
            p.click(5.0, 110.0);
            p.eval("r.firstChild.remove(); 0");
            assert!(!p.shows("another text"));
        });
    }
}

/// A field for one line shows the part of a long text where the caret is.
#[test]
fn a_long_text_is_scrolled_to_the_caret() {
    let page = "<style>#i,#m{font:20px Helvetica;position:absolute;left:0}#i{top:0;width:100px;height:24px;padding:0 10px;border:0}
        #m{top:300px;white-space:pre}</style><input id=i><input id=other style='position:absolute;top:100px'><span id=m></span>
        <script>let scrolls = 0; i.onscroll = () => scrolls++; i.focus()</script>";
    with(page, |p| {
        let number = |p: &mut Page, js: &str| p.eval(js).parse::<f32>().unwrap();
        let caret = |p: &mut Page| p.s.overlay().caret.map(|c| c.x);
        let text = "abc def ghi jkl mno pqr stu vwx";
        let long = number(p, &format!("m.textContent = '{text}'; m.getBoundingClientRect().width"));
        p.type_text(text);
        assert!((number(p, "i.scrollLeft") - (long - 100.0)).abs() < 1.5);
        assert!((number(p, "i.scrollWidth") - (long + 20.0)).abs() < 2.0);
        assert!((caret(p).unwrap() - 110.0).abs() < 1.5);
        assert_eq!(p.eval("scrolls > 0"), "true");
        // Within what is seen, the caret moves alone.
        let end = number(p, "i.scrollLeft");
        p.key(Key::Left);
        assert_eq!(number(p, "i.scrollLeft"), end);
        assert!(caret(p).unwrap() < 109.0);
        // A click goes to the letter that is seen there.
        p.click(12.0, 10.0);
        let at = number(p, "i.selectionStart");
        assert!(at > 10.0 && at < 31.0, "{at}");
        p.key(Key::Home);
        assert_eq!(number(p, "i.scrollLeft"), 0.0);
        assert!((caret(p).unwrap() - 10.0).abs() < 1.5);
        p.key(Key::End);
        assert!((number(p, "i.scrollLeft") - end).abs() < 0.1);
        // What is selected ends where the field does.
        p.key_with(Key::Home, Mods { shift: true, ..Mods::default() });
        assert_eq!(number(p, "i.scrollLeft"), 0.0);
        let marks = p.s.overlay().selection;
        assert!(marks.iter().all(|r| r.x >= 8.0 && r.right() <= 110.5) && !marks.is_empty(), "{marks:?}");
        // Script scrolls it, not further than the text goes, and away from the caret.
        assert!((number(p, "i.scrollLeft = 9999; i.scrollLeft") - end).abs() < 1.0);
        p.eval("i.setSelectionRange(0, 0)");
        assert_eq!(number(p, "i.scrollLeft"), 0.0);
        p.eval("i.scrollLeft = 60");
        assert_eq!(caret(p), None);
        p.eval("i.setSelectionRange(20, 20)");
        let x = caret(p).unwrap();
        assert!((9.0..=111.5).contains(&x), "{x}");
        // Less text needs no place, and without the focus the start is seen.
        p.key(Key::End);
        p.eval("i.value = 'ab'");
        assert_eq!(number(p, "i.scrollLeft"), 0.0);
        p.eval(&format!("i.value = '{text}'; i.setSelectionRange(31, 31)"));
        assert!(number(p, "i.scrollLeft") > 10.0);
        p.click_on("#other");
        assert_eq!(number(p, "i.scrollLeft"), 0.0);
    });
}

#[test]
fn selecting_beyond_the_edge_scrolls_a_field() {
    let page = "<input id=i style='font:20px Helvetica;position:absolute;left:0;top:0;width:100px;height:24px;padding:0;border:0'
        value='abc def ghi jkl mno pqr stu vwx'><script>0</script>";
    with(page, |p| {
        p.mouse(MouseKind::Move, 1.0, 10.0);
        p.mouse(MouseKind::Down(0), 1.0, 10.0);
        assert_eq!(p.eval("i.scrollLeft"), "0");
        for x in 0..12 {
            p.mouse(MouseKind::Move, 150.0 + x as f32, 10.0);
        }
        p.mouse(MouseKind::Up(0), 162.0, 10.0);
        assert_eq!(p.eval("i.selectionStart + ' ' + i.selectionEnd"), "0 31");
        assert!(p.eval("i.scrollLeft").parse::<f32>().unwrap() > 100.0);
        // All of it, chosen at once, leaves the text where it is.
        p.key(Key::Home);
        p.key_with(Key::Text("a".into()), Mods { meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), ..Mods::default() });
        assert_eq!(p.eval("i.selectionEnd + ' ' + i.scrollLeft"), "31 0");
    });
}

#[test]
fn the_caret_has_a_colour_of_its_own() {
    let html = "<style>input{color:rgb(1,2,3)}</style><input id=a><input id=b style='caret-color:rgba(255,0,0,.5)'>
        <input id=c value=WWWW style='caret-color:transparent;-webkit-text-stroke:1px red'><script>0</script>";
    with(html, |p| {
        let mut ink = |id: &str| {
            p.click_on(id);
            let o = p.s.overlay();
            assert!(o.caret.is_some(), "{id}");
            (o.caret_ink, o.ink)
        };
        assert_eq!(ink("#a"), ([1, 2, 3, 255], [1, 2, 3]));
        assert_eq!(ink("#b"), ([255, 0, 0, 128], [1, 2, 3]));
        assert_eq!(ink("#c"), ([0, 0, 0, 0], [1, 2, 3]));
        // Outlined letters count once.
        p.key(Key::Home);
        let start = p.s.overlay().caret.unwrap().x;
        p.key(Key::Right);
        let next = p.s.overlay().caret.unwrap().x;
        assert!(next > start + 5.0);
    });
}

#[test]
fn radio_click_keeps_the_form_defaults() {
    with("<form id=f><input type=radio name=r id=x checked><input type=radio name=r id=y></form><script>y.onclick=()=>{}</script>", |p| {
        p.click_on("#y");
        assert_eq!(p.eval("[x.defaultChecked,y.defaultChecked,x.checked,y.checked].join()"), "true,false,false,true");
        assert_eq!(p.eval("f.reset(); [x.checked,y.checked].join()"), "true,false");
    });
}

#[test]
fn radio_reset_ignores_script_selection_before_first_click() {
    with("<form id=f><input type=radio name=r id=x checked><input type=radio name=r id=y></form><script>y.checked=true</script>", |p| {
        assert_eq!(p.eval("y.checked"), "true");
        p.click_on("#x");
        assert_eq!(p.eval("f.reset(); [x.checked,y.checked].join()"), "true,false");
    });
}

#[test]
fn boxes_and_buttons_toggle() {
    let html = format!(
        "{LOG}<input type=checkbox id=c><label id=l for=c>label</label><input type=radio name=r id=x checked><input type=radio name=r id=y>
        <input type=checkbox id=no><details id=d><summary id=s>sum</summary><p>secret text</p></details>
        <script>c.onchange=()=>note('change',c.checked);no.onclick=e=>{{note('in',no.checked);e.preventDefault()}}</script>"
    );
    with(&html, |p| {
        p.click_on("#c");
        assert_eq!(p.eval("log.join()"), "change:true");
        p.click_on("#l");
        assert_eq!(p.eval("log.join()"), "change:true,change:false");
        p.click_on("#y");
        assert_eq!(p.eval("x.checked+' '+y.checked"), "false true");
        p.key(Key::Left);
        assert_eq!(p.eval("x.checked+' '+y.checked"), "true false");
        p.click_on("#no");
        assert_eq!(p.eval("log.at(-1)+no.checked"), "in:truefalse");
        assert!(!p.shows("secret text"));
        p.click_on("#s");
        assert!(p.shows("secret text"));
        p.key(Key::Enter);
        assert!(!p.shows("secret text"));
    });
}

#[test]
fn lists() {
    with(
        "<select id=s><option>one<option disabled>two<option value=3>three</select><script>s.onchange=()=>{document.title='chose '+s.value}</script>",
        |p| {
            p.click_on("#s");
            let popup = p.updates.iter().find_map(|u| match u {
                Update::Popup(Some(x)) => Some(x.clone()),
                _ => None,
            });
            let popup = popup.unwrap();
            assert_eq!(popup.selected, Some(0));
            assert_eq!(popup.options[1], ("two".into(), false));
            p.send(Command::Choose(Some(2)));
            assert_eq!(p.s.title(), "chose 3");
            p.key(Key::Up);
            assert_eq!(p.s.title(), "chose one");
        },
    );
}

#[test]
fn dates_are_typed_as_people_write_them() {
    let html = format!(
        "{LOG}<form id=f action='https://f.test/s'><input type=date name=d id=d><input type=time name=t id=t required><button id=b>go</button></form>
        <script>d.onchange=()=>note('d',d.value);t.onchange=()=>note('t',t.value)</script>"
    );
    with(&html, |p| {
        p.click_on("#d");
        p.type_text("24.12.2026");
        p.click_on("#t");
        assert_eq!(p.eval("log.join()"), "d:2026-12-24");
        p.type_text("930");
        p.click_on("#b");
        assert!(p.navigations().is_empty(), "930 is no time");
        p.click_on("#t");
        p.eval("t.value = ''");
        p.type_text("9.30");
        p.key(Key::Enter);
        assert_eq!(p.navigations(), [("https://f.test/s?d=2026-12-24&t=09%3A30".into(), false)]);
    });
}

#[test]
fn a_field_suggests_its_datalist() {
    let html = format!(
        "{LOG}<input id=i list=l><datalist id=l><option value=Berlin><option value=Bern>Schweiz</option><option value=Rom><option value=Ber disabled></datalist><input id=n>
        <script>i.oninput=()=>note('input',i.value);i.onchange=()=>note('change',i.value)</script>"
    );
    with(&html, |p| {
        let seen = |p: &mut Page| {
            let last = p.updates.iter().rev().find_map(|u| match u {
                Update::Popup(x) => Some(x.clone()),
                _ => None,
            });
            p.updates.clear();
            last.flatten().map(|x| x.options.into_iter().map(|o| o.0).collect::<Vec<_>>())
        };
        p.click_on("#i");
        p.type_text("ber");
        p.updates.clear();
        p.key(Key::Down);
        assert_eq!(seen(p).unwrap(), ["Berlin", "Bern  Schweiz"]);
        p.send(Command::Choose(Some(1)));
        assert_eq!(p.eval("i.value+' '+log.slice(-2).join()"), "Bern input:Bern,change:Bern");
        // Without any it is an arrow like others.
        p.click_on("#n");
        p.updates.clear();
        p.key(Key::Down);
        assert_eq!(seen(p), None);
    });
}

/// Neither a control of that name nor a method of the page is in the way.
#[test]
fn a_list_can_show_nothing() {
    let html = "<form id=f action='https://f.test/s'><input name=q value=1><select id=s name=s><option>One<option>Two</select></form><script>0</script>";
    with(html, |p| {
        // The text of a page has all options in it, whatever its lists show.
        let runs = |p: &mut Page| p.s.paint(|l, f, _| l.display_list(f, lean_paint::Rect::new(0.0, 0.0, 600.0, 400.0)).text_runs().len()).unwrap();
        let before = runs(p);
        assert_eq!(p.eval("s.selectedIndex = -1; [s.value, s.selectedIndex, s.selectedOptions.length].join()"), ",-1,0");
        assert_eq!(runs(p), before - 1);
        p.eval("f.submit()");
        assert_eq!(p.navigations(), [("https://f.test/s?q=1".into(), false)]);
        // Until something is chosen, or the form is as it was.
        assert_eq!(p.eval("s.selectedIndex = 1; s.value"), "Two");
        assert_eq!(runs(p), before);
        assert_eq!(p.eval("s.selectedIndex = -1; f.reset(); s.value"), "One");
        assert_eq!(runs(p), before);
    });
}

#[test]
fn sizes_are_told_without_zoom() {
    let html = "<body style='margin:0'><div id=o style='zoom:2;position:relative'>\
        <div id=a style='width:100px;height:40px;margin-left:10px;border:1px solid;overflow:auto'><p style='margin:0;height:300px'></div></div><script>0</script>";
    with(html, |p| {
        assert_eq!(p.eval("[a.offsetWidth, a.offsetHeight, a.offsetLeft, a.clientWidth, a.scrollHeight].join()"), "102,42,10,100,300");
        assert_eq!(p.eval("[a.currentCSSZoom, document.body.currentCSSZoom, a.getBoundingClientRect().width].join()"), "2,1,204");
        assert_eq!(p.eval("a.scrollTop = 30; a.scrollTop"), "30");
        assert_eq!(p.eval("a.scrollTop = 9999; a.scrollTop"), "260");
        assert_eq!(p.eval("document.createElement('p').currentCSSZoom"), "1");
    });
}

#[test]
fn offsets_know_nothing_of_transforms() {
    let html = "<body style='margin:0'><div id=w style='position:relative;display:flex;width:100px;transform:translateX(7px) scale(2)'>\
        <div id=a style='width:100px;height:10px;flex-shrink:0;position:relative'></div>\
        <div id=b style='width:100px;height:10px;flex-shrink:0;position:relative;transform:translate3d(-100px,5px,0) scale(.5)'><span id=c>x</span></div></div>\
        <div style='overflow:auto;height:50px;position:relative;transform:rotate(90deg)' id=s><p style='margin:20px 0 300px'><i id=i>y</i></div><script>0</script>";
    with(html, |p| {
        assert_eq!(p.eval("[a.offsetLeft, b.offsetLeft, b.offsetTop, b.offsetWidth, c.offsetLeft, w.offsetLeft].join()"), "0,100,0,100,0,0");
        assert_eq!(p.eval("[b.getBoundingClientRect().width, c.offsetWidth * 1 === Math.round(c.getBoundingClientRect().width)].join()"), "100,true");
        assert_eq!(p.eval("const t = i.offsetTop; s.scrollTop = 15; [t === i.offsetTop, t >= 20 && t < 24].join()"), "true,true");
    });
}

#[test]
fn drawings_follow_variables_in_attributes() {
    let html = "<style>:root{--c:#f00}</style><p>x</p><svg id=s width=20 height=20><rect width=20 height=20 fill='var(--c)'/></svg><script>0</script>";
    with(html, |p| {
        let before = drawn(p);
        p.eval("document.documentElement.style.setProperty('--c', '#00f')");
        assert_ne!(drawn(p), before);
    });
}

#[test]
fn script_submits_a_form_with_a_control_named_submit() {
    let html = "<form id=f action='https://f.test/s'><input name=q value=1><button name=submit value=go id=b>go</button></form>\
        <form id=g action='https://g.test/s'><input name=q value=2></form><script>g.submit = () => document.title = 'own'</script>";
    with(html, |p| {
        p.eval("f.requestSubmit(b)");
        assert_eq!(p.navigations(), [("https://f.test/s?q=1&submit=go".into(), false)]);
        p.updates.clear();
        p.eval("g.requestSubmit()");
        assert_eq!(p.navigations(), [("https://g.test/s?q=2".into(), false)]);
        assert_eq!(p.eval("document.title"), "");
    });
}

#[test]
fn links_forms_and_prevention() {
    let html = "<a id=a href='https://a.test/x'>a</a> <a id=b href='https://b.test/' target=_blank>b</a> \
        <a id=c href='https://c.test/' onclick='return false'>c</a> <a id=j href='javascript:document.title=1'>j</a>
        <form id=f action='https://f.test/s?old=1'><input name=q id=q><input type=hidden name=h value='1 2'><button id=go name=b value=v>go</button></form>
        <form id=g action='https://g.test/' method=post><input name=q id=r></form>";
    with(&format!("{html}<script>0</script>"), |p| {
        p.click_on("#a");
        p.click_on("#b");
        p.click_on("#c");
        p.click_on("#j");
        assert_eq!(p.navigations(), [("https://a.test/x".into(), false), ("https://b.test/".into(), true)]);
        p.updates.clear();
        p.click_on("#q");
        p.type_text("a&b");
        p.key(Key::Enter);
        assert_eq!(p.navigations(), [("https://f.test/s?q=a%26b&h=1+2&b=v".into(), false)]);
        p.updates.clear();
        p.eval("f.onsubmit=e=>e.preventDefault()");
        p.click_on("#go");
        assert!(p.navigations().is_empty());
        p.click_on("#r");
        p.type_text("ö");
        p.key(Key::Enter);
        let post = p.updates.iter().find_map(|u| match u {
            Update::Navigate { to, .. } => to.post.clone(),
            _ => None,
        });
        assert_eq!(post.unwrap().bytes, b"q=%C3%B6");
        p.updates.clear();
        p.eval("document.querySelector('#a').click()");
        p.eval("location.href='https://l.test/'");
        assert_eq!(p.navigations().len(), 2);
    });
}

#[test]
fn pages_without_scripts_answer_too() {
    with(
        "<a href='#x'>jump</a><form action='https://f.test/'><input name=q></form><p style='margin-top:900px' id=x>there</p><p style='height:900px'>",
        |p| {
            assert!(!p.s.has_scripts());
            p.click(5.0, 10.0);
            let ups = std::mem::take(&mut p.updates);
            assert!(ups.iter().any(|u| matches!(u, Update::SameDocument { push: true, state: 1, url } if url.ends_with("#x"))));
            assert!(ups.iter().any(|u| matches!(u, Update::ScrollTo(_, y) if *y > 800.0)));
            // Back to the top.
            p.send(Command::Scroll(0.0, 0.0));
            p.click(20.0, 32.0);
            p.type_text("hi");
            p.key(Key::Enter);
            assert_eq!(p.navigations(), [("https://f.test/?q=hi".into(), false)]);
        },
    );
}

#[test]
fn timers_run_and_sleep_when_hidden() {
    with(
        "<p id=t>0</p><script>let n=0,f=0;setInterval(()=>{t.textContent='tick '+(++n)},20);(function g(){f++;requestAnimationFrame(g)})()</script>",
        |p| {
            let until = Instant::now() + Duration::from_millis(400);
            while Instant::now() < until {
                let now = Instant::now();
                if p.s.wake_at(now).is_some_and(|t| t <= now) {
                    p.s.run(now);
                }
                p.s.animate();
                p.s.refresh();
                std::thread::sleep(Duration::from_millis(2));
            }
            let n: u32 = p.eval("n").parse().unwrap();
            assert!((10..=21).contains(&n), "{n}");
            assert!(p.s.wants_animation());
            p.now = Instant::now();
            p.send(Command::Visible(false));
            assert!(!p.s.wants_animation());
            let now = Instant::now();
            p.s.run(now);
            assert!(p.s.wake_at(now).unwrap() >= now + Duration::from_millis(900));
            p.send(Command::Freeze);
            assert!(p.s.is_frozen());
            assert_eq!(p.s.wake_at(Instant::now() + Duration::from_secs(9)), None);
            let m = p.s.memory();
            assert_eq!((m.fonts, m.images_decoded), (0, 0));
            p.send(Command::Visible(true));
            assert!(p.s.wake_at(p.now).is_some());
        },
    );
}

#[test]
fn history_and_scrolling_of_a_document() {
    let html = format!(
        "{LOG}<div style='height:3000px'></div><p id=low>low</p><script>
        addEventListener('popstate',e=>note('pop',JSON.stringify(e.state)));addEventListener('scroll',()=>note('scroll',scrollY))</script>"
    );
    with(&html, |p| {
        p.eval("scrollTo(0,500)");
        assert!(p.updates.contains(&Update::ScrollTo(0.0, 500.0)));
        p.send(Command::Scroll(0.0, 500.0));
        assert_eq!(p.eval("log.join()+document.querySelector('#low').getBoundingClientRect().y"), "scroll:5002516");
        p.updates.clear();
        p.eval("document.querySelector('#low').scrollIntoView()");
        assert!(p.updates.iter().any(|u| matches!(u, Update::ScrollTo(_, y) if *y > 2500.0)), "{:?}", p.updates);
        p.eval("history.replaceState({a:1},'')");
        p.eval("location.hash='z'");
        assert_eq!(p.eval("log.at(-1)"), "pop:null");
        assert!(p.updates.iter().any(|u| matches!(u, Update::SameDocument { push: true, state: 1, .. })));
        let first = p.eval("location.href.split('#')[0]");
        p.send(Command::Travel { url: first, state: 0 });
        assert_eq!(p.eval("log.at(-1)+location.hash"), "pop:{\"a\":1}");
    });
}

#[test]
fn changes_of_every_kind_reach_the_screen() {
    with(
        "<style>.r{width:50px;height:50px} .big{height:300px} #i{height:120px} p~p{height:77px}</style><div id=d class=r></div><script>0</script>",
        |p| {
            let h = |p: &mut Page| p.eval("Math.round(document.body.getBoundingClientRect().height)");
            assert_eq!(h(p), "50");
            p.eval("d.className='r big'");
            assert_eq!(h(p), "300");
            p.eval("d.className='';d.id='i';void(window.e=document.querySelector('#i'))");
            assert_eq!(h(p), "120");
            p.eval("e.remove()");
            assert_eq!(h(p), "0");
            p.eval("document.body.innerHTML='<p style=\"margin:0\">a<p style=\"margin:0\">b'");
            assert_eq!(h(p), "97");
            p.eval("document.querySelector('p').remove()");
            assert_eq!(h(p), "20");
            p.eval("document.head.insertAdjacentHTML('beforeend','<style>p{height:200px}</style>')");
            assert_eq!(h(p), "200");
        },
    );
}

/// The incremental update must look like a page made from scratch.
#[test]
fn refresh_equals_a_fresh_layout() {
    let html = "<style>.a{color:red} .b{padding:4px} .a+.b{margin:3px} li:nth-child(odd){font-size:20px} #x{border:2px solid} :empty{height:9px}</style>
        <ul id=l><li>one<li class=a>two<li class=b>three</ul><script>0</script>";
    with(html, |p| {
        let steps = [
            "l.children[0].className='a'", "l.children[1].className='b'", "l.append(l.firstChild)", "l.children[1].id='x'",
            "l.children[1].id=''", "l.children[2].textContent=''", "l.insertBefore(document.createElement('li'),l.firstChild).textContent='new'",
            "l.children[1].remove()", "l.firstChild.firstChild.data='changed text'", "l.classList.toggle('b')",
        ];
        for step in steps {
            p.eval(&format!("void({step})"));
            let lists = |p: &mut Page| {
                p.s.paint(|l, f, _| format!("{:?}", l.display_list(f, lean_paint::Rect::new(0.0, 0.0, 600.0, 400.0)))).unwrap()
            };
            let now = lists(p);
            // Another size and back is a full restyle.
            let size = |w: f32| Command::Resize(Viewport { width: w, height: 400.0, device_pixel_ratio: 1.0 });
            p.send(size(500.0));
            p.send(size(600.0));
            assert_eq!(now, lists(p), "after {step}");
        }
    });
}

#[test]
fn an_endless_script_is_cancelled() {
    let client = Arc::new(Client::new(Default::default()));
    let url = data("<p>x</p><script>for(;;);</script>");
    let mut arrived = Arrived::fetch(&client, &Navigation::to(url), options()).unwrap();
    let cancel = Cancel::default();
    let other = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        other.cancel();
    });
    let t = Instant::now();
    assert!(PageSession::open(&mut arrived, None, None, true, &cancel).is_none());
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
}

/// Any sequence of input is survived.
#[test]
fn random_input() {
    let html = "<style>*:hover{outline:1px solid}</style><input id=i value=abc><input type=checkbox id=c><label for=c>l</label><textarea id=t>x
y</textarea><select id=s><option>1<option>2</select><details><summary>s</summary>t</details><form id=f><input name=a type=password><input type=radio name=q><input type=radio name=q><button>go</button><input type=reset></form><a href='#t'>j</a><p tabindex=0 id=p>para</p>
        <script>
        let k=0;
        for (const e of ['click','keydown','input','focusin','mouseover','mousedown','wheel']) addEventListener(e, ev => {
          k++;
          const all=document.body.children, n=all[k*7%all.length];
          if (k%11==0) ev.preventDefault();
          if (k%13==0) n?.remove();
          if (k%5==0) document.body.append(n ?? 'x');
          if (k%17==0) i.value='\u{1F600}'.repeat(k%4);
          if (k%19==0) document.activeElement?.blur();
          if (k%23==0) t.focus();
          if (k%29==0) i.setSelectionRange(1,3);
          if (k%31==0) document.body.innerHTML+='<input autofocus value=q><b>z';
        }, {passive:false});
        </script>";
    for scripts in [true, false] {
        let mut o = options();
        o.load.scripts.enabled = scripts;
        with_options(html, o, |p| {
            let mut seed = 0x2545_f491_4f6c_dd1du64;
            let mut next = |n: u64| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed % n
            };
            let keys = [
                Key::Enter, Key::Escape, Key::Tab, Key::Backspace, Key::Delete, Key::Left, Key::Right, Key::Up, Key::Down,
                Key::Home, Key::End, Key::PageUp, Key::PageDown, Key::F(5), Key::Text(" ".into()), Key::Text("a".into()),
                Key::Text("v".into()), Key::Text("x".into()), Key::Text("👩‍👩‍👧".into()), Key::Text(String::new()),
            ];
            for _ in 0..1500 {
                let point = (next(700) as f32 - 50.0, next(500) as f32 - 50.0);
                let m = next(16);
                let m = if next(3) == 0 { m } else { 0 };
                let mods = Mods { shift: m & 1 > 0, ctrl: m & 2 > 0, alt: m & 4 > 0, meta: m & 8 > 0 };
                let command = match next(12) {
                    0 | 1 => Command::Mouse { kind: MouseKind::Move, point, mods },
                    2 | 3 => Command::Mouse { kind: MouseKind::Down(next(4) as u8), point, mods },
                    4 | 5 => Command::Mouse { kind: MouseKind::Up(next(4) as u8), point, mods },
                    6 => Command::Wheel { point, delta: (0.0, 30.0), mods, notched: true },
                    7 => Command::Choose((next(3) > 0).then(|| next(4) as usize)),
                    8 => match next(5) {
                        0 => Command::Visible(false),
                        1 => Command::Freeze,
                        2 => Command::Resize(Viewport { width: next(900) as f32, height: next(9) as f32 * 80.0, device_pixel_ratio: 2.0 }),
                        3 => Command::Scroll(0.0, next(300) as f32),
                        _ => Command::Mouse { kind: MouseKind::Leave, point, mods },
                    },
                    _ => Command::Key {
                        key: keys[next(keys.len() as u64) as usize].clone(),
                        mods,
                        down: next(4) > 0,
                        paste: Some("päste\nd".into()),
                    },
                };
                p.s.command(command, p.now);
                if next(3) == 0 {
                    p.s.refresh();
                    p.s.overlay();
                }
                if next(6) == 0 {
                    p.s.command(Command::Visible(true), p.now);
                    p.s.run(p.now);
                }
            }
        });
    }
}

/// Even when the network was faster than the start of the engine.
#[test]
fn async_scripts_run_after_the_ones_in_front() {
    let early = "<script async src='data:text/javascript,log.push(typeof%20first)'></script>";
    with(&format!("{LOG}<script>var first=1</script>{early}<script>var second=1</script>"), |p| {
        // It comes from another thread.
        let end = Instant::now() + Duration::from_secs(10);
        while p.eval("log.length") == "0" && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
            p.settle();
        }
        assert_eq!(p.eval("log.join()"), "number");
    });
}

fn page_size(p: &Page) -> lean_layout::Size {
    p.s.paint(|l, _, _| l.content_size()).unwrap()
}

fn drawn(p: &Page) -> String {
    p.s.paint(|l, f, _| format!("{:?}", l.display_list(f, lean_paint::Rect::new(0.0, 0.0, 600.0, 400.0)))).unwrap()
}

/// Scripts that measure while they change things get the right answers, and
/// the page afterwards looks like one made from scratch.
#[test]
fn measuring_scripts_leave_a_correct_page() {
    let html = "<style>.a{height:30px} .b{padding:4px} .a+.b{margin:3px} li:nth-child(odd){font-size:20px} li:hover{height:55px}
        .box{container-type:inline-size;width:300px} @container (max-width:200px){p{height:44px}} :empty{height:9px}</style>
        <ul id=l><li>one<li class=a>two<li class=b>three</ul><div id=c class=box><p id=q>q</p></div>
        <svg id=s width=20 height=20><rect id=r width=4 height=4 /></svg>
        <script>const h=(e)=>Math.round(e.getBoundingClientRect().height);onmousemove=()=>{l.lang=h(l)}</script>";
    with(html, |p| {
        assert_eq!(p.eval("h(q)"), "20");
        assert_eq!(p.eval("c.style.width='150px';h(q)+' '+getComputedStyle(q).height"), "44 44px");
        // Only styles are asked for.
        assert_eq!(p.eval("c.style.width='300px';getComputedStyle(q).lineHeight;c.style.width='100px';h(q)"), "44");
        p.mouse(MouseKind::Move, 100.0, 5.0 + 16.0);
        let steps = [
            "l.children[0].className='a';h(l);l.children[1].className='b';h(l)",
            "h(l);l.append(l.firstChild);h(l);l.firstChild.remove();h(l)",
            "for(let i=0;i<40;i++){const n=document.createElement('li');n.textContent=i;l.prepend(n);if(i%3==0)h(l);if(i%2)n.remove()}",
            "h(s);r.setAttribute('width',9);h(s);l.innerHTML='';h(l)",
            "h(l);l.innerHTML='<li>x<li>y<li>z'",
            "c.style.width='400px';h(c);l.firstChild.firstChild.data='new'",
        ];
        for step in steps {
            p.eval(&format!("{{{step}}};0"));
            let now = drawn(p);
            let size = |w: f32| Command::Resize(Viewport { width: w, height: 400.0, device_pixel_ratio: 1.0 });
            p.send(size(500.0));
            p.send(size(600.0));
            assert_eq!(now, drawn(p), "after {step}");
        }
        // The pointer has moved over an element: the script sees that.
        p.mouse(MouseKind::Move, 300.0, 390.0);
        let before = p.eval("h(l.firstChild)");
        let (x, y) = p.at("li");
        p.mouse(MouseKind::Move, x, y);
        assert_ne!(p.eval("h(l.firstChild)"), before);
        assert_eq!(p.eval("h(l.firstChild)"), "55");
        assert_eq!(p.eval("l.lang==h(l)"), "true");
    });
}

/// `@container` rules follow the size of the container without a script, too.
#[test]
fn containers_follow_the_window() {
    let html = "<style>main{container-type:inline-size} p{margin:0;height:10px} @container (min-width:550px){p{height:70px}}</style><main><p>x</p></main><b id=b>end</b>";
    with(html, |p| {
        let y = |p: &mut Page| p.s.paint(|l, _, _| l.content_size().height).unwrap();
        p.send(Command::Resize(Viewport { width: 600.0, height: 50.0, device_pixel_ratio: 1.0 }));
        assert_eq!(y(p), 90.0);
        p.send(Command::Resize(Viewport { width: 500.0, height: 10.0, device_pixel_ratio: 1.0 }));
        assert_eq!(y(p), 30.0);
    });
}

/// Pictures move and change with the elements around them.
#[test]
fn drawings_follow_updates() {
    let html = "<style>svg{width:20px;height:20px} .big{padding:10px} .ink{fill:oklch(60% .2 30)} body[lang] rect{stroke:red}</style><p id=a>a</p><svg id=s viewBox='0 0 4 4' fill=currentColor><rect id=r width=4 height=4 /></svg><p>b</p><script>0</script>";
    with(html, |p| {
        let steps = [
            "a.textContent='longer '.repeat(90)", "s.style.color='red'", "r.setAttribute('width',2)", "a.className='big'",
            "r.setAttribute('class','ink')", "document.body.lang='x'",
            "s.innerHTML='<circle r=2 />'", "(window.k=s).remove()", "document.body.append(k)", "k.style.width='70px'",
        ];
        for step in steps {
            let before = drawn(p);
            p.eval(&format!("void({step})"));
            let now = drawn(p);
            assert_ne!(now, before, "{step}");
            let size = |w: f32| Command::Resize(Viewport { width: w, height: 400.0, device_pixel_ratio: 1.0 });
            p.send(size(500.0));
            p.send(size(600.0));
            assert_eq!(now, drawn(p), "after {step}");
        }
    });
}

#[test]
fn the_topmost_box_is_hit() {
    let html = format!(
        "{LOG}<style>div,a,span{{position:absolute;width:100px;height:50px}} a{{position:static;width:auto}}</style>
        <div id=low style='top:0'>l</div><div id=high style='top:0;left:50px;z-index:2'>h</div>
        <div id=glass style='top:0;z-index:9;pointer-events:none'></div>
        <div id=clip style='top:100px;overflow:hidden'><div id=out style='top:60px'>o</div></div>
        <div id=fix style='position:fixed;top:200px;left:0'>f</div>
        <p style='position:absolute;top:300px;left:0;margin:0;width:120px'>some <a id=link href='#x'>words that wrap</a></p><script>
        addEventListener('mousedown',e=>note(e.target.id||e.target.tagName))</script>"
    );
    with(&html, |p| {
        let mut hit = |x, y| {
            p.mouse(MouseKind::Down(0), x, y);
            p.mouse(MouseKind::Up(0), x, y);
            p.eval("log.at(-1)")
        };
        assert_eq!(hit(10.0, 10.0), "low");
        assert_eq!(hit(70.0, 10.0), "high");
        assert_ne!(hit(10.0, 170.0), "out");
        assert_eq!(hit(10.0, 210.0), "fix");
        // Both lines of a wrapped link, not the start of the first line.
        assert_eq!(hit(70.0, 310.0), "link");
        assert_eq!(hit(10.0, 330.0), "link");
        assert_eq!(hit(5.0, 310.0), "P");
    });
}

#[test]
fn boxes_scroll_under_the_wheel() {
    let html = format!(
        "{LOG}<div id=box style='width:200px;height:100px;overflow:auto'><p id=q style='margin:0;height:50px'>q</p><div style='height:300px'></div><p id=end style='margin:0;height:50px'>e</p></div>
        <div style='height:3000px'></div><script>box.addEventListener('scroll',()=>note('scroll',box.scrollTop))</script>"
    );
    with(&html, |p| {
        let wheel = |p: &mut Page, dy| {
            p.updates.clear();
            p.now += Duration::from_secs(1);
            p.mouse(MouseKind::Move, 20.0, 20.0);
            p.send(Command::Wheel { point: (20.0, 20.0), delta: (0.0, dy), mods: Mods::default(), notched: true });
        };
        let page_scrolls = |p: &Page| p.updates.iter().any(|u| matches!(u, Update::WheelDefault { .. }));
        assert_eq!(p.eval("box.scrollHeight+' '+box.clientHeight"), "400 100");
        wheel(p, 60.0);
        assert!(!page_scrolls(p));
        assert_eq!(p.eval("box.scrollTop+' '+q.getBoundingClientRect().y+' '+log.join()"), "60 -60 scroll:60");
        wheel(p, 9000.0);
        assert_eq!(p.eval("box.scrollTop"), "300");
        // At its end the page goes on.
        wheel(p, 60.0);
        assert!(page_scrolls(p));
        // The offset outlives a change of the page.
        p.eval("q.textContent='changed'");
        assert_eq!(p.eval("box.scrollTop+' '+end.getBoundingClientRect().y"), "300 50");
        p.eval("box.scrollTop=10");
        assert_eq!(p.eval("box.scrollTop+' '+log.at(-1)"), "10 scroll:10");
        p.eval("end.scrollIntoView()");
        assert_eq!(p.eval("box.scrollTop"), "300");
    });
}

#[test]
fn text_is_selected_and_copied() {
    let html = "<style>p{margin:0;height:20px}</style><p>first line</p><p>second line</p><p style='user-select:none'>x</p><script>0</script>";
    with(html, |p| {
        p.mouse(MouseKind::Down(0), 0.0, 10.0);
        p.mouse(MouseKind::Move, 590.0, 30.0);
        assert!(p.s.overlay().selection.len() >= 2);
        p.mouse(MouseKind::Up(0), 590.0, 30.0);
        p.key_with(Key::Text("c".into()), Mods { meta: true, ..Mods::default() });
        let copied = p.updates.iter().rev().find_map(|u| match u {
            Update::Clipboard(t) => Some(t.clone()),
            Update::Copied(both) => Some(both.0.clone()),
            _ => None,
        });
        assert_eq!(copied.as_deref().map(str::trim_end), Some("first line\nsecond line"));
        p.click(300.0, 200.0);
        assert!(p.s.overlay().selection.is_empty());
        // Two clicks take the word.
        p.click(5.0, 10.0);
        p.click_again(5.0, 10.0);
        p.updates.clear();
        p.key_with(Key::Text("c".into()), Mods { meta: true, ..Mods::default() });
        assert!(p.updates.contains(&Update::Clipboard("first".into())), "{:?}", p.updates);
    });
}

/// Pages go on as before when memory was taken from them.
#[test]
fn memory_pressure_is_not_seen() {
    use lean_mem::MemoryPressure as P;
    let html = "<style>.a{width:50px}.b{width:70px}</style><p id=p class=a>some text</p><script>let n=0;let held={big:'x'}</script>";
    with(html, |p| {
        let nothing = lean_shell::relieve(P::None, None, Some(&mut p.s));
        assert!(nothing.steps.is_empty());
        for (level, class, width) in [(P::Moderate, "b", "70"), (P::Critical, "a", "50"), (P::Critical, "b", "70")] {
            let relief = lean_shell::relieve(level, None, Some(&mut p.s));
            assert_eq!(relief.steps.len(), 5, "{relief:?}");
            assert_eq!(p.eval(&format!("p.className='{class}';p.offsetWidth")), width);
            assert_eq!(p.eval("held.big + document.querySelectorAll('p').length"), "x1");
            assert!(p.shows("some text"));
        }
    });
}

/// Whatever happens first after the style sheets were dropped: the page looks
/// like one that kept them.
#[test]
fn dropped_style_sheets_come_back() {
    use lean_mem::MemoryPressure as P;
    let html = "<link rel=stylesheet href='data:text/css,.a{width:50px}.b{width:270px}p:hover{height:90px}@container(min-width:200px){i{display:block;height:33px}}'>
        <style>p{container-type:inline-size;margin:0}</style><p id=p class=b>text <i id=i>more</i></p><script>0</script>";
    type Act = fn(&mut Page);
    let acts: [Act; 5] = [
        |p| drop(p.eval("p.className='a'")),
        |p| assert_eq!(p.eval("p.className='a'; i.offsetHeight + ' ' + getComputedStyle(p).width"), p.eval("i.offsetHeight + ' 50px'")),
        |p| p.mouse(MouseKind::Move, 5.0, 5.0),
        |p| p.s.command(Command::Resize(lean_shell::Viewport { width: 150.0, ..options().load.viewport }), Instant::now()),
        |p| drop(p.eval("p.append(document.createElement('i'))")),
    ];
    for (n, act) in acts.into_iter().enumerate() {
        let look = |relieved: bool| {
            let mut out = String::new();
            with(html, |p| {
                for level in [P::Critical, P::Critical].into_iter().filter(|_| relieved) {
                    lean_shell::relieve(level, None, Some(&mut p.s));
                }
                act(p);
                p.settle();
                out = drawn(p);
            });
            out
        };
        assert_eq!(look(true), look(false), "{n}");
    }
}

#[test]
fn observers_follow_the_layout() {
    let html = format!(
        "{LOG}<div id=box style='width:50%;height:30px;padding:5px'></div>
        <div id=port style='height:100px;overflow:auto'><div style='height:150px'></div><p id=in style='margin:0;height:20px'></p></div>
        <div style='height:1000px'></div><p id=low style='margin:0;height:20px'></p><script>
        new ResizeObserver(l=>note('size',l.map(e=>e.contentRect.width+'x'+e.contentRect.height))).observe(box);
        const seen=new IntersectionObserver(l=>l.forEach(e=>note(e.target.id,e.isIntersecting)));
        for (const id of ['box','in','low']) seen.observe(document.getElementById(id));</script>"
    );
    with(&html, |p| {
        let log = |p: &mut Page| p.eval("log.splice(0).join()");
        assert_eq!(log(p), "size:300x30,box:true,in:false,low:false");
        p.eval("box.style.height='40px'");
        assert_eq!(log(p), "size:300x40");
        p.send(Command::Resize(Viewport { width: 500.0, height: 400.0, device_pixel_ratio: 1.0 }));
        assert_eq!(log(p), "size:250x40");
        p.eval("port.scrollTop=100");
        assert_eq!(log(p), "in:true");
        p.send(Command::Scroll(0.0, 900.0));
        assert_eq!(log(p), "box:false,in:false,low:true");
        assert_eq!(p.eval("scrollY+' '+document.documentElement.scrollTop"), "900 900");
        assert!(!p.s.wants_animation(), "nothing is new");
    });
}

#[test]
fn script_scrolls_at_once() {
    let html = "<div id=a style='height:100px;overflow:hidden'><div style='height:500px'></div><p id=end style='margin:0;height:20px'></p></div>
        <div id=b style='position:fixed;top:7px;left:3px;width:10px;height:10px;transform:scale(2)'></div><div style='height:2000px'></div><script>0</script>";
    with(html, |p| {
        assert_eq!(p.eval("scrollTo(0,1e9);scrollY"), "1700");
        assert_eq!(p.eval("scrollBy({top:-20});scrollY"), "1680");
        assert_eq!(p.eval("a.getBoundingClientRect().y"), "-1680");
        assert_eq!(p.eval("const r=b.getBoundingClientRect();[r.x,r.y,r.width,b.offsetWidth]+''").split(',').take(3).collect::<Vec<_>>(), ["-2", "2", "20"]);
        assert_eq!(p.eval("end.scrollIntoView({block:'end'});a.scrollTop+' '+end.getBoundingClientRect().bottom"), "420 100");
        assert_eq!(p.eval("a.scrollTo(0,10);a.scrollTop+' '+a.scrollHeight+' '+a.clientHeight"), "10 520 100");
        assert_eq!(p.eval("scrollTo(0,300);let n=0;addEventListener('scroll',()=>n++);scrollTo(0,200);scrollTo(0,100);n"), "0");
        assert_eq!(p.eval("n"), "1", "one event for a frame");
    });
}

/// What the user types changes the document without script; neither styles nor
/// layout may start over for it.
#[test]
fn typing_stays_cheap_for_pages_with_scripts() {
    let html = "<input id=i style='width:200px'><p id=p>x</p><script>
        i.oninput = () => p.offsetWidth; new ResizeObserver(() => 0).observe(p); p.getBoundingClientRect();</script>";
    with(html, |p| {
        p.click_on("#i");
        p.type_text("a");
        let before = p.s.rebuilt();
        p.type_text("bcd");
        assert_eq!(p.s.rebuilt(), before);
        assert_eq!(p.eval("i.value"), "abcd");
    });
}

#[test]
fn builtin_text_and_window_attributes_in_the_bridge() {
    with("<script>const widthGetter = Object.getOwnPropertyDescriptor(window, 'innerWidth').get</script>", |p| {
        assert_eq!(p.eval("String(print)"), "function print() { [native code] }");
        assert_eq!(
            p.eval("String(Object.getOwnPropertyDescriptor(Document.prototype, 'hidden').get)"),
            "function get hidden() { [native code] }"
        );
        p.eval("window.outerWidth = 17");
        p.send(Command::Resize(Viewport { width: 413.0, height: 400.0, device_pixel_ratio: 1.0 }));
        assert_eq!(
            p.eval("[widthGetter(), innerWidth, outerWidth, Object.getOwnPropertyDescriptor(window, 'innerWidth').get === widthGetter].join()"),
            "413,413,17,true"
        );
    });
}

/// Sheets for another window are fetched when it has that size.
#[test]
fn media_sheets_after_a_resize() {
    let html = "<link rel=stylesheet media='(max-width:500px)' href='data:text/css,@import%20url(\"data:text/css,.b%7Bdisplay:none%7D\");.a%7Bdisplay:none%7D'>
        <link rel=stylesheet media=print href='data:text/css,.c%7Bdisplay:none%7D'><p class=a>first<p class=b>second<p class=c>third";
    for script in ["", "<script>1</script>"] {
        with(&format!("{html}{script}"), |p| {
            assert!(p.shows("first") && p.shows("second"));
            for (width, small) in [(400.0, true), (700.0, false), (300.0, true)] {
                p.send(Command::Resize(Viewport { width, height: 400.0, device_pixel_ratio: 1.0 }));
                let end = Instant::now() + Duration::from_secs(3);
                while p.shows("second") == small && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(2));
                    p.settle();
                }
                assert_eq!((p.shows("first"), p.shows("second"), p.shows("third")), (!small, !small, true), "{width}");
            }
        });
    }
}

#[test]
fn smooth_scrolling_takes_time() {
    let html = "<body style='margin:0'><div id=box style='height:100px;overflow:auto'><div style='height:1000px'></div></div>
        <div style='height:3000px'></div><p id=p>p</p><script>let n = 0; onscroll = () => n++; box.onscroll = () => n++</script>";
    with(html, |p| {
        let steps = |p: &mut Page| {
            let mut all = Vec::new();
            let end = Instant::now() + Duration::from_secs(3);
            while p.s.wants_animation() && Instant::now() < end {
                p.s.animate();
                p.s.refresh();
                for u in p.s.take_updates() {
                    if let Update::ScrollTo(x, y) = u {
                        all.push(y);
                        // As the browser does.
                        p.s.command(Command::Scroll(x, y), Instant::now());
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            all
        };
        assert_eq!(p.eval("scrollTo({ top: 900, behavior: 'smooth' }); scrollY"), "0");
        let all = steps(p);
        assert!(all.len() > 10 && all.is_sorted() && all[1] < 500.0 && all.last() == Some(&900.0), "{all:?}");
        assert!(p.eval("n").parse::<i32>().unwrap() > 10);
        assert_eq!(p.eval("scrollTo({ top: 0, behavior: 'instant' }); scrollY"), "0");
        steps(p);
        // An element, and one that is brought into view.
        assert_eq!(p.eval("box.scrollTo({ top: 500, behavior: 'smooth' }); p.scrollIntoView({ behavior: 'smooth' }); box.scrollTop + scrollY"), "0");
        let all = steps(p);
        assert_eq!(p.eval("box.scrollTop"), "500");
        assert!(all.len() > 10 && *all.last().unwrap() > 2000.0, "{all:?}");
        // The user comes first, and so does another call.
        p.eval("scrollTo({ top: 0, behavior: 'smooth' })");
        p.s.animate();
        p.send(Command::Scroll(0.0, 1234.0));
        steps(p);
        assert_eq!(p.eval("scrollY"), "1234");
        p.eval("scrollTo({ top: 0, behavior: 'smooth' }); scrollTo(0, 50)");
        steps(p);
        assert_eq!(p.eval("scrollY"), "50");
        // The browser may say where the page was before it has heard of the first step.
        p.eval("scrollTo({ top: 900, behavior: 'smooth' })");
        p.s.animate();
        p.send(Command::Scroll(0.0, 50.0));
        steps(p);
        assert_eq!(p.eval("scrollY"), "900");
    });
}

/// A field in a dialog that is closed would take the keys from the page.
#[test]
fn only_what_is_there_gets_the_focus_at_first() {
    for (html, focus) in [
        ("<dialog><input id=a autofocus></dialog><input id=b>", "BODY"),
        ("<dialog><input id=a autofocus></dialog><p><input id=b autofocus>", "INPUTb"),
        ("<div style='display:none'><input id=a autofocus></div>", "BODY"),
    ] {
        with(&format!("{html}<script>0</script>"), |p| assert_eq!(p.eval("document.activeElement.tagName + document.activeElement.id"), focus, "{html}"));
    }
}

/// Content that is far away is not laid out until someone comes near it or
/// asks for it, and what is seen stays in its place.
#[test]
fn far_content_waits() {
    let mut html = String::from(
        "<style>section { content-visibility: auto; contain-intrinsic-height: 50px }
         h2, p { margin: 0; height: 20px }</style>",
    );
    for i in 0..500 {
        html += &format!("<section><h2 id=h{i}>{i}</h2><p>a<p>b<p>c<p id=p{i}>d</section>");
    }
    for script in ["", "<script>0</script>"] {
        with(&format!("{html}{script}"), |p| {
            let sections = |p: &mut Page| page_size(p).height;
            let first = sections(p);
            assert!((25_000.0..26_000.0).contains(&first), "{first}");
            let shown = |p: &Page, y: f32| {
                p.s.paint(|l, f, _| format!("{:?}", l.display_list(f, lean_paint::Rect::new(0.0, y, 600.0, 400.0))).len()).unwrap()
            };
            let (empty, full) = (shown(p, 20_000.0), shown(p, 0.0));
            assert!(empty * 4 < full, "{empty} {full}");
            p.updates.clear();
            p.send(Command::Scroll(0.0, 10_010.0));
            assert!(shown(p, 10_010.0) * 2 > full);
            // From below, the sections above grow, and the page moves with them.
            let mut y = 10_010.0;
            for _ in 0..20 {
                y -= 100.0;
                p.send(Command::Scroll(0.0, y));
                if let Some(Update::ScrollTo(_, to)) = p.updates.iter().rev().find(|u| matches!(u, Update::ScrollTo(..))) {
                    y = *to;
                }
                p.updates.clear();
                assert!(shown(p, y) * 2 > full, "{y}");
            }
            assert!(sections(p) < 27_000.0, "what is far again is left out");
            assert_eq!(shown(p, 20_000.0), empty);
        });
    }
    with(&format!("{html}<script>0</script>"), |p| {
        assert_eq!(p.eval("p400.offsetHeight"), "20", "script gets what it asks for");
        assert_eq!(p.eval("p400.scrollIntoView();const r=p400.getBoundingClientRect();r.y"), "0");
        assert_eq!(p.eval("document.querySelector('#p400').checkVisibility()"), "true");
    });
}

/// A layout for another size that takes longer than a frame stops, and the page
/// looks as before until it is done.
#[test]
fn long_pages_resize_in_steps() {
    let html = "<p>Some words that need more than one line if there is little room.</p>".repeat(6000);
    let narrow = Viewport { width: 250.0, height: 400.0, device_pixel_ratio: 1.0 };
    for script in ["", "<script>0</script>"] {
        with(&format!("{html}<p id=end>end</p>{script}"), |p| {
            let before = page_size(p);
            p.s.command(Command::Resize(narrow), p.now);
            p.s.refresh_until(Instant::now());
            assert!(p.s.is_unfinished());
            assert_eq!(page_size(p), before);
            // A script that asks does not wait.
            if !script.is_empty() {
                assert_eq!(p.eval("innerWidth + ' ' + end.offsetWidth"), "250 250");
            }
            let mut steps = 0;
            while p.s.is_unfinished() {
                p.s.refresh_until(Instant::now() + Duration::from_micros(200));
                steps += 1;
                assert!(steps < 10_000);
            }
            assert!(!p.s.is_unfinished());
            let size = page_size(p);
            assert!(size.width == 250.0 && size.height > before.height);
            // As if it had been laid out in one go.
            p.send(Command::Resize(options().load.viewport));
            assert_eq!(page_size(p), before);
        });
    }
}

#[test]
fn vertical_pages_begin_at_the_right() {
    let html = "<style>html { writing-mode: vertical-rl } div { width: 2000px }</style><div>a</div><p id=p>b</p><script>0</script>";
    with(html, |p| {
        let x = p.updates.iter().rev().find_map(|u| match u {
            Update::ScrollTo(x, _) => Some(*x),
            _ => None,
        });
        assert!(x.is_some_and(|x| x > 1400.0), "{x:?}");
        assert_eq!(p.eval("scrollX"), "0");
        assert_eq!(p.eval("scrollTo(-300, 0); scrollX"), "-300");
        assert_eq!(p.eval("scrollTo(50, 0); scrollX"), "0");
    });
}

/// The way of the pointer is told by the engine: capture, related targets,
/// movement and passive listeners.
#[test]
fn pointers_can_be_captured() {
    let html = format!(
        "{LOG}<style>div{{height:50px}}</style><div id=a>a</div><div id=b>b</div><script>
        a.onpointerdown = e => a.setPointerCapture(e.pointerId);
        for (const t of ['gotpointercapture','pointermove','pointerup','lostpointercapture','click'])
          document.addEventListener(t, e => note(t, e.target.id, e.movementY), true);</script>"
    );
    with(&html, |p| {
        p.mouse(MouseKind::Move, 10.0, 10.0);
        p.mouse(MouseKind::Down(0), 10.0, 10.0);
        p.eval("log.length = 0");
        p.mouse(MouseKind::Move, 10.0, 70.0);
        p.mouse(MouseKind::Up(0), 10.0, 70.0);
        p.mouse(MouseKind::Move, 10.0, 75.0);
        assert_eq!(
            p.eval("log.join(' ')"),
            "gotpointercapture:a:60 pointermove:a:60 pointerup:a:0 lostpointercapture:a:0 click:a:0 pointermove:b:5"
        );
    });
}

/// What the context menu is about, by the address of the link, that of the picture, the
/// selected text and the field.
type Under = (Option<String>, Option<String>, String, Option<bool>);

impl Page<'_> {
    fn under(&mut self, x: f32, y: f32, mods: Mods) -> Option<Under> {
        self.updates.clear();
        self.send(Command::Mouse { kind: MouseKind::Move, point: (x, y), mods });
        self.send(Command::Mouse { kind: MouseKind::Down(2), point: (x, y), mods });
        self.send(Command::Mouse { kind: MouseKind::Up(2), point: (x, y), mods });
        self.updates.iter().find_map(|u| match u {
            Update::Menu(m) => {
                let url = |to: &Option<lean_shell::session::Navigation>| to.as_ref().map(|t| t.url.clone());
                Some((url(&m.link), url(&m.image), m.selected.clone(), m.field))
            }
            _ => None,
        })
    }
}

#[test]
fn the_context_menu_knows_what_is_there() {
    let html = "<style>*{margin:0;border:0;padding:0}p,a,input,img{display:block;height:20px;width:300px}</style>
        <p>first line</p><a href='https://B\u{fc}cher.test/a b'>link</a><a href='javascript:1'>code</a>
        <a href='https://a.test/'><img src='https://a.test/i.png'></a>
        <input id=i value=words><input type=password value=secret><input readonly value=fixed><p id=no>no</p>
        <script>no.oncontextmenu = (e) => e.preventDefault();</script>";
    with(html, |p| {
        let none = Mods::default();
        let empty = || Some((None, None, String::new(), None));
        assert_eq!(p.under(5.0, 10.0, none), empty());
        assert_eq!(p.under(5.0, 30.0, none).unwrap().0.as_deref(), Some("https://xn--bcher-kva.test/a%20b"));
        assert_eq!(p.under(5.0, 50.0, none), empty());
        let on = p.under(5.0, 70.0, none).unwrap();
        assert_eq!((on.0.as_deref(), on.1.as_deref()), (Some("https://a.test/"), Some("https://a.test/i.png")));
        // The press gives the keyboard to the field, for what is chosen then.
        assert_eq!(p.under(5.0, 90.0, none), Some((None, None, String::new(), Some(true))));
        assert_eq!(p.eval("document.activeElement.id"), "i");
        let command = Mods { meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), ..none };
        p.key_with(Key::Text("a".into()), command);
        assert_eq!(p.under(5.0, 90.0, none), Some((None, None, "words".into(), Some(true))));
        p.key_with(Key::Text("c".into()), command);
        assert!(p.updates.contains(&Update::Clipboard("words".into())), "{:?}", p.updates);
        // Nobody hears of a password.
        assert_eq!(p.under(5.0, 110.0, none).unwrap().3, Some(true));
        p.key_with(Key::Text("a".into()), command);
        assert_eq!(p.under(5.0, 110.0, none), Some((None, None, String::new(), Some(true))));
        assert_eq!(p.under(5.0, 130.0, none).unwrap().3, Some(false));
        assert_eq!(p.under(5.0, 150.0, none), None);
        assert_eq!(p.under(5.0, 150.0, Mods { shift: true, ..none }), empty());
        // Selected text, only if the pointer is on it.
        p.click(5.0, 10.0);
        p.click_again(5.0, 10.0);
        assert_eq!(p.under(5.0, 10.0, none).unwrap().2, "first");
        assert_eq!(p.under(290.0, 10.0, none), empty());
    });
}

#[test]
fn clipboards_carry_what_script_puts_in() {
    let html = "<input id=i value=abc><script>
        i.oncopy = e => { e.clipboardData.setData('text/plain', 'mine'); e.preventDefault(); };
        i.onpaste = e => { document.title = e.clipboardData.getData('text') + e.clipboardData.types; };</script>";
    with(html, |p| {
        let command = Mods { meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
        p.click_on("#i");
        p.updates.clear();
        p.key_with(Key::Text("c".into()), command);
        assert!(p.updates.contains(&Update::Clipboard("mine".into())), "{:?}", p.updates);
        let paste = Some("new".to_owned());
        p.send(Command::Key { key: Key::Text("v".into()), mods: command, down: true, paste });
        assert_eq!(p.eval("document.title + ' ' + i.value.includes('new')"), "newtext/plain true");
    });
}

/// Dialogs and popovers: the escape key and clicks beside them close them, and
/// a modal dialog keeps the user from the rest of the page.
#[test]
fn the_top_layer_comes_first() {
    let html = "<button id=out style='position:absolute;top:300px;left:0;width:100px;height:40px' onclick='n++'>out</button>
        <button id=o popovertarget=pop style='position:absolute;top:350px;left:0;width:100px;height:40px'>open</button>
        <div id=pop popover style='position:absolute;top:200px;left:200px;width:100px;height:40px'>pop</div>
        <dialog id=d style='top:0;height:100px'><input id=x><input id=y></dialog><script>var n = 0</script>";
    with(html, |p| {
        p.eval("var last; pop.ontoggle = e => last = e.newState; 0");
        p.click(20.0, 370.0);
        assert_eq!(p.eval("last"), "open");
        p.key(Key::Escape);
        assert_eq!(p.eval("last"), "closed");
        p.click(20.0, 370.0);
        assert_eq!(p.eval("last"), "open");
        // A click beside it closes it, and is a click all the same.
        p.click(20.0, 320.0);
        assert_eq!(p.eval("last + n"), "closed1");
        // By script as well.
        p.eval("o.click()");
        assert_eq!(p.eval("last"), "open");
        p.eval("o.click()");
        assert_eq!(p.eval("last"), "closed");

        p.eval("var hits = []; d.onclick = e => hits.push(e.target.id); d.showModal()");
        assert_eq!(p.eval("document.activeElement.id"), "x");
        p.click(20.0, 320.0);
        assert_eq!(p.eval("n + ' ' + hits"), "1 d", "that is the backdrop");
        p.eval("x.focus()");
        p.key(Key::Tab);
        assert_eq!(p.eval("document.activeElement.id"), "y");
        p.key(Key::Tab);
        assert_eq!(p.eval("document.activeElement.id"), "x", "the focus stays inside");
        p.eval("d.oncancel = e => { if (!window.again) e.preventDefault(); window.again = true }");
        p.key(Key::Escape);
        assert_eq!(p.eval("d.open"), "true");
        p.key(Key::Escape);
        assert_eq!(p.eval("d.open"), "false");
        p.click(20.0, 320.0);
        assert_eq!(p.eval("n"), "2");
    });
}

#[test]
fn the_focus_shows_when_the_keyboard_is_used() {
    let page = "<style>:focus{color:red}:focus-visible{color:green}</style>\
        <button id=a>a</button><div id=b tabindex=0>b</div><input id=t><p id=none>none</p><script>0</script>";
    with(&format!("{LOG}{page}"), |p| {
        p.eval("for(const e of [a,b,t])e.onfocus=()=>note(e.id,getComputedStyle(e).color);log.length=0");
        p.click_on("#a");
        // Script that hears of the focus sees the new style already.
        assert_eq!(p.eval("log.join()"), "a:rgb(255, 0, 0)");
        p.eval("log.length=0;b.focus()");
        assert_eq!(p.eval("log.join()"), "b:rgb(255, 0, 0)", "as what had it before");
        p.key_with(Key::Shift, Mods { shift: true, ..Mods::default() });
        assert_eq!(p.eval("getComputedStyle(b).color"), "rgb(255, 0, 0)", "a modifier does nothing");
        p.key(Key::F(8));
        assert_eq!(p.eval("getComputedStyle(b).color"), "rgb(0, 128, 0)");
        p.eval("log.length=0;a.focus()");
        assert_eq!(p.eval("log.join()"), "a:rgb(0, 128, 0)");
        p.eval("log.length=0");
        p.click_on("#t");
        assert_eq!(p.eval("log.join()"), "t:rgb(0, 128, 0)", "text fields always do");
        p.eval("log.length=0;a.focus()");
        assert_eq!(p.eval("log.join()"), "a:rgb(255, 0, 0)");
        p.click_on("#none");
        p.eval("log.length=0;b.focus()");
        assert_eq!(p.eval("log.join()"), "b:rgb(0, 128, 0)");
    });
}

/// The ring around it is ours only as long as the page says nothing of outlines.
#[test]
fn the_ring_of_the_focus_gives_way_to_the_page() {
    let page = "<style>#b { outline: none } #c:focus { outline: 0 } #d { outline: 2px solid red } #e { outline-color: red }</style>\
        <input id=a><input id=b><input id=c><input id=d><input id=e><textarea id=f style='outline-width:0'></textarea><script>0</script>";
    with(page, |p| {
        for (id, ring) in [("a", true), ("b", false), ("c", false), ("d", false), ("e", true), ("f", false), ("a", true)] {
            p.click_on(&format!("#{id}"));
            assert_eq!(p.s.overlay().ring.is_some(), ring, "{id}");
        }
    });
}

#[test]
fn modifiers_are_keys_but_no_will() {
    with(&format!("{LOG}<script>onkeydown=onkeyup=e=>note(e.type,e.key,e.code,e.shiftKey)</script>"), |p| {
        let shift = Mods { shift: true, ..Mods::default() };
        p.send(Command::Key { key: Key::Shift, mods: Mods::default(), down: true, paste: None });
        p.send(Command::Key { key: Key::Shift, mods: shift, down: false, paste: None });
        assert_eq!(p.eval("log.join()"), "keydown:Shift:ShiftLeft:true,keyup:Shift:ShiftLeft:false");
        p.updates.clear();
        p.eval("open('https://a.test/')");
        assert!(p.navigations().is_empty(), "no window opens for that");
    });
}

#[test]
fn a_modal_dialog_is_above_the_page() {
    let page = "<style>dialog{position:fixed;inset:0;margin:0;width:100px;height:100px;padding:0;border:0;opacity:1}\
        #over{position:fixed;inset:0;z-index:9999;background:red}dialog:modal{height:50px}</style>\
        <dialog id=d>x</dialog><div id=over></div>";
    with(&format!("{LOG}{page}"), |p| {
        p.eval("over.onclick=()=>note('over');d.onclick=()=>note('d');d.showModal()");
        assert_eq!(p.eval("getComputedStyle(d).height"), "50px");
        p.click(20.0, 20.0);
        assert_eq!(p.eval("log.join()"), "d");
        p.eval("d.close()");
        p.click(20.0, 20.0);
        assert_eq!(p.eval("log.join()"), "d,over");
    });
}

#[test]
fn the_pointer_and_the_keyboard_in_shadow_trees() {
    let page = "<div id=h><b id=light>light</b><template shadowrootmode=open shadowrootdelegatesfocus>\
        <p id=text>text</p><input type=button id=one><input type=button id=two><slot></slot></template></div>\
        <button id=after>after</button><p id=none>none</p><script>0</script>";
    with(page, |p| {
        p.eval("globalThis.focused=()=>{let e=document.activeElement;while(e.shadowRoot?.activeElement)e=e.shadowRoot.activeElement;return e.id}");
        p.click_on("#light");
        assert_eq!(p.eval("focused()"), "one", "the host gives the focus away");
        p.eval("h.shadowRoot.getElementById('two').focus()");
        p.click_on("#light");
        assert_eq!(p.eval("focused()"), "two", "but not if it is in there");
        p.key(Key::Tab);
        assert_eq!(p.eval("focused()"), "after");
        p.key_with(Key::Tab, Mods { shift: true, ..Mods::default() });
        assert_eq!(p.eval("focused()"), "two");
    });
}

/// Scrolling tells of its end once: at once if a script did it, after a rest if
/// the user did, and after the last step if it was smooth. It ends where the
/// boxes that want to be snapped to are, and stays in what keeps it.
#[test]
fn scrolling_has_an_end() {
    let html = format!(
        "{LOG}<style>body{{margin:0}}.box{{width:200px;height:100px;overflow:auto}}#s{{scroll-snap-type:y mandatory;overscroll-behavior:contain}}
        #s p{{margin:0;height:100px;scroll-snap-align:start}}#m{{scroll-behavior:smooth}}</style>
        <div id=s class=box><p></p><p></p><p></p></div><div id=m class=box tabindex=0><div style='height:900px'><p id=t style='margin:0;height:500px;scroll-margin-top:30px'></p>x</div></div>
        <div style='height:3000px'></div><script>for (const [n,e] of [['s',s],['m',m],['page',document]]) e.addEventListener('scrollend',()=>note(n,(e.scrollingElement??e).scrollTop))</script>"
    );
    with(&html, |p| {
        let rest = |p: &mut Page, ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                p.settle();
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        rest(p, 50);
        assert_eq!(p.eval("log.join()"), "", "nothing has moved");
        // A script: at once, but not before the script is done.
        assert_eq!(p.eval("scrollTo(0,10);scrollTo(0,40);log.length"), "0");
        rest(p, 50);
        assert_eq!(p.eval("log.splice(0).join()"), "page:40");
        p.send(Command::Scroll(0.0, 0.0));
        rest(p, 200);
        assert_eq!(p.eval("log.splice(0).join()"), "page:0");
        // The nearest place, and the nearest for the user after a rest.
        assert_eq!(p.eval("s.scrollTop=130;s.scrollTop"), "100");
        rest(p, 50);
        assert_eq!(p.eval("log.splice(0).join()"), "s:100");
        p.mouse(MouseKind::Move, 20.0, 20.0);
        let wheel = |p: &mut Page, dy| {
            p.updates.clear();
            p.send(Command::Wheel { point: (20.0, 20.0), delta: (0.0, dy), mods: Mods::default(), notched: true });
            p.updates.iter().any(|u| matches!(u, Update::WheelDefault { .. }))
        };
        assert!(!wheel(p, 70.0));
        assert_eq!(p.eval("s.scrollTop"), "170");
        rest(p, 700);
        assert_eq!(p.eval("s.scrollTop+' '+log.splice(0).join()"), "200 s:200");
        assert!(!wheel(p, 70.0), "the page does not go on with it");
        rest(p, 200);
        assert_eq!(p.eval("log.join()"), "", "nothing has moved");
        // As the style of what scrolls says.
        assert_eq!(p.eval("m.scrollTop=300;m.scrollTop"), "0");
        rest(p, 700);
        assert_eq!(p.eval("m.scrollTop+' '+log.splice(0).join()"), "300 m:300");
        assert_eq!(p.eval("m.scrollTo({top:310,behavior:'instant'});m.scrollTop"), "310");
        p.eval("m.focus({preventScroll:true})");
        p.key(Key::PageDown);
        assert_eq!(p.eval("m.scrollTop"), "397.5");
        rest(p, 200);
        assert_eq!(p.eval("log.splice(0).at(-1)"), "m:397.5");
        p.eval("m.style.scrollBehavior='auto';m.scrollTop=100;t.scrollIntoView()");
        assert_eq!(p.eval("m.scrollTop"), "0", "with its margin it would be above the start");
        rest(p, 50);
        p.eval("log.length=0;m.scrollTop=400");
        rest(p, 50);
        // A shorter content moves it.
        p.eval("log.length=0;t.remove();m.firstChild.style.height='300px'");
        rest(p, 50);
        assert_eq!(p.eval("m.scrollTop+' '+log.splice(0).join()"), "200 m:200");
        p.eval("m.scrollTop=10;m.remove()");
        rest(p, 50);
        assert_eq!(p.eval("log.join()"), "", "what is gone is not told");
    });
}

/// Animated pictures move where they are in sight, and nowhere else; then they
/// do not even wake anybody.
#[test]
fn pictures_move_in_sight() {
    // Two pictures of one pixel, 50 ms each, for ever.
    let mut gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\x00\x00\x00\x00\xff!\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00".to_vec();
    for code in [b"\x44", b"\x4c"] {
        gif.extend(b"!\xf9\x04\x00\x05\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02");
        gif.extend(code);
        gif.extend(b"\x01\x00");
    }
    gif.push(b';');
    let coded: String = gif.iter().map(|b| format!("%{b:02x}")).collect();
    let html = format!("<div style='height:900px'></div><img id=i width=40 height=40 src='data:image/gif,{coded}'><div style='height:900px'></div><script>0</script>");
    with(&html, |p| {
        let moves = |p: &mut Page| {
            let (end, mut n) = (Instant::now() + Duration::from_millis(400), 0);
            while Instant::now() < end {
                p.settle();
                n += p.s.take_canvas_damage().len();
                std::thread::sleep(Duration::from_millis(5));
            }
            n
        };
        assert_eq!(p.eval("i.naturalWidth"), "1");
        assert_eq!(moves(p), 0, "it is further down");
        let soon = |p: &Page| p.s.wake_at(Instant::now()).is_some_and(|t| t < Instant::now() + Duration::from_secs(1));
        assert!(!soon(p));
        p.send(Command::Scroll(0.0, 700.0));
        let n = moves(p);
        assert!((3..=9).contains(&n), "{n}");
        assert!(soon(p));
        let layouts = p.s.rebuilt();
        moves(p);
        assert_eq!(p.s.rebuilt(), layouts);
        p.s.command(Command::Visible(false), Instant::now());
        assert_eq!(moves(p), 0);
        assert!(!soon(p));
        p.s.command(Command::Visible(true), Instant::now());
        assert!(moves(p) > 2, "it goes on");
        p.send(Command::Scroll(0.0, 0.0));
        moves(p);
        assert_eq!(moves(p), 0);
    });
}

#[test]
fn access_keys() {
    let html = "<button accesskey='s' onclick='log += 1'>a</button><button accesskey='x S' onclick='log += 2'>b</button>
        <input id=t accesskey=t><button accesskey=h style='display:none' onclick='log += 3'>c</button><a accesskey=l href='#x'>l</a>
        <script>log = ''</script>";
    with(html, |p| {
        let both = Mods { ctrl: true, alt: true, ..Mods::default() };
        for k in ["s", "x", "h", "l"] {
            p.key_with(Key::Text(k.into()), both);
        }
        p.key(Key::Text("s".into()));
        assert_eq!(p.eval("log + location.hash"), "12#x");
        p.key_with(Key::Text("T".into()), both);
        assert_eq!(p.eval("document.activeElement.id + '|' + t.value"), "t|");
        // The page may keep the key to itself.
        p.eval("addEventListener('keydown', e => e.preventDefault()); log = ''; 0");
        p.key_with(Key::Text("s".into()), both);
        assert_eq!(p.eval("log"), "");
    });
}

#[test]
fn inert_parts_are_not_there_for_the_user() {
    let html = "<div id=o style='padding:10px'><div inert><button id=a style='display:block;width:100px;height:40px'>a</button></div></div>
        <button id=b>b</button><dialog id=d inert><button id=c>c</button></dialog>
        <script>log = []; for (const e of document.querySelectorAll('[id]')) e.onclick = x => { if (x.target == e) log.push(e.id) }</script>";
    with(html, |p| {
        p.click(30.0, 30.0);
        assert_eq!(p.eval("log.join()"), "o");
        p.key(Key::Tab);
        assert_eq!(p.eval("document.activeElement.id"), "b");
    });
}

/// `history.state` and the events of all ways through the entries of a document.
#[test]
fn entries_keep_their_states() {
    let html = format!("{LOG}<script>onpopstate=e=>note('pop',JSON.stringify(e.state)+location.hash);onhashchange=()=>note('hash',location.hash)</script>");
    with(&html, |p| {
        p.eval("history.replaceState({n:0},'')");
        for i in 1..=3 {
            p.eval(&format!("history.pushState({{n:{i}}},'','#{i}')"));
        }
        let entry = |p: &mut Page, i: usize| {
            let entries = p.updates.iter().filter_map(|u| match u {
                Update::SameDocument { url, state, push: true } => Some((url.clone(), *state)),
                _ => None,
            });
            entries.collect::<Vec<_>>()[i].clone()
        };
        let (url, state) = entry(p, 0);
        p.eval("log.length=0,history.go(-2)");
        assert!(p.updates.contains(&Update::Travel(-2)));
        p.send(Command::Travel { url, state });
        assert_eq!(p.eval("log.join()+JSON.stringify(history.state)"), "pop:{\"n\":1}#1,hash:#1{\"n\":1}");
        // The other way of script to say it.
        assert_eq!(p.eval("navigation.canGoForward+' '+navigation.entries().length"), "true 4");
        p.updates.clear();
        p.eval("log.length=0;navigation.forward().finished.then(()=>note('went',history.state.n));0");
        assert!(p.updates.contains(&Update::Travel(1)), "{:?}", p.updates);
        // One state goes with each entry, and new ones end what came after.
        p.eval("history.replaceState({n:9},'');history.pushState({n:4},'','#4');0");
        assert!(p.updates.iter().any(|u| matches!(u, Update::SameDocument { url, state: 4, push: true } if url.ends_with("#4"))), "{:?}", p.updates);
        assert_eq!(p.eval("navigation.canGoForward"), "false");
    });
}

#[test]
fn a_page_that_writes_its_history_all_the_time() {
    with("<script>0</script>", |p| {
        let from = Instant::now();
        p.eval("for(let i=0;i<5000;i++)history.replaceState({i,text:'x'.repeat(1000)},'','#'+i);0");
        assert!(from.elapsed() < Duration::from_secs(5), "{:?}", from.elapsed());
        assert_eq!(p.updates.iter().filter(|u| matches!(u, Update::SameDocument { .. })).count(), 1);
        assert_eq!(p.s.url().split('#').next_back(), Some("4999"));
    });
}

/// Links and forms of the user ask `window.navigation` first.
#[test]
fn a_page_can_keep_the_user() {
    let html = format!(
        "{LOG}<a id=l href='https://a.test/x'>link</a><br><a id=h href='#low'>down</a><form action='https://f.test/'><button>go</button></form>
         <p style='margin-top:900px' id=low>low<p style='height:900px'><script>let how;navigation.onnavigate=e=>{{
         note(e.navigationType,[e.userInitiated,e.sourceElement?.localName,e.hashChange,e.destination.url.split(/[/#]/).at(-1)]);how?.(e)}}</script>"
    );
    with(&html, |p| {
        p.click(5.0, 10.0);
        assert_eq!(p.navigations().len(), 1);
        assert_eq!(p.eval("log.splice(0).join()"), "push:true,a,false,x");
        p.updates.clear();
        p.eval("how=e=>e.preventDefault(),0");
        p.click(5.0, 10.0);
        p.click(10.0, 52.0);
        assert_eq!(p.navigations(), []);
        assert_eq!(p.eval("log.splice(0).join()"), "push:true,a,false,x,push:true,button,false,?");
        p.click(5.0, 30.0);
        assert_eq!(p.eval("log.splice(0).join()+location.hash"), "push:true,a,true,low");
        p.eval("how=null");
        p.click(5.0, 30.0);
        assert_eq!(p.eval("log.splice(0).join()+location.hash"), "push:true,a,true,low#low");
        assert!(p.updates.iter().any(|u| matches!(u, Update::ScrollTo(_, y) if *y > 800.0)), "{:?}", p.updates);
        assert_eq!(p.updates.iter().filter(|u| matches!(u, Update::SameDocument { push: true, .. })).count(), 1);
        // Where it is already.
        p.updates.clear();
        p.eval("scrollTo(0,0)");
        p.send(Command::Scroll(0.0, 0.0));
        p.click(5.0, 30.0);
        assert!(p.updates.iter().any(|u| matches!(u, Update::ScrollTo(_, y) if *y > 800.0)));
        assert!(!p.updates.iter().any(|u| matches!(u, Update::SameDocument { .. })));
    });
}

/// Script only gets there by itself: a fragment scrolls, and a state does not.
#[test]
fn scripts_scroll_with_a_fragment_only() {
    with("<p style='margin-top:900px' id=low>low<p style='height:900px'><script>0</script>", |p| {
        let scrolled = |p: &mut Page| std::mem::take(&mut p.updates).iter().any(|u| matches!(u, Update::ScrollTo(_, y) if *y > 800.0));
        p.eval("history.pushState(1,'','#low')");
        assert!(!scrolled(p));
        p.eval("location.hash='x';location.hash='low'");
        assert!(scrolled(p));
    });
}

/// What the user does counts, without a listener for it; what script does not.
#[test]
fn pages_know_what_the_user_does() {
    with("<p id=a style='margin:0'>one</p><p id=b style='margin:0'>two</p><script>0</script>", |p| {
        let state = "[...document.querySelectorAll('p:hover,p:active')].map(e=>e.id+e.matches(':active'))+' '+navigator.userActivation.isActive";
        p.eval("a.click();a.dispatchEvent(new PointerEvent('pointerdown',{bubbles:true}))");
        assert_eq!(p.eval(state), " false");
        p.mouse(MouseKind::Move, 5.0, 10.0);
        assert_eq!(p.eval(state), "afalse false");
        p.mouse(MouseKind::Down(0), 5.0, 10.0);
        assert_eq!(p.eval(state), "atrue true");
        p.mouse(MouseKind::Move, 5.0, 30.0);
        assert_eq!(p.eval(state), "atrue,bfalse true");
        p.mouse(MouseKind::Up(0), 5.0, 30.0);
        assert_eq!(p.eval(state), "bfalse true");
        p.eval("b.remove()");
        assert_eq!(p.eval("document.querySelectorAll('p:hover').length"), "0");
    });
}

#[test]
fn documents_know_their_encoding() {
    let page = |charset: &str, body: &str| format!("data:text/html;charset={charset},{body}");
    let client = Arc::new(Client::new(Default::default()));
    for (label, name) in [("latin1", "windows-1252"), ("shift_jis", "Shift_JIS"), ("utf-8", "UTF-8")] {
        let html = page(label, "<script>first=document.characterSet</script><iframe srcdoc='<p>x'></iframe>");
        let mut arrived = Arrived::fetch(&client, &Navigation::to(html), options()).unwrap();
        let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
        let mut p = Page { s, now: Instant::now(), updates: Vec::new() };
        p.settle();
        assert_eq!(p.eval("[first,document.charset]+''"), format!("{name},{name}"));
        assert_eq!(p.eval("frames[0].document.characterSet"), "UTF-8");
    }
}

/// What the user has filled in or tried to send shows whether it is valid, for
/// style sheets and for script, and nothing before that.
#[test]
fn controls_say_whether_they_are_valid() {
    let html = "<style>:user-invalid{color:rgb(255,0,0)}:user-valid{color:rgb(0,0,255)}</style>
        <form action='data:text/html,sent'><input id=a required><input id=b type=email value=x><input id=c disabled required>
        <button id=s>send</button><button id=r type=reset>reset</button></form><p id=o>
        <script>let heard='';document.addEventListener('invalid',e=>heard+=e.target.id,true);
        const state=()=>[...document.querySelectorAll('input')].map(e=>(e.matches(':user-invalid')?'-':'')+(e.matches(':user-valid')?'+':'')+
            {'rgb(255, 0, 0)':'r','rgb(0, 0, 255)':'b'}[getComputedStyle(e).color]).join()</script>";
    with(html, |p| {
        assert_eq!(p.eval("state()"), "undefined,undefined,undefined");
        p.click_on("#a");
        assert_eq!(p.eval("a.matches(':focus-visible')+' '+s.matches(':focus-visible')"), "true false");
        p.type_text("hey");
        assert_eq!(p.eval("state()"), "undefined,undefined,undefined");
        p.click_on("#b");
        assert_eq!(p.eval("state()"), "+b,undefined,undefined");
        // While it is changed again, it follows.
        p.click_on("#a");
        for _ in 0..3 {
            p.key(Key::Backspace);
        }
        assert_eq!(p.eval("state()"), "-r,undefined,undefined");
        p.type_text("x");
        assert_eq!(p.eval("state()"), "+b,undefined,undefined");
        p.click_on("#s");
        assert_eq!(p.eval("heard+' '+state()"), "b +b,-r,undefined");
        assert!(p.navigations().is_empty());
        p.click_on("#r");
        assert_eq!(p.eval("state()"), "undefined,undefined,undefined");
        // Whoever gets the id of one that is gone is not judged.
        p.click_on("#s");
        assert_eq!(p.eval("state()"), "-r,-r,undefined");
        for _ in 0..3 {
            p.eval("for (const e of document.querySelectorAll('input')) e.remove()");
            p.settle();
            p.eval("for (let i=0;i<3;i++) document.forms[0].prepend(Object.assign(document.createElement('input'),{required:true}))");
            assert_eq!(p.eval("state()"), "undefined,undefined,undefined");
        }
    });
}

#[test]
fn many_controls_are_judged_in_time() {
    let html = "<form action='data:text/html,sent'><button id=s>send</button><input id=a required><div id=all></div></form>
        <script>all.innerHTML='<input required>'.repeat(5000)</script>";
    with(html, |p| {
        let start = Instant::now();
        p.click_on("#s");
        assert_eq!(p.eval("document.querySelectorAll(':user-invalid').length"), "5001");
        p.click_on("#a");
        p.type_text("hello");
        assert_eq!(p.eval("document.querySelectorAll(':user-invalid').length"), "5000");
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    });
}

/// Script finds what the user would click on.
#[test]
fn elements_from_a_point_are_those_on_top() {
    let html = "<style>body{margin:0}.b{position:absolute;left:0;top:0;width:100px;height:100px}</style>
        <div id=a class=b style='z-index:3'></div><div id=b class=b style='z-index:1'></div>
        <div id=c class=b style='z-index:9;pointer-events:none'></div><div id=d class=b style='z-index:9;visibility:hidden'></div>
        <div id=e style='position:absolute;left:200px;top:0;width:50px;height:50px;overflow:hidden'><p id=f style='margin:0;height:500px'></p></div><script>
        const all=(x,y)=>document.elementsFromPoint(x,y).map(e=>e.id||e.tagName).join()</script>";
    with(html, |p| {
        assert_eq!(p.eval("document.elementFromPoint(50,50).id"), "a");
        assert_eq!(p.eval("all(50,50)"), "a,b,HTML");
        assert_eq!(p.eval("document.elementFromPoint(210,20).id"), "f");
        // Cut off, so nobody can click there.
        assert_eq!(p.eval("document.elementFromPoint(210,120).tagName"), "HTML");
        assert_eq!(p.eval("all(210,120)"), "HTML");
        // Nor is it among those below another one.
        assert_eq!(p.eval("d.style.cssText='visibility:visible;left:200px;height:400px';all(210,120)+' '+all(210,20)"), "d,HTML f,e,d,HTML");
        p.eval("d.style.cssText='';0");
        assert_eq!(p.eval("b.style.zIndex=4;document.elementFromPoint(50,50).id"), "b");
        // The place is one in the window.
        assert_eq!(p.eval("e.style.top='1000px';document.body.style.height='3000px';scrollTo(0,990);all(210,20)"), "f,e,BODY,HTML");
        assert_eq!(p.eval("scrollTo(0,0);all(210,20)"), "BODY,HTML");
    });
}

#[test]
fn many_elements_at_a_point_are_found_in_time() {
    let html = "<div id=o></div><script>o.innerHTML='<p>a<b>b</b></p>'.repeat(5000)</script>";
    with(html, |p| {
        p.eval("document.elementFromPoint(20,20).tagName");
        let start = Instant::now();
        assert_eq!(p.eval("let n=0;for(let i=0;i<20;i++)n+=document.elementsFromPoint(20,20).length>0;n"), "20");
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    });
}

/// Nothing is measured that nobody asked for.
#[test]
fn one_element_at_a_point_and_its_offset_are_found_at_once() {
    let html = "<style>body{margin:0}</style><div id=o></div><div id=h></div><script>
        o.innerHTML='<p>a<b>b</b></p>'.repeat(5000);o.style.cssText='position:relative;border-top:3px solid';
        h.style.cssText='position:absolute;left:300px;top:0;width:50px;height:50px;z-index:2';
        const r=h.attachShadow({mode:'open'});r.innerHTML='<i id=in style=\"display:block;height:20px\"></i>'</script>";
    with(html, |p| {
        let before = "const l=o.lastChild,t=l.getBoundingClientRect().top;Math.abs(l.offsetTop+3-t)<=1";
        assert_eq!(p.eval(before), "true");
        assert_eq!(p.eval("[o.clientTop,o.scrollTop,o.scrollHeight>5000].join()"), "3,0,true");
        assert_eq!(p.eval("[document.elementFromPoint(310,10).id,r.elementFromPoint(310,10).id,r.elementsFromPoint(310,10).map(e=>e.id||e.tagName).join()].join(' ')"), "h in in,h,o,BODY,HTML");
        assert_eq!(p.eval("document.elementFromPoint(310,10)===document.elementsFromPoint(310,10)[0]"), "true");
        let start = Instant::now();
        assert_eq!(p.eval("let n=0;for(let i=0;i<2000;i++)n+=(document.elementFromPoint(20,20)!==null)+(l.offsetTop>0);n"), "4000");
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    });
}

/// Script and the user find a box where it sticks.
#[test]
fn script_finds_boxes_where_they_stick() {
    let html = "<style>body{margin:0}section{height:1000px}</style><div style='height:100px'></div>
        <section><div id=a style='position:sticky;top:20px;height:30px'><b id=b>x</b>
        <div style='height:200px'><p id=n style='position:sticky;top:40px;height:10px;margin:0'></p></div></div></section>
        <section id=z>end</section><div style='height:3000px'></div><script>
        const at=()=>[a,b,n,z].map(e=>Math.round(e.getBoundingClientRect().top-(e===b?a.getBoundingClientRect().top:0))).join();
        a.onclick=e=>document.title=e.offsetY</script>";
    with(html, |p| {
        let start = p.eval("at()");
        let first: Vec<i32> = start.split(',').map(|v| v.parse().unwrap()).collect();
        assert_eq!(first[0], 100, "{start}");
        assert_eq!(p.eval("scrollTo(0,500);at()"), format!("20,{},40,{}", first[1], first[3] - 500));
        assert_eq!(p.eval("document.elementFromPoint(400,25)===a||document.elementFromPoint(400,25).parentNode===a"), "true");
        // Its section takes it along at the end.
        assert_eq!(p.eval("scrollTo(0,1090);at().split(',')[0]"), "-20");
        assert_eq!(p.eval("scrollTo(0,0);at()"), start);
        p.eval("scrollTo(0,500)");
        p.settle();
        p.click(400.0, 25.0);
        assert_eq!(p.eval("document.title"), "5");
    });
}

/// Focus into a stuck box leaves the page where it is, and a link to one goes
/// where the box belongs. Observers hear of what is stuck in view.
#[test]
fn what_sticks_is_in_view() {
    let html = "<style>body{margin:0}</style><div style='height:300px'></div><div id=s style='position:sticky;top:0;height:40px'><input id=i></div>
        <div style='height:4000px'></div><script>let seen='';
        new IntersectionObserver(l=>{for(const e of l)seen+=e.isIntersecting?'+':'-'}).observe(i)</script>";
    with(html, |p| {
        p.eval("scrollTo(0,2000)");
        p.settle();
        assert_eq!(p.eval("scrollY+' '+Math.round(s.getBoundingClientRect().top)"), "2000 0");
        assert_eq!(p.eval("i.focus();i.scrollIntoView({block:'nearest'});scrollY"), "2000");
        assert!(!p.eval("seen").contains('-'), "{}", p.eval("seen"));
        assert_eq!(p.eval("s.scrollIntoView();scrollY"), "300");
    });
}

#[test]
fn many_in_a_stuck_box_are_found_in_time() {
    let html = "<style>body{margin:0}</style><div id=s style='position:sticky;top:0'></div><div style='height:9000px'></div><div id=o></div>
        <script>s.innerHTML='<b>x</b> '.repeat(5000);o.innerHTML='<p style=\"position:sticky;top:0;margin:0\">y</p>'.repeat(1000)</script>";
    with(html, |p| {
        let start = Instant::now();
        assert_eq!(p.eval("scrollTo(0,3000);[...document.querySelectorAll('b')].filter(e=>e.getBoundingClientRect().top>=0).length"), "5000");
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
    });
}

/// The same in a box that scrolls itself.
#[test]
fn script_finds_boxes_that_stick_in_a_scroller() {
    let html = "<style>body{margin:0}</style><div style='height:50px'></div><div id=o style='height:200px;overflow:auto'><div style='height:100px'></div>
        <div id=a style='position:sticky;top:10px;height:30px'><b id=b>x</b></div><div style='height:2000px'></div></div><script>let live</script>";
    with(html, |p| {
        let tops = "[a,b].map(e=>Math.round(e.getBoundingClientRect().top)).join()";
        let first = p.eval(tops);
        assert!(first.starts_with("150,"), "{first}");
        let inner: i32 = first[4..].parse().unwrap();
        assert_eq!(p.eval(&format!("o.scrollTop=700;{tops}")), format!("60,{}", inner - 90));
        assert_eq!(p.eval("const h=document.elementFromPoint(300,65);h===a||h===b"), "true");
        assert_eq!(p.eval("a.scrollIntoView({block:'nearest'});o.scrollTop"), "700");
    });
}

/// `getComputedStyle` says in px what layout has made of percentages.
#[test]
fn script_sees_the_sizes_that_are_used() {
    let html = "<style>body{margin:0;width:400px}#a{margin:10% 5% auto hypot(0% + 3px,0% + 4px);padding:calc(1% + 2px) 0 0 5%;width:50%}
        #b{position:relative;height:200px;width:300px;border:5px solid;padding:10px}#c{position:absolute;left:10%;top:25%;margin-left:1px}
        #g{display:grid;grid-template-columns:100px 100px}</style>
        <div id=a></div><div id=b><b id=i style='padding-left:10%'>x</b><p id=c>x</p><p id=d style='left:10%;top:10%;position:relative'>y</p></div>
        <div id=g><p id=e style='margin-left:10%'>z</p></div><p id=h style='display:none;margin-left:calc(10% + 1px);justify-content:flex-start;align-items:flex-end'></p>
        <script>const of=(e,...n)=>n.map(p=>getComputedStyle(e)[p]).join('|')</script>";
    with(html, |p| {
        assert_eq!(p.eval("of(a,'marginLeft','marginTop','marginRight','marginBottom')"), "5px|40px|20px|0px");
        assert_eq!(p.eval("of(a,'margin','padding','width')"), "40px 20px 0px 5px|6px 0px 0px 20px|200px");
        assert_eq!(p.eval("of(i,'paddingLeft')"), "30px");
        // Of the box that it is positioned in, with its padding.
        assert_eq!(p.eval("of(c,'left','top','marginLeft')"), "32px|55px|1px");
        assert_eq!(p.eval("of(d,'left','top')"), "30px|10%");
        // Without a box it is what the page says; in a grid only layout knows.
        assert_eq!(p.eval("of(h,'marginLeft')"), "calc(10% + 1px)");
        assert_eq!(p.eval("of(e,'marginLeft')"), "10%");
        assert_eq!(p.eval("of(h,'justifyContent','alignItems')"), "flow-start|flow-end");
    });
}

#[test]
fn many_margins_are_told_in_time() {
    let html = "<div id=o></div><script>o.innerHTML='<p style=\"margin-left:10%\">a</p>'.repeat(5000)</script>";
    with(html, |p| {
        let start = Instant::now();
        assert_eq!(p.eval("[...document.querySelectorAll('p')].filter(e=>getComputedStyle(e).marginLeft.endsWith('px')).length"), "5000");
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    });
}

const COVERED: &str = "<style>[hidden=until-found i] { content-visibility: hidden; display: block }</style>
    <div style=height:3000px></div>
    <details id=d name=n><summary id=s><i id=in>more</i></summary><div id=o hidden=until-found>a<div id=i hidden=Until-Found>b<p id=t>text</p></div></div></details>
    <details id=e name=n open><summary>x</summary>y</details>";

/// A fragment leads to something that is closed or `hidden=until-found`.
#[test]
fn fragments_uncover_what_they_are_for() {
    let html = format!("{COVERED}{LOG}<script>
        for (const type of ['beforematch', 'toggle']) document.addEventListener(type, (e) => note(type, e.target.id, e.isTrusted, e.target.hidden), true);</script>");
    let all = "beforematch:i:true:until-found|beforematch:o:true:until-found|toggle:e:true:false|toggle:d:true:false";
    with(&html, |p| {
        assert_eq!(p.eval("d.open + ' ' + log.join('|')"), "false ");
        p.eval("location.hash = '#t'; 1");
        assert_eq!(p.eval("log.join('|')"), all);
        assert_eq!(p.eval("[d.open, e.open, o.hidden, i.hidden, o.hasAttribute('hidden')].join()"), "true,false,false,false,false");
        assert!(p.updates.iter().any(|u| matches!(u, Update::ScrollTo(_, y) if *y > 2600.0)));
        // What is in the summary is seen already.
        p.eval("d.open = false; log.length = 0; location.hash = '#in'; 1");
        assert_eq!(p.eval("d.open + ' ' + log.filter((l) => l.startsWith('before')).join()"), "false ");
    });
    // Listeners may do anything.
    for (js, want) in [
        ("o.remove()", "- false"),
        ("i.removeAttribute('hidden')", "o:until-found false,true"),
        ("i.setAttribute('hidden', '')", "o:until-found true,true"),
        ("document.body.textContent = ''", "-"),
    ] {
        with(&html, |p| {
            p.eval(&format!("const kept = [o, i, d]; let n = 0; i.addEventListener('beforematch', () => {{ {js}; n++ }}); location.hash = '#t'; 1"));
            assert_eq!(p.eval("n"), "1", "{js}");
            let got = p.eval("kept[0].hidden + ',' + kept[1].hidden + ',' + kept[2].open");
            let want = match want {
                "- false" => "until-found,until-found,false",
                "o:until-found false,true" => "false,false,true",
                "o:until-found true,true" => "false,true,true",
                _ => "until-found,until-found,false",
            };
            assert_eq!(got, want, "{js}");
        });
    }
}

/// The same for a document that is opened with one, with script and without.
#[test]
fn documents_open_at_what_is_covered() {
    for script in ["", "<script>1</script>"] {
        let client = Arc::new(Client::new(Default::default()));
        let html = format!("<!doctype html><style>body {{ margin: 0; font: 16px/20px sans-serif }} #t {{ margin-top: 500px }}</style>{COVERED}{script}");
        let to = Navigation::to(data(&html) + "#t");
        let mut arrived = Arrived::fetch(&client, &to, options()).unwrap();
        let s = PageSession::open(&mut arrived, Some("t"), None, true, &Cancel::default()).unwrap();
        let mut p = Page { s, now: Instant::now(), updates: Vec::new() };
        p.settle();
        let y = p.s.anchor().unwrap();
        assert!(y > 3500.0 && y < 3700.0, "{script} {y}");
        // Only once: the user may close it again.
        if !script.is_empty() {
            p.eval("d.open = false; 1");
            assert_eq!(p.eval("d.open"), "false");
        }
    }
}

impl Page<'_> {
    /// What the answer about a search says, once it is there: how many, more,
    /// which one.
    fn found(&mut self, c: Command) -> (usize, bool, Option<usize>) {
        self.updates.retain(|u| !matches!(u, Update::Found(_)));
        self.send(c);
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let last = self.updates.iter().rev().find_map(|u| match u {
                Update::Found(f) => Some((f.count, f.more, f.at)),
                _ => None,
            });
            if let Some(last) = last {
                return last;
            }
            assert!(Instant::now() < end, "no answer");
            std::thread::sleep(Duration::from_millis(1));
            self.settle();
        }
    }

    fn find(&mut self, what: &str) -> (usize, bool, Option<usize>) {
        self.found(Command::Find(what.into()))
    }

    fn next(&mut self, back: bool) -> (usize, bool, Option<usize>) {
        self.found(Command::FindNext { back })
    }
}

/// What the user looks for may go across elements, but not across lines.
#[test]
fn text_is_found_across_elements() {
    let html = "<title>needle</title><style>.n { display: none } .v { visibility: hidden } .c { content-visibility: hidden }</style>
        <p>One ne<b>ed</b>le,  <i>two</i>
          Needles</p><div>nee</div><div>dle</div><p class=n>needle</p><p class=v>needle</p><p class=c>needle</p>
        <p style='content-visibility:auto;margin-top:5000px'>far <b>aw</b>ay</p><p>Stra\u{df}e \u{130}x nee\u{ad}dle don\u{2019}t</p><textarea>needle</textarea><div id=h></div>
        <script>h.attachShadow({ mode: 'open' }).innerHTML = '<p>in the nee<u>dle</u> tree</p>'</script>";
    with(html, |p| {
        for (what, count) in [
            ("needle", 4),
            ("NEEDLE", 4),
            ("needle, two needles", 1),
            ("two  \n needles", 1),
            ("stra\u{df}e", 1),
            ("x needle", 1),
            ("don't", 1),
            ("far away", 1),
            ("the needle tree", 1),
            ("nothing", 0),
        ] {
            assert_eq!(p.find(what), (count, false, None), "{what}");
        }
        assert_eq!(p.find(""), (0, false, None));
        let o = p.s.overlay();
        assert!(o.found.is_empty() && o.found_now.is_empty());
    });
}

/// The marks are where the text is, and next and previous go around.
#[test]
fn matches_are_marked_and_gone_to() {
    let html = "<style>body { margin: 0; font: 16px/20px monospace } p { margin: 0 0 980px }</style><p>a cat</p><p>ca<b>t</b> b</p><p>cat</p><script>1</script>";
    with(html, |p| {
        assert_eq!(p.find("cat"), (3, false, None));
        let o = p.s.overlay();
        assert!(o.found_now.is_empty());
        assert!(o.found.iter().any(|r| r.x > 10.0 && r.y < 20.0 && r.width > 20.0), "{:?}", o.found);
        assert_eq!(p.next(false), (3, false, Some(0)));
        p.updates.clear();
        assert_eq!(p.next(false), (3, false, Some(1)));
        let to = p.updates.iter().rev().find_map(|u| if let Update::ScrollTo(_, y) = u { Some(*y) } else { None });
        assert!(to.is_some_and(|y| (500.0..1000.0).contains(&y)), "{to:?}");
        let now = p.s.overlay().found_now;
        assert!(!now.is_empty() && now.iter().all(|r| r.y >= 1000.0 && r.bottom() <= 1020.0), "{now:?}");
        // Typing on stays there if it can.
        assert_eq!(p.find("cat b"), (1, false, Some(0)));
        assert_eq!(p.find("cat"), (3, false, Some(1)));
        assert_eq!(p.next(false).2, Some(2));
        assert_eq!(p.next(false).2, Some(0));
        assert_eq!(p.next(true).2, Some(2));
        // The page changes.
        p.updates.clear();
        p.eval("document.querySelector('p').remove(); 1");
        let end = Instant::now() + Duration::from_secs(20);
        while !p.updates.iter().any(|u| matches!(u, Update::Found(f) if f.count == 2)) {
            assert!(Instant::now() < end, "it is not searched again");
            std::thread::sleep(Duration::from_millis(20));
            p.settle();
        }
        assert_eq!(p.next(true), (2, false, Some(0)));
        p.eval("document.body.textContent = ''; 1");
        assert_eq!(p.next(false), (0, false, None));
        assert!(p.s.overlay().found_now.is_empty());
    });
}

/// What is typed is nobody's business. Going to a match opens what it is in.
#[test]
fn a_page_learns_only_where_the_user_goes() {
    let html = format!("{COVERED}{LOG}<script>
        for (const type of ['beforematch', 'toggle', 'scroll', 'keydown', 'input', 'selectionchange', 'focusin', 'blur'])
            addEventListener(type, (e) => note(type, e.target.id), true);
        new MutationObserver((all) => note('changed')).observe(document, {{ subtree: true, childList: true, attributes: true, characterData: true }});
        </script>");
    with(&html, |p| {
        p.eval("log.length = 0; 1");
        for what in ["t", "te", "text"] {
            p.find(what);
        }
        assert_eq!(p.find("text"), (1, false, None));
        assert_eq!(p.eval("[log.join('|'), d.open, i.hidden, scrollY, getSelection().toString()].join()"), ",false,until-found,0,");
        assert_eq!(p.next(false), (1, false, Some(0)));
        assert_eq!(p.eval("[d.open, e.open, o.hidden, i.hidden].join()"), "true,false,false,false");
        assert_eq!(p.eval("log.filter((l) => l.startsWith('before')).join('|')"), "beforematch:i|beforematch:o");
        assert!(p.updates.iter().any(|u| matches!(u, Update::ScrollTo(_, y) if *y > 2600.0)));
        assert!(!p.s.overlay().found_now.is_empty());
    });
    // A listener may remove what was found.
    with(&html, |p| {
        p.eval("i.addEventListener('beforematch', () => document.body.textContent = ''); 1");
        assert_eq!(p.find("text").0, 1);
        assert_eq!(p.next(false), (0, false, None));
    });
}

/// `top`, `right`, `bottom` and `left` as scripts see them, for one layout.
#[test]
fn insets_are_what_layout_makes_of_them() {
    let html = "<style>#o { position: relative; width: 400px; height: 200px; padding: 5px; border: 3px solid } #o * { margin: 0 }</style>
        <div id=o><p id=a style='position:absolute;width:50px;height:20px;padding:1px;border:2px solid;margin:4px;bottom:3px;left:10%'></p>
        <p id=r style='position:relative;left:25%'>x</p><span id=i style='position:relative;top:7px'>x</span>
        <p id=n style='position:relative;display:none;left:25%'></p><p id=s style='position:sticky;top:2px'>x</p></div><script>1</script>";
    with(html, |p| {
        p.eval("const of = (e) => ['top', 'right', 'bottom', 'left'].map((n) => getComputedStyle(e)[n]).join(' '); 1");
        let before = p.s.generation();
        // The area for `a` is 410 by 210, with 66 + 8 by 26 + 8 for `a` itself.
        let got = p.eval("a.style.width = '60px'; [a, r, i, n, s].map(of).join('|')");
        assert_eq!(got, "173px 295px 3px 41px|0px -100px 0px 100px|7px 0px -7px 0px|auto auto auto 25%|2px auto auto auto");
        assert!(p.s.generation() <= before + 1);
        // Without a document around it there is nothing.
        assert_eq!(p.eval("of(document.createElement('p')).trim()"), "");
    });
}

/// What is skipped as it is far away stays so while the user types.
#[test]
fn a_search_does_not_show_what_is_skipped() {
    let html = format!("<div style='height:9000px'></div><div id=s style='content-visibility:auto;contain-intrinsic-size:100px'><p id=far>needle</p></div>{LOG}<script>
        addEventListener('contentvisibilityautostatechange', () => note('state'), true);
        new ResizeObserver(() => note('size')).observe(s);
        new IntersectionObserver(() => note('seen')).observe(far);
        </script>");
    with(&html, |p| {
        p.settle();
        let state = "[scrollY, s.offsetHeight, far.checkVisibility({ contentVisibilityAuto: true })].join()";
        let before = p.eval(state);
        p.eval("log.length = 0; 1");
        assert_eq!(p.find("needle"), (1, false, None));
        p.settle();
        assert_eq!(p.eval("log.join('|')"), "");
        assert_eq!(p.eval(state), before);
    });
}

/// The text of a frame belongs to somebody else.
#[test]
fn a_search_does_not_look_into_frames() {
    with("<p>needle</p><iframe srcdoc='needle needle'></iframe><iframe sandbox srcdoc='needle'></iframe>", |p| {
        assert_eq!(p.find("needle").0, 1);
    });
}

/// Many matches in a long page.
#[test]
fn searching_a_long_page_takes_steps_by_its_length() {
    let time = |n: usize| {
        let html = format!("<style>p {{ margin: 0 }}</style>{}", "<p>some <b>nee</b>dle here</p>".repeat(n));
        let mut took = Duration::MAX;
        with(&html, |p| {
            p.find("some");
            for what in ["needle", "needle h", "needle"] {
                let start = Instant::now();
                assert_eq!(p.find(what), (n, false, None));
                assert!(!p.s.overlay().found.is_empty());
                took = took.min(start.elapsed());
            }
            let start = Instant::now();
            for i in 0..20 {
                assert_eq!(p.next(false).2, Some(i));
                p.s.overlay();
            }
            println!("{n}: search {took:?}, next {:?}", start.elapsed() / 20);
        });
        took
    };
    // One element with all the lines, and the user is in the middle of it.
    with(&format!("<pre>{}</pre>", "some needle here\n".repeat(5_000)), |p| {
        p.send(Command::Scroll(0.0, 40_000.0));
        p.find("needle");
        let o = p.s.overlay();
        assert!(o.found.iter().any(|r| r.bottom() > 40_000.0 && r.y < 40_400.0), "{:?}", o.found.first());
    });
    let (few, many) = (time(1_000), time(8_000));
    assert!(many < few * 30 + Duration::from_millis(50), "{few:?} {many:?}");
    with(&"<p>ab ab</p>".repeat(6_000), |p| assert_eq!(p.find("ab"), (10_000, true, None)));
}

/// Does something with a page on a thread of its own, as what is tested here
/// would never come back.
fn within(most: Duration, html: String, act: impl FnOnce(&mut Page) + Send + 'static) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut o = options();
        o.load.scripts.budget = Duration::from_secs(2);
        with_options(&html, o, act);
        let _ = tx.send(());
    });
    rx.recv_timeout(most).expect("the page is away, or the thread has panicked");
}

/// Patterns of the page are code of the page: they do not hold the window up,
/// be it one or many.
#[test]
fn a_pattern_without_an_end() {
    let bad = format!("<input pattern='(x+x+)+y' value='{}'>", "x".repeat(48));
    let form = format!("<form onsubmit='return false'><input id=i pattern='(x+x+)+y' value='{}'>{}<button id=b>go</button></form><p id=p>x</p>", "x".repeat(48), bad.repeat(100));
    within(Duration::from_secs(20), form.clone(), |p| {
        p.click_on("#b");
        assert_eq!(p.eval("1 + 1"), "2");
    });
    within(Duration::from_secs(20), form, |p| {
        p.click_on("#i");
        p.type_text("x");
        p.click_on("#p");
        assert_eq!(p.eval("1 + 1"), "2");
    });
    // The others are still judged.
    within(Duration::from_secs(20), "<form onsubmit='return false'><input id=i required><input id=j value=x><button id=b>go</button></form>".into(), |p| {
        p.click_on("#b");
        assert_eq!(p.eval("[i.matches(':user-invalid'), j.matches(':user-valid')] + ''"), "true,true");
    });
}

/// Keys scroll what was clicked last, also if that is gone.
#[test]
fn keys_scroll_what_was_clicked() {
    let page = "<style>body{margin:0}.s{overflow:auto;height:200px}.t{height:3000px}</style>\
        <div class=s id=o><div class=s id=i><p id=p style='margin:0'>text</p><div class=t></div></div><div class=t></div></div><div class=t></div>";
    // Only pages with scripts have anything to run them.
    with(&format!("{page}<script>0</script>"), |p| {
        let moved = |p: &mut Page| {
            p.key(Key::Down);
            p.eval("now = [o.scrollTop > 0, i.scrollTop > 0].join(); o.scrollTop = i.scrollTop = 0; now")
        };
        let to_page = |p: &mut Page| p.updates.drain(..).any(|u| matches!(u, Update::KeyDefault(..)));
        assert_eq!(moved(p), "false,false");
        assert!(to_page(p));
        p.click(10.0, 10.0);
        assert_eq!(moved(p), "false,true");
        assert!(!to_page(p));
        p.eval("p.remove(); 0");
        assert_eq!(moved(p), "false,true");
        p.eval("gone = i; i.remove(); 0");
        assert_eq!(p.eval("gone.isConnected"), "false");
        p.key(Key::Down);
        assert_eq!(p.eval("o.scrollTop > 0"), "true");
        // Beside all of them it is the page again.
        p.eval("o.scrollTop = 0; 0");
        p.click(10.0, 300.0);
        p.updates.clear();
        p.key(Key::Down);
        assert_eq!(p.eval("o.scrollTop"), "0");
        assert!(to_page(p));
    });
}

/// The mouse is for the element that holds the pointer, as long as the browser says so.
#[test]
fn an_element_that_holds_the_pointer_hears_of_the_mouse() {
    use lean_js::{PermissionAsk, POINTER_HELD};
    let page = format!("{LOG}<div id=a style='height:100px'>a</div><div id=b style='height:100px'>b</div><script>
        a.onclick = () => a.requestPointerLock().then(() => note('held'), (e) => note(e.name));
        b.onmousemove = () => note('b');
        a.onmousemove = (e) => note('a', e.movementX, e.movementY, e.clientX, e.clientY);
        a.onmousedown = () => note('down'); document.onpointerlockchange = () => note('change', document.pointerLockElement?.id);</script>");
    with(&page, |p| {
        let said = |p: &mut Page| p.eval("log.splice(0).join()");
        let push = |p: &mut Page, x, y| p.mouse(MouseKind::Push, x, y);
        push(p, 5.0, 5.0);
        p.mouse(MouseKind::Move, 10.0, 10.0);
        said(p);
        p.click(10.0, 10.0);
        let asked = |p: &mut Page| {
            let is = |u: &Update| matches!(u, Update::Permission(w) if matches!(w.ask, PermissionAsk::Pointer(_)));
            let at = p.updates.iter().position(is).expect("a question");
            let Update::Permission(wish) = p.updates.remove(at) else { unreachable!() };
            (wish.number, matches!(wish.ask, PermissionAsk::Pointer(Some(_))))
        };
        let (number, begins) = asked(p);
        assert!(begins);
        p.send(Command::Permission { number, answer: Some(POINTER_HELD.into()) });
        let begun = said(p);
        assert!(begun.starts_with("down") && begun.contains("change:a") && begun.contains("held"), "{begun}");
        push(p, 3.0, -4.0);
        p.mouse(MouseKind::Move, 10.0, 150.0);
        p.mouse(MouseKind::Down(0), 10.0, 150.0);
        assert_eq!(said(p), "a:3:-4:10:10,down");
        p.mouse(MouseKind::Up(0), 10.0, 150.0);
        push(p, f32::NAN, f32::INFINITY);
        said(p);
        // The browser ends it.
        p.send(Command::Permission { number, answer: None });
        push(p, 3.0, 4.0);
        assert_eq!(said(p), "change:");
        p.mouse(MouseKind::Move, 10.0, 150.0);
        assert_eq!(said(p), "b");
        // And so does the page, if the element goes.
        p.updates.clear();
        p.click(10.0, 10.0);
        let (number, _) = asked(p);
        p.send(Command::Permission { number, answer: Some(POINTER_HELD.into()) });
        p.eval("a.remove(); 0");
        push(p, 1.0, 1.0);
        assert_eq!((asked(p), p.eval("document.pointerLockElement").as_str()), ((number, false), "null"));
    });
}

/// What script marks is painted as `::highlight()` says, and goes along with the document.
#[test]
fn ranges_are_painted_as_highlights() {
    let page = "<style>body{color:blue}::highlight(a){background:lime;color:red}::highlight(b){background:yellow}</style>\
        <p id=p style='margin:0'>one two three</p><p id=q>four <b>five</b></p><script>0</script>";
    with(page, |p| {
        let seen = |p: &mut Page| {
            let area = lean_paint::Rect::new(0.0, 0.0, 600.0, 400.0);
            let list = p.s.paint(|l, fonts, _| l.display_list(fonts, area)).unwrap();
            let red = list.text_runs().iter().filter(|r| (r.color.r, r.color.b) == (255, 0)).count();
            let ground = |want| {
                let one = |c: &lean_paint::Command| match c {
                    lean_paint::Command::FillRect(r, c) if (c.r, c.g, c.b) == want => Some(r.width.round() as i32),
                    _ => None,
                };
                list.commands().iter().filter_map(one).collect::<Vec<_>>()
            };
            (red, ground((0, 255, 0)), ground((255, 255, 0)))
        };
        let nothing = (0, Vec::new(), Vec::new());
        assert_eq!(seen(p), nothing);
        let before = p.s.generation();
        p.eval("t = p.firstChild; r = new Range(); r.setStart(t, 4); r.setEnd(t, 7); h = new Highlight(r); CSS.highlights.set('none', h); 0");
        assert_eq!((seen(p), p.s.generation()), (nothing.clone(), before));
        p.eval("CSS.highlights.delete('none'); CSS.highlights.set('a', h); 0");
        let wide = p.eval("Math.round(r.getBoundingClientRect().width)").parse::<i32>().unwrap();
        let (red, lime, yellow) = seen(p);
        assert!(red == 1 && lime == [wide] && yellow.is_empty(), "{red} {lime:?} {yellow:?}, want {wide}");
        assert!(!p.s.is_dirty());
        // It goes along, and is another one if script says so.
        p.eval("t.insertData(0, 'a longer start: '); 0");
        assert_eq!(seen(p).1, [wide]);
        p.eval("r.setEnd(t, t.length); 0");
        assert!(seen(p).1[0] > wide);
        // One over the other: the letters are still red.
        p.eval("s = new StaticRange({ startContainer: p, startOffset: 0, endContainer: q, endOffset: 2 }); i = new Highlight(s); CSS.highlights.set('b', i); 0");
        let (red, lime, yellow) = seen(p);
        assert!(red == 1 && lime.len() == 1 && yellow.len() == 4, "{red} {lime:?} {yellow:?}");
        p.eval("i.priority = -1; h.clear(); 0");
        assert!(seen(p).1.is_empty() && seen(p).2.len() == 3);
        p.eval("CSS.highlights.clear(); 0");
        assert_eq!(seen(p), nothing);
        assert!(!p.s.is_dirty());
    });
}

/// `Range.getClientRects`: the pieces of text, and elements that are in it as a whole.
#[test]
fn a_range_has_the_boxes_of_its_text() {
    let page = "<p id=p style='margin:0;width:300px'>one \u{1f600}two <b id=b>three</b></p><p id=m style='margin:0;float:left'></p>\
        <div id=s style='clear:both;overflow:auto;height:40px'><p id=q style='margin:0;height:300px'>far</p></div>\
        <div id=f style='position:fixed;left:50px;top:70px'>held</div><div style='height:3000px'></div><script>
        const of = (a, i, b, j) => { const r = new Range(); r.setStart(a, i); r.setEnd(b, j); return r; };
        const wide = (text) => { m.textContent = text; return m.getBoundingClientRect().width; };
        const near = (a, b) => Math.abs(a - b) < 1.5;
        const show = (r) => [...r.getClientRects()].map((b) => [b.x, b.y, b.width, b.height].map(Math.round).join(' ')).join();</script>";
    with(page, |p| {
        let is = |p: &mut Page, js: &str| assert_eq!(p.eval(js), "true", "{js}");
        p.eval("t = p.firstChild; one = of(t, 6, t, 9).getBoundingClientRect(); 0");
        is(p, "near(one.x, wide('one \u{1f600}')) && near(one.width, wide('two')) && one.y === 0 && one.height === 20");
        // A place between two letters has no width, also at the end.
        is(p, "c = of(t, 6, t, 6).getClientRects(); c.length === 1 && c[0].width === 0 && near(c[0].x, one.x)");
        is(p, "d = of(t, 10, t, 10).getBoundingClientRect(); d.width === 0 && d.x > one.right");
        // Both texts and the element.
        is(p, "of(p, 0, p, 2).getClientRects().length === 3");
        is(p, "of(t, 6, b.firstChild, 2).getClientRects().length === 2");
        assert_eq!(p.eval("of(p, 1, p, 1).getClientRects().length + show(new Range())"), "0");
        assert_eq!(p.eval("m.textContent = ''; show(of(q, 0, q, 1)).split(' ').slice(0, 2).join()"), "0,20");
        assert_eq!(p.eval("s.scrollTop = 5; show(of(q, 0, q, 1)).split(' ').slice(0, 2).join()"), "0,15");
        assert_eq!(p.eval("scrollTo(0, 10); show(of(q, 0, q, 1)).split(' ').slice(0, 2).join()"), "0,5");
        assert_eq!(p.eval("show(of(f, 0, f, 1)).split(' ').slice(0, 2).join()"), "50,70");
    });
}

/// Nor does an observer that hears of what the end of the document makes.
#[test]
fn an_observer_without_an_end() {
    for tail in ["", "<p id=x>some text &am", "<table><tr>text", "<textarea>abc"] {
        let html = format!("<script>new MutationObserver(() => {{ for (;;); }}).observe(document, {{ childList: true, subtree: true, characterData: true }})</script>{tail}");
        within(Duration::from_secs(30), html, |p| {
            p.s.command(Command::Eval("1 + 1".into()), Instant::now());
            assert!(p.s.take_updates().iter().any(|u| matches!(u, Update::Evaluated(Ok(v)) if v == "2")));
        });
    }
}

#[test]
fn computed_styles_of_pseudo_elements() {
    let page = "<style>body{margin:0;width:400px;color:blue}::selection{background:lime}#d::selection{color:red}\
        #i::placeholder{color:teal;opacity:.5;direction:rtl}li::marker{color:red;width:9px}.x::placeholder{color:red}\
        #d{width:200px;padding:10px}#d::before{content:'x';display:block;width:50%;height:10px;padding-left:10%}\
        #d::first-letter{margin-left:3px;position:absolute;transition:all 1s}#d::first-line{color:red;margin-left:3px}\
        #d::backdrop{color:red}</style><div id=d>a<b id=b>b</b></div><input id=i placeholder=p><ul><li id=l>x</ul><script>0</script>";
    with(page, |p| {
        p.eval("const c=(e,s,...n)=>n.map((n)=>getComputedStyle(e,s).getPropertyValue(n)).join('|')");
        for (ask, want) in [
            ("c(d,'::selection','color','background-color','width')", "rgb(255, 0, 0)|rgb(0, 255, 0)|auto"),
            ("c(b,'::selection','color','background-color')", "rgb(255, 0, 0)|rgb(0, 255, 0)"),
            ("c(i,'::placeholder','color','opacity','direction')", "rgb(0, 128, 128)|0.5|ltr"),
            ("c(l,'::marker','color','width','display')", "rgb(255, 0, 0)|auto|block"),
            ("c(d,'::backdrop','color','position')", "rgb(255, 0, 0)|fixed"),
            ("c(d,'::before','width','height','padding-left')", "100px|10px|20px"),
            ("c(d,'::first-letter','margin-left','position','transition-duration')", "3px|static|0s"),
            ("c(d,'::first-line','color','margin-left')", "rgb(255, 0, 0)|0px"),
            // A rule that begins to match later.
            ("i.className='x'; i.id='j'; c(j,'::placeholder','color')", "rgb(255, 0, 0)"),
            // What is no such selector, and what is none at all.
            ("[':marker','::nothing','::before '].map((s)=>getComputedStyle(d,s).length+c(d,s,'color')).join()", "0,0,0"),
            ("c(d,'before','width')+c(d,':bef\\\\ore','width')", "200px100px"),
        ] {
            assert_eq!(p.eval(ask), want, "{ask}");
        }
    });
}

/// As scripts that let the user drag something ask before they begin.
#[test]
fn insets_of_a_box_that_has_none() {
    let page = "<style>body{margin:0}#o{position:relative;margin:7px;border:3px solid;padding:10px;width:200px;height:100px;overflow:auto}\
        #a{position:absolute;margin:2px;width:20px;height:30px}</style><div id=o><p style='margin:0;height:300px'></p><i id=a></i></div><script>1</script>";
    with(page, |p| {
        p.eval("const c=()=>['top','right','bottom','left'].map((n)=>getComputedStyle(a)[n]).join()");
        let before = p.eval("c()");
        assert!(before.starts_with("310px,") && before.ends_with(",10px"), "{before}");
        assert_eq!(p.eval("o.scrollTop = 50; c()"), before, "it goes along with what is scrolled");
        assert_eq!(p.eval("a.style.left = '1px'; a.style.top = getComputedStyle(a).top; c().split(',')[0]"), "310px");
    });
}

#[test]
fn drawings_and_pseudo_elements_answer() {
    let page = "<style>body{margin:0}svg{position:absolute;left:10px;top:20px;padding:3px;border:2px solid}\
        #d{color:lime}#d::before{content:'x';color:red}</style>\
        <svg id=s width=200 height=100 viewBox='0 0 100 100'><g id=g transform='translate(10 5)'>\
        <rect id=r x=1 y=2 width=20 height=10 fill=red stroke-width=4 /></g></svg><div id=d>a</div><script>0</script>";
    with(page, |p| {
        p.eval("const f=(r)=>[r.x,r.y,r.width,r.height].join()");
        assert_eq!(p.eval("f(r.getBoundingClientRect())"), "76,32,20,10");
        assert_eq!(p.eval("f(r.getBBox())"), "1,2,20,10");
        assert_eq!(p.eval("f(s.getBoundingClientRect())"), "10,20,210,110");
        assert_eq!(p.eval("const c=getComputedStyle(r);c.fill+c.strokeWidth"), "rgb(255, 0, 0)4px");
        assert_eq!(p.eval("getComputedStyle(d,'::before').color+getComputedStyle(d,':after').color"), "rgb(255, 0, 0)rgb(0, 255, 0)");
        assert_eq!(p.eval("getComputedStyle(d,'::after').content+getComputedStyle(d,'::what').color"), "none");
    });
}

/// A text area with twenty lines of 20 px, of which five are seen.
const AREA: &str = "<style>#t{font:16px/20px Helvetica;position:absolute;left:0;width:200px;height:100px;padding:0;border:0;resize:none}</style>
    <textarea id=t style='top:0'></textarea><script>let scrolls = 0; t.onscroll = () => scrolls++;
    t.value = Array.from({ length: 20 }, (_, i) => 'line ' + (i + 10)).join('\\n');</script>";

#[test]
fn a_text_area_is_scrolled_to_the_caret() {
    with(AREA, |p| {
        let top = |p: &mut Page| p.eval("t.scrollTop").parse::<f32>().unwrap();
        let caret = |p: &mut Page| p.s.overlay().caret;
        assert_eq!(p.eval("t.scrollHeight + ' ' + t.clientHeight"), "400 100");
        p.click(10.0, 10.0);
        assert_eq!(top(p), 0.0);
        for _ in 0..4 {
            p.key(Key::Down);
        }
        assert_eq!(top(p), 0.0);
        p.key(Key::Down);
        assert!((15.0..=22.0).contains(&top(p)), "{}", top(p));
        assert_eq!(p.eval("scrolls > 0"), "true");
        // What is typed goes where the caret is seen.
        let at = caret(p).unwrap();
        assert!(at.y >= 75.0 && at.bottom() <= 100.5, "{at:?}");
        // By pages, and back.
        p.key(Key::PageDown);
        let far = top(p);
        assert!((80.0..=110.0).contains(&far), "{far}");
        assert!(caret(p).is_some());
        let line = p.eval("t.value.slice(0, t.selectionStart).split('\\n').length").parse::<i32>().unwrap();
        assert!((9..=11).contains(&line), "{line}");
        p.key(Key::PageUp);
        assert!(top(p) < 40.0);
        (0..9).for_each(|_| p.key(Key::PageDown));
        assert_eq!(top(p), 300.0);
        assert_eq!(p.eval("t.selectionStart === t.value.length"), "true");
        // A new line at the end has a place too.
        p.key(Key::Enter);
        assert_eq!(top(p), 320.0);
        assert!(caret(p).unwrap().bottom() <= 100.5);
        (0..9).for_each(|_| p.key(Key::PageUp));
        assert_eq!((top(p), p.eval("t.selectionStart")), (0.0, "0".into()));
        // What is pasted ends where the caret is.
        let command = Mods { meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
        let paste = Some("new\n".repeat(10));
        p.send(Command::Key { key: Key::Text("v".into()), mods: command, down: true, paste });
        assert!((95.0..=125.0).contains(&top(p)), "{}", top(p));
        assert!(caret(p).is_some());
        // Away from it, it is not seen, and nothing is outside of the field.
        p.eval("t.scrollTop = 0");
        assert_eq!(caret(p), None);
        p.eval("t.select()");
        let marks = p.s.overlay().selection;
        assert!(!marks.is_empty() && marks.iter().all(|r| r.y >= 0.0 && r.bottom() <= 100.0), "{marks:?}");
        // A click goes to the line that is seen there.
        p.eval("t.scrollTop = 200");
        p.click(1.0, 30.0);
        assert_eq!(p.eval("t.value.slice(0, t.selectionStart).split('\\n').length"), "12");
    });
}

#[test]
fn the_wheel_turns_a_text_area() {
    with(AREA, |p| {
        p.mouse(MouseKind::Move, 10.0, 10.0);
        p.send(Command::Wheel { point: (10.0, 10.0), delta: (0.0, 60.0), mods: Mods::default(), notched: false });
        assert_eq!(p.eval("t.scrollTop"), "60");
        p.eval("t.style.overflow = 'hidden'");
        p.now += Duration::from_secs(1);
        p.send(Command::Wheel { point: (10.0, 10.0), delta: (0.0, 60.0), mods: Mods::default(), notched: false });
        assert_eq!(p.eval("t.scrollTop"), "60");
    });
}

/// The page goes along with the caret, but not when script moves it.
#[test]
fn the_page_is_scrolled_to_the_caret() {
    let page = "<div id=box style='height:100px;overflow:auto'><p style='height:150px'></p><input id=i></div><p style='height:1000px'></p>
        <textarea id=t style='display:block;font:16px/20px Helvetica;height:600px;padding:0;border:0'></textarea><p style='height:900px'></p><script>0</script>";
    with(page, |p| {
        let at = |p: &mut Page| p.eval("scrollY").parse::<f32>().unwrap();
        p.eval("i.focus({ preventScroll: true })");
        assert_eq!((at(p), p.eval("box.scrollTop")), (0.0, "0".into()));
        p.type_text("a");
        assert!(p.eval("box.scrollTop").parse::<f32>().unwrap() > 50.0);
        assert_eq!(at(p), 0.0);
        p.eval("t.focus({ preventScroll: true }); t.value = 'x\\n'.repeat(25); t.setSelectionRange(0, 0)");
        assert_eq!(at(p), 0.0);
        p.type_text("b");
        let first = at(p);
        assert!((700.0..=760.0).contains(&first), "{first}");
        for _ in 0..20 {
            p.key(Key::Down);
        }
        let caret = p.s.overlay().caret.unwrap();
        let now = at(p);
        assert!(now > first && caret.y >= now && caret.bottom() <= now + 400.5, "{caret:?} {now}");
        // Somewhere else, the next letter brings it back.
        p.send(Command::Scroll(0.0, 0.0));
        p.type_text("c");
        assert!((at(p) - now).abs() < 1.0);
    });
}

/// There script puts in what is typed, some of them a bit later.
#[test]
fn the_caret_of_a_script_is_followed() {
    for late in ["f()", "setTimeout(f, 1)"] {
        let page = format!("<div id=e contenteditable style='height:100px;overflow:auto;white-space:pre-wrap'></div><script>
            const text = e.appendChild(document.createTextNode('a\\n'.repeat(40) + 'end'));
            getSelection().collapse(text, 0);
            e.onkeydown = (event) => {{
                const f = () => getSelection().collapse(text, event.key === 'End' ? text.length : 0);
                event.preventDefault();
                {late};
            }};</script>");
        with(&page, |p| {
            p.click(5.0, 5.0);
            p.eval("getSelection().collapse(text, 0)");
            assert_eq!(p.eval("e.scrollTop"), "0");
            p.key(Key::End);
            std::thread::sleep(Duration::from_millis(5));
            p.eval("e.dataset.x = 1");
            assert!(p.eval("e.scrollTop").parse::<f32>().unwrap() > 600.0, "{late}");
            p.key(Key::Home);
            std::thread::sleep(Duration::from_millis(5));
            p.eval("e.dataset.x = 2");
            assert_eq!(p.eval("e.scrollTop"), "0");
        });
    }
}

#[test]
fn selecting_goes_on_while_the_pointer_rests_past_the_edge() {
    let page = format!("{AREA}<div style='height:120px'></div><div id=b style='width:200px;height:60px;overflow:auto'></div><p id=q>below</p>
        <div id=c></div><script>for (const [e, n] of [[b, 30], [c, 100]]) for (let i = 0; i < n; i++) e.append('row ' + i, document.createElement('br'));</script>");
    with(&page, |p| {
        let rest = |p: &mut Page| {
            for _ in 0..150 {
                p.now += Duration::from_millis(20);
                p.settle();
            }
        };
        p.mouse(MouseKind::Move, 1.0, 5.0);
        p.mouse(MouseKind::Down(0), 1.0, 5.0);
        p.mouse(MouseKind::Move, 50.0, 110.0);
        rest(p);
        p.mouse(MouseKind::Up(0), 50.0, 110.0);
        assert_eq!(p.eval("t.scrollTop + ' ' + t.selectionStart"), "300 0");
        assert!(p.eval("t.value.length - t.selectionEnd").parse::<i32>().unwrap() < 8);
        // It ends with the button.
        p.eval("t.scrollTop = 0");
        rest(p);
        assert_eq!(p.eval("t.scrollTop"), "0");
        // A box, and then the page.
        p.now += Duration::from_secs(1);
        p.mouse(MouseKind::Move, 5.0, 130.0);
        p.mouse(MouseKind::Down(0), 5.0, 130.0);
        p.mouse(MouseKind::Move, 40.0, 190.0);
        rest(p);
        assert_eq!(p.eval("b.scrollTop + b.clientHeight === b.scrollHeight"), "true");
        assert_eq!(p.eval("scrollY"), "0");
        p.mouse(MouseKind::Move, 40.0, 450.0);
        rest(p);
        p.mouse(MouseKind::Up(0), 40.0, 450.0);
        assert!(p.eval("scrollY").parse::<f32>().unwrap() > 1000.0);
        assert!(p.updates.iter().any(|u| matches!(u, Update::ScrollTo(..))));
        assert!(p.s.overlay().selection.len() > 100);
    });
}

/// The document stops where the server waits; the page is shown by then.
#[test]
fn a_target_that_comes_late_is_scrolled_to() {
    use std::io::{Read, Write};
    for (tail, moves, want) in [
        ("<p id=part>here</p>", false, Some(1000.0)),
        // The user is somewhere else already.
        ("<p id=part>here</p>", true, None),
        ("<p id=other>here</p>", false, None),
    ] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/#part", listener.local_addr().unwrap());
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (mut got, mut chunk) = (Vec::new(), [0u8; 2048]);
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    _ => return,
                }
            }
            // Without a word about its encoding a document this short is waited for to the end.
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\nconnection: close\r\n\r\n";
            let start = "<!doctype html><style>body,p{margin:0}</style><script>0</script><div style='height:1000px'>start</div>";
            let _ = stream.write_all(format!("{head}{start}").as_bytes());
            let _ = stream.flush();
            let _ = wait.recv();
            let _ = stream.write_all(format!("{tail}<div style='height:2000px'></div>").as_bytes());
        });
        let client = Arc::new(Client::new(Default::default()));
        let mut arrived = Arrived::fetch(&client, &Navigation::to(url), options()).unwrap();
        // This waits for the place for two seconds.
        let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
        let mut p = Page { s, now: Instant::now(), updates: Vec::new() };
        p.settle();
        if moves {
            p.send(Command::Scroll(0.0, 50.0));
        }
        p.updates.clear();
        go.send(()).unwrap();
        server.join().unwrap();
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            p.settle();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(p.eval("document.readyState"), "complete");
        let to: Vec<f32> = p.updates.iter().filter_map(|u| if let Update::ScrollTo(_, y) = u { Some(*y) } else { None }).collect();
        assert_eq!(to, Vec::from_iter(want), "{tail} {moves}");
    }
}

/// What is typed into a textarea is no node of the page, but shows and can be found.
#[test]
fn what_is_typed_into_a_textarea_is_text_of_the_page() {
    with("<form id=f><textarea id=t minlength=9>markup</textarea></form><script>0</script>", |p| {
        assert!(p.shows("markup"));
        p.click_on("#t");
        p.type_text("zz");
        assert_eq!(p.eval("[t.textContent, t.value.length, t.validity.tooShort].join()"), "markup,8,true");
        assert!(p.shows("zz"));
        // It is not of the user any more.
        p.eval("f.reset()");
        assert_eq!(p.eval("[t.value, t.validity.tooShort].join()"), "markup,false");
        assert!(!p.shows("zz"));
    });
}

#[test]
fn video_choices_are_for_one_menu_and_one_element() {
    use lean_ipc::act::VideoAction;
    with("<style>video{display:block;width:160px;height:90px}</style><video id=a></video><video id=b></video>", |p| {
        assert!(p.s.has_scripts());
        let menu = |p: &mut Page, selector: &str| {
            let (x, y) = p.at(selector);
            p.under(x, y, Mods::default()).unwrap();
            p.updates.iter().find_map(|u| match u {
                Update::Menu(m) => m.video.as_ref().map(|v| v.token),
                _ => None,
            }).unwrap()
        };
        let old = menu(p, "#a");
        let current = menu(p, "#b");
        p.send(Command::Video(old, VideoAction::Controls));
        p.send(Command::Video(current, VideoAction::Loop));
        p.send(Command::Video(current, VideoAction::Controls));
        assert_eq!(p.eval("[a.hasAttribute('controls'),b.hasAttribute('loop'),b.hasAttribute('controls')].join()"), "false,true,false");
        let token = menu(p, "#b");
        p.send(Command::Video(token, VideoAction::Controls));
        assert_eq!(p.eval("b.hasAttribute('controls')"), "true");
        assert_eq!(p.s.overlay().players.len(), 1);
    });
}

#[test]
fn color_and_date_choices_change_the_field() {
    with("<input id=c type=color><input id=d type=date value=2024-02-01><script>let changed=[];document.onchange=e=>changed.push(e.target.value)</script>", |p| {
        p.click_on("#c");
        p.send(Command::Choose(Some(2)));
        assert_eq!(p.eval("c.value"), "#ff0000");
        let (x,y) = p.at("#d");
        let half = p.eval("d.getBoundingClientRect().width/2").parse::<f32>().unwrap();
        p.click(x+half-9.0,y);
        p.send(Command::Choose(Some(28)));
        assert_eq!(p.eval("changed.join()"), "#ff0000,2024-02-29");
    });
}

#[test]
fn printing_restores_inner_scroll_before_afterprint() {
    with("<style>#port{overflow:auto;height:40px}@media print{#port{height:400px}}</style>
        <div id=port><div style='height:300px'></div></div>
        <script>let seen = -1; addEventListener('afterprint', () => seen = document.querySelector('#port').scrollTop)</script>", |p| {
        assert_eq!(p.eval("document.querySelector('#port').scrollTop = 90; document.querySelector('#port').scrollTop"), "90");
        p.send(Command::Print { keep: true });
        assert_eq!(p.eval("[seen,document.querySelector('#port').scrollTop].join()"), "90,90");
    });
}

#[test]
fn print_budget_failure_returns_the_job_and_restores_screen_media() {
    with(
        "<style>@page{size:100px 32px;margin:0}@media print{body{height:100000px}}</style>
        <script>window.done = 0; addEventListener('afterprint', () => window.done++)</script>",
        |p| {
            p.send(Command::PrintWith {
                job: 17,
                keep: false,
                backgrounds: false,
                percent: 100,
            });
            assert!(p.updates.iter().any(|u| matches!(u, Update::Printed(17, lean_shell::download::Save::Failed { why, .. }) if !why.is_empty())));
            assert_eq!(
                p.eval("[window.done,matchMedia('print').matches].join()"),
                "1,false"
            );
        },
    );
}

#[test]
fn multiple_selection_toggles_only_one_option() {
    with(
        "<select id=s multiple><option selected>One<option>Two</select><script>0</script>",
        |p| {
            p.click_on("#s");
            p.send(Command::Choose(Some(1)));
            assert_eq!(p.eval("s.selectedOptions.length"), "2");
            p.click_on("#s");
            p.send(Command::Choose(Some(0)));
            assert_eq!(p.eval("s.value"), "Two");
        },
    );
}

#[test]
fn multiple_arrows_move_focus_and_space_toggles_only_that_option() {
    with("<select id=s multiple size=2><option selected>A<option selected>B<option>C<option>D</select><script>0</script>", |p| {
        p.eval("s.focus()");
        p.key(Key::Down);
        p.key(Key::Down);
        assert_eq!(p.eval("s.scrollTop > 0"), "true");
        let selected = "[...s.selectedOptions].map(o=>o.textContent).join()";
        assert_eq!(p.eval(selected), "A,B");
        p.key(Key::Text(" ".into()));
        assert_eq!(p.eval(selected), "A,B,C");
        p.key(Key::Text(" ".into()));
        assert_eq!(p.eval(selected), "A,B");
    });
}

#[test]
fn select_paints_the_current_option_after_each_change() {
    fn glyphs(p: &mut Page) -> Vec<u16> {
        p.s.paint(|layout, fonts, _| {
            let list = layout.display_list(fonts, lean_paint::Rect::new(0.0, 0.0, 600.0, 400.0));
            list.text_runs().iter().flat_map(|run| list.glyphs(run)).map(|g| g.id).collect()
        }).unwrap()
    }

    let mut ticket = Vec::new();
    with("<select><option>Tageskarte</select>", |p| ticket = glyphs(p));
    assert!(!ticket.is_empty());
    with("<select required id=s><option value=''>Bitte wählen<option>Tageskarte</select><script>0</script>", |p| {
        let prompt = glyphs(p);
        assert_ne!(prompt, ticket);
        assert_eq!(p.eval("s.selectedIndex = 1; [s.value, s.checkValidity()].join()"), "Tageskarte,true");
        assert_eq!(glyphs(p), ticket);
        assert_eq!(p.eval("s.selectedIndex = 0; [s.value, s.checkValidity()].join()"), ",false");
        assert_eq!(glyphs(p), prompt);
        p.eval("s.value = 'Tageskarte'");
        assert_eq!(glyphs(p), ticket);
    });
}
