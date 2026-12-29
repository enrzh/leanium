//! What a page tells someone who does not see it, and which words of a field it has the
//! browser check.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_ipc::access::{state, Live, Node, Role, Touch, Tree, Words};
use lean_net::Client;
use lean_shell::session::{Arrived, Cancel, Command, Key, Mods, MouseKind, Navigation, PageSession, SessionOptions, Update};

struct Page<'a> {
    s: PageSession<'a>,
    updates: Vec<Update>,
}

fn with(html: &str, f: impl FnOnce(&mut Page)) {
    // Nothing is evaluated in a page without a script.
    still(&format!("{html}<script>0</script>"), f);
}

/// The page as it is: without a script of its own it has no engine for them.
fn still(html: &str, f: impl FnOnce(&mut Page)) {
    let client = Arc::new(Client::new(Default::default()));
    let html = format!("<!doctype html><title>The page</title><style>*{{margin:0;border:0;padding:0}}</style>{html}");
    let coded: String = html.bytes().map(|b| format!("%{b:02x}")).collect();
    let url = format!("data:text/html;charset=utf-8,{coded}");
    let mut arrived = Arrived::fetch(&client, &Navigation::to(url), SessionOptions::default()).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut page = Page { s, updates: Vec::new() };
    page.settle();
    f(&mut page);
}

impl Page<'_> {
    fn settle(&mut self) {
        for _ in 0..20 {
            let now = Instant::now();
            if self.s.wake_at(now).is_some_and(|t| t <= now) {
                self.s.run(now);
            }
            self.s.animate();
            self.s.refresh();
        }
        self.updates.extend(self.s.take_updates());
    }

    fn send(&mut self, c: Command) {
        self.s.command(c, Instant::now());
        self.settle();
    }

    fn eval(&mut self, js: &str) -> String {
        self.send(Command::Eval(js.into()));
        self.updates.iter().rev().find_map(|u| if let Update::Evaluated(v) = u { v.clone().ok() } else { None }).unwrap()
    }

    /// The next thing of a kind that it tells.
    fn next<T>(&mut self, pick: impl Fn(&Update) -> Option<T>) -> T {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            self.settle();
            if let Some(found) = std::mem::take(&mut self.updates).iter().rev().find_map(&pick) {
                return found;
            }
            assert!(Instant::now() < until, "nothing comes");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn tree(&mut self) -> Arc<Tree> {
        self.next(|u| if let Update::Access(t) = u { Some(t.clone()) } else { None })
    }

    fn words(&mut self) -> Words {
        self.next(|u| if let Update::Words(Some(w)) = u { Some((**w).clone()) } else { None })
    }

    fn click(&mut self, point: (f32, f32)) {
        for kind in [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)] {
            self.send(Command::Mouse { kind, point, mods: Mods::default() });
        }
    }

    fn typed(&mut self, text: &str) {
        for c in text.chars() {
            for down in [true, false] {
                self.send(Command::Key { key: Key::Text(c.to_string()), mods: Mods::default(), down, paste: None });
            }
        }
    }
}

/// The tree in lines: how deep, what and its name.
fn lines(tree: &Tree) -> Vec<String> {
    let mut deep = Vec::new();
    tree.nodes.iter().enumerate().map(|(i, n)| {
        let level = if i == 0 { 0 } else { deep[n.parent as usize] + 1 };
        deep.push(level);
        format!("{}{:?} {}", "-".repeat(level), n.role, n.name).trim_end().to_owned()
    }).collect()
}

fn named(tree: &Tree, name: &str) -> Node {
    tree.nodes.iter().find(|n| n.name == name && n.role != Role::Text).unwrap_or_else(|| panic!("no {name:?} in {:#?}", lines(tree))).clone()
}

#[test]
fn nothing_is_made_unless_someone_asks() {
    with("<p>text", |p| {
        p.eval("document.body.append('more'); 1");
        assert!(!p.updates.iter().any(|u| matches!(u, Update::Access(_) | Update::Words(_))));
    });
}

#[test]
fn html_and_aria_say_what_things_are() {
    let html = "<header><nav aria-label=Site><ul><li><a href=/x>Home</a></ul></nav></header><main><h2>News <em>today</em></h2>
        <div><span>plain</span></div><div style='display:none'>gone</div><div aria-hidden=true>for the eye</div>
        <div role=button tabindex=0 aria-pressed=true>Bold</div><img src=x alt=''><div role=presentation><p>par</p></div>
        <div role=alert>now</div></main>";
    with(html, |p| {
        p.send(Command::Access(true));
        let tree = p.tree();
        let want = [
            "Page The page", "-Banner", "--Navigation Site", "---List", "----ListItem", "-----Link Home", "------Text Home", "-Main", "--Heading News today",
            "---Text News", "---Emphasis", "----Text today", "--Text plain", "--Button Bold", "--Paragraph", "---Text par", "--Alert", "---Text now",
        ];
        assert_eq!(lines(&tree), want);
        assert_eq!(named(&tree, "News today").level, 2);
        assert!(named(&tree, "Bold").is(state::CHECKABLE | state::CHECKED | state::PRESSABLE | state::FOCUSABLE));
        assert!(named(&tree, "Home").is(state::PRESSABLE));
        assert_eq!(tree.nodes.iter().find(|n| n.role == Role::Alert).unwrap().live, Live::Assertive);
    });
}

#[test]
fn a_page_without_scripts_is_read_as_well() {
    let html = "<main><h1>News</h1><a href='#far'>Down</a><label>Name <input value=Ada></label><input type=password value=7351 aria-label=Key>
        <details><summary>More</summary><p>inside</p></details></main><p style='margin-top:3000px' id=far>far";
    still(html, |p| {
        p.send(Command::Eval("1".into()));
        assert!(p.updates.iter().any(|u| matches!(u, Update::Evaluated(Err(_)))), "it has an engine for scripts");
        p.send(Command::Access(true));
        let tree = p.tree();
        let all = lines(&tree);
        for want in ["Page The page", "-Main", "--Heading News", "--Link Down", "--TextField Name", "--PasswordField Key"] {
            assert!(all.iter().any(|l| l == want), "no {want:?} in {all:#?}");
        }
        assert!(!all.iter().any(|l| l.contains("inside")) && !format!("{tree:?}").contains("7351"));
        let (link, field) = (named(&tree, "Down"), named(&tree, "Name"));
        assert_eq!(field.value, "Ada");
        assert!(link.is(state::PRESSABLE) && link.area[2] > 0.0 && link.area[3] > 0.0);
        // What is done in it is told, too.
        p.send(Command::Touch(field.id, Touch::Focus));
        assert_eq!(p.tree().focus, Some(field.id));
        p.typed("x");
        assert!(named(&p.tree(), "Name").value.contains('x'));
    });
}

#[test]
fn controls_have_names_values_and_states() {
    let html = "<label for=a>First name</label><input id=a value=Ada required><label>Agree <input type=checkbox checked></label>
        <input type=password value=secret aria-label=Key><span id=l1>Total</span> <span id=l2>price</span><input aria-labelledby='l1 l2' value=5 readonly>
        <select aria-label=Size><option>S<option selected>M</select><input type=range min=1 max=9 value=3 title=Loud><button disabled>Go</button>
        <textarea placeholder=Words aria-invalid=true></textarea><details><summary>More</summary>inside</details>";
    with(html, |p| {
        p.send(Command::Access(true));
        let tree = p.tree();
        let first = named(&tree, "First name");
        assert_eq!((first.role, first.value.as_str(), first.is(state::REQUIRED)), (Role::TextField, "Ada", true));
        assert!(named(&tree, "Agree").is(state::CHECKABLE | state::CHECKED));
        let key = named(&tree, "Key");
        assert_eq!((key.role, key.value.as_str()), (Role::PasswordField, ""));
        assert!(!format!("{tree:?}").contains("secret"));
        assert!(named(&tree, "Total price").is(state::READ_ONLY));
        assert_eq!(named(&tree, "Size").value, "M");
        assert_eq!(named(&tree, "Loud").range, Some([3.0, 1.0, 9.0]));
        assert!(named(&tree, "Go").is(state::DISABLED) && !named(&tree, "Go").is(state::PRESSABLE));
        assert!(named(&tree, "Words").is(state::INVALID));
        assert!(named(&tree, "More").is(state::EXPANDABLE) && !named(&tree, "More").is(state::EXPANDED));
        assert!(!lines(&tree).iter().any(|l| l.contains("inside")));
    });
}

#[test]
fn a_password_is_never_told() {
    let roles = ["textbox", "searchbox", "combobox", "spinbutton", "slider", "progressbar", "meter", "scrollbar", "button", "link", "img", "option", "heading"];
    let all: String = roles.iter().map(|r| format!("<input type=password role={r} value=7351 aria-label=as-{r}><input type=password role={r} value=7351>")).collect();
    let html = format!("{all}<label>Pin <input class=shown type=password value=7351></label><button>Go <input class=shown type=password value=7351></button>");
    with(&html, |p| {
        p.send(Command::Access(true));
        let hidden = |tree: &Tree| {
            assert!(!format!("{tree:?}").contains("7351"), "{:#?}", lines(tree));
            assert!(tree.nodes.iter().all(|n| n.range.is_none()));
        };
        let tree = p.tree();
        hidden(&tree);
        assert_eq!(named(&tree, "as-slider").role, Role::Slider);
        // Nor when the page shows it.
        for kind in ["text", "number", "submit"] {
            p.eval(&format!("document.querySelectorAll('input').forEach(i => i.type = '{kind}'); document.body.append('{kind}'); 1"));
            let tree = p.tree();
            hidden(&tree);
            if kind == "text" {
                assert_eq!(named(&tree, "Pin").role, Role::PasswordField);
            }
        }
    });
}

#[test]
fn it_follows_the_page_and_acts_in_it() {
    let html = "<button id=b onclick='b.textContent=\"Done\"'>Do</button><input id=i aria-label=Field><p style='margin-top:3000px' id=far>far";
    with(html, |p| {
        p.send(Command::Access(true));
        let tree = p.tree();
        let (button, field) = (named(&tree, "Do"), named(&tree, "Field"));
        assert!(button.area[2] > 0.0 && button.area[3] > 0.0);
        p.send(Command::Touch(button.id, Touch::Press));
        assert_eq!(named(&p.tree(), "Done").id, button.id);
        p.send(Command::Touch(field.id, Touch::Focus));
        assert_eq!(p.tree().focus, Some(field.id));
        assert_eq!(p.eval("document.activeElement.id"), "i");
        // Of nothing, and of what is not there any more.
        p.send(Command::Touch(u32::MAX, Touch::Press));
        p.send(Command::Touch(0, Touch::Focus));
        p.send(Command::Touch(field.id, Touch::Show));
        p.send(Command::Access(false));
        p.updates.clear();
        p.eval("b.textContent = 'Again'");
        std::thread::sleep(Duration::from_millis(300));
        p.settle();
        assert!(!p.updates.iter().any(|u| matches!(u, Update::Access(_))));
    });
}

#[test]
fn a_modal_dialog_is_all_there_is() {
    with("<main><p>behind</p><dialog id=d aria-label=Ask><button>Yes</button></dialog></main>", |p| {
        p.eval("d.showModal(); 1");
        p.send(Command::Access(true));
        let tree = p.tree();
        assert_eq!(lines(&tree), ["Page The page", "-Dialog Ask", "--Button Yes"]);
        assert!(named(&tree, "Ask").is(state::MODAL));
    });
}

#[test]
fn a_hostile_page_is_cut_off() {
    let deep = "<div role=group>".repeat(400);
    let html = format!("{deep}</div><script>for (let i = 0; i < 9000; i++) document.body.insertAdjacentHTML('beforeend', '<p>x' + 'y'.repeat(200))</script>");
    with(&html, |p| {
        p.send(Command::Access(true));
        let tree = p.tree();
        assert!(tree.cut && tree.nodes.len() <= lean_ipc::access::MAX_NODES);
        let most = lines(&tree).iter().map(|l| l.chars().take_while(|c| *c == '-').count()).max();
        assert!(most < Some(lean_ipc::access::MAX_LEVELS));
    });
}

#[test]
fn the_words_of_a_field_are_told_once_the_user_has_typed() {
    with("<textarea id=t style='display:block;width:400px;height:100px'>old txet</textarea>", |p| {
        p.send(Command::Spell(true));
        p.click((10.0, 10.0));
        std::thread::sleep(Duration::from_millis(450));
        p.settle();
        assert!(!p.updates.iter().any(|u| matches!(u, Update::Words(Some(_)))), "nobody has typed");
        p.typed("a ");
        let words = p.words();
        assert!(words.text.contains("txet") || words.text.contains("a "));
        assert!(words.words.len() >= 2 && words.words.iter().all(|w| !w.areas.is_empty()));
        let first = &words.words[0].areas[0];
        assert!(first[0] >= 0.0 && first[2] > 1.0 && first[3] > 5.0);
        // The next letter takes them back.
        p.typed("b");
        assert!(p.updates.iter().any(|u| *u == Update::Words(None)));
    });
}

#[test]
fn some_fields_are_left_alone() {
    let style = "style='display:block;width:300px;height:30px'";
    for field in [
        format!("<input type=password {style}>"), format!("<input type=email {style}>"), format!("<input type=url {style}>"),
        format!("<textarea spellcheck=false {style}></textarea>"),
    ] {
        with(&field, |p| {
            p.send(Command::Spell(true));
            p.click((10.0, 10.0));
            p.typed("wrod ");
            std::thread::sleep(Duration::from_millis(450));
            p.settle();
            assert!(!p.updates.iter().any(|u| matches!(u, Update::Words(_))), "{field}");
        });
    }
}

#[test]
fn a_password_that_the_page_shows_is_not_checked() {
    with("<input id=i type=password style='display:block;width:300px;height:30px'>", |p| {
        p.send(Command::Spell(true));
        p.click((10.0, 10.0));
        p.typed("wrod ");
        p.eval("i.type = 'text'; i.blur(); i.focus(); i.setSelectionRange(5, 5); 1");
        p.typed("wrod ");
        assert!(p.eval("i.value").contains("wrod wrod"));
        std::thread::sleep(Duration::from_millis(450));
        p.settle();
        assert!(!p.updates.iter().any(|u| matches!(u, Update::Words(_))));
    });
}

#[test]
fn of_a_long_text_only_what_is_around_the_caret_is_told() {
    with("<textarea id=t style='display:block;width:400px;height:100px'></textarea>", |p| {
        p.send(Command::Spell(true));
        p.eval("t.value = 'before '.repeat(9000) + 'here' + ' after'.repeat(9000); 1");
        p.click((10.0, 10.0));
        p.eval("t.setSelectionRange(63004, 63004); 1");
        p.typed("x");
        let words = p.words();
        assert!(words.text.len() <= lean_ipc::access::MAX_CHECKED);
        assert!(words.text.contains(" herex after"));
        assert!(words.text.trim().starts_with("before ") && words.text.trim().ends_with(" after"));
        for w in &words.words {
            let word = &words.text[w.from as usize..w.to as usize];
            assert!(["before", "herex", "after"].contains(&word), "{word}");
        }
    });
}

/// Below the word itself, also after spaces.
#[test]
fn a_word_is_where_it_is_seen() {
    let page = "<style>*{font:20px Helvetica;margin:0;border:0;padding:0}</style><textarea id=t style='display:block;width:400px;height:100px'></textarea><span id=m style='white-space:pre'></span>";
    with(page, |p| {
        p.send(Command::Spell(true));
        p.click((10.0, 10.0));
        p.typed("a b c wrod");
        let words = p.words();
        let area = words.words.last().unwrap().areas[0];
        let wide = |p: &mut Page, text: &str| p.eval(&format!("m.textContent = '{text}'; m.getBoundingClientRect().width")).parse::<f32>().unwrap();
        let (from, long) = (wide(p, "a b c "), wide(p, "wrod"));
        assert!((area[0] - from).abs() < 1.0 && (area[2] - long).abs() < 1.0, "{area:?}, want {from} {long}");
    });
}

/// Also in a field that is scrolled, where words that are not seen have no mark.
#[test]
fn a_word_is_where_it_is_seen_in_a_long_text() {
    let page = "<style>*{font:20px Helvetica;margin:0;border:0;padding:0}</style><input id=i style='display:block;width:100px;height:30px'><span id=m></span>";
    with(page, |p| {
        p.send(Command::Spell(true));
        p.click((10.0, 10.0));
        p.typed("first and second and then wrod");
        let words = p.words();
        let long = p.eval("m.textContent = 'wrod'; m.getBoundingClientRect().width").parse::<f32>().unwrap();
        let area = words.words.last().unwrap().areas[0];
        assert!((area[0] + area[2] - 100.0).abs() < 1.5 && (area[2] - long).abs() < 1.5, "{area:?}, want {long}");
        assert!(words.words.len() < 6 && words.words.iter().all(|w| w.areas[0][0] >= 0.0), "{words:?}");
    });
}

#[test]
fn another_word_goes_where_the_caret_is() {
    with("<input id=i value='a wrod b' style='display:block;width:300px;height:30px'>", |p| {
        p.click((10.0, 10.0));
        p.eval("i.setSelectionRange(4, 4); i.oninput = e => i.title = e.inputType; 1");
        p.send(Command::Respell("word".into()));
        assert_eq!(p.eval("i.value + '|' + i.title"), "a word b|insertReplacementText");
    });
}

/// Also the texts, which have no boxes of their own, and where something is scrolled.
#[test]
fn everything_that_is_read_is_somewhere() {
    let page = "<style>*{margin:0;font:16px/20px Helvetica}</style><h1>Head</h1><p>one <b>two</b> three</p>
        <div id=s style='height:40px;overflow:auto'><p>in</p><p style='height:200px'>below</p></div>";
    with(page, |p| {
        p.eval("s.scrollTop = 20; 1");
        p.send(Command::Access(true));
        let tree = p.tree();
        let of = |text: &str| tree.nodes.iter().find(|n| n.role == Role::Text && n.name.trim() == text).unwrap().area;
        for text in ["Head", "one", "two", "three", "in", "below"] {
            let [x, _, w, h] = of(text);
            assert!(x >= 0.0 && w > 5.0 && h > 5.0, "{text}: {:?}", of(text));
        }
        assert!(of("two")[0] >= of("one")[0] + of("one")[2] - 6.0);
        assert_eq!((of("in")[1], of("below")[1]), (20.0, 40.0));
    });
}

#[test]
fn a_field_can_be_filled_by_who_reads() {
    let page = "<input id=i value=old maxlength=6 aria-label=Name><textarea id=t aria-label=Text></textarea><input id=r value=no readonly aria-label=Fixed>
        <input id=p type=password aria-label=Secret><div id=e contenteditable role=textbox aria-label=Free>some <b>text</b></div><script>
        window.log = []; for (const n of ['beforeinput', 'input', 'change']) document.addEventListener(n, e => log.push(n + ':' + e.target.id + ':' + e.isTrusted), true)</script>";
    with(page, |p| {
        let enter = |p: &mut Page, id: u32, text: &str| p.send(Command::Enter(id, text.into()));
        enter(p, 5, "nobody has asked");
        p.send(Command::Access(true));
        let tree = p.tree();
        let id = |name: &str| named(&tree, name).id;
        assert!(named(&tree, "Name").is(state::WRITABLE) && named(&tree, "Free").is(state::WRITABLE) && !named(&tree, "Fixed").is(state::WRITABLE));
        enter(p, id("Name"), "longer than it may be");
        assert_eq!(p.eval("i.value + '|' + log"), "longer|beforeinput:i:true,input:i:true");
        enter(p, id("Text"), "two\nlines");
        assert_eq!(p.eval("t.value + '|' + log[2] + '|' + document.activeElement.id"), "two\nlines|change:i:true|t");
        enter(p, id("Fixed"), "yes");
        assert_eq!(p.eval("r.value"), "no");
        enter(p, id("Secret"), "word");
        assert_eq!(p.eval("p.value"), "word");
        enter(p, id("Free"), "new");
        assert_eq!(p.eval("e.textContent"), "new");
        for wrong in [0, 1, 7777, u32::MAX] {
            enter(p, wrong, "x");
        }
        // The page may refuse it.
        p.eval("i.addEventListener('beforeinput', e => e.preventDefault()); 1");
        enter(p, id("Name"), "x");
        assert_eq!(p.eval("i.value"), "longer");
    });
}

#[test]
fn viewport_scrollbar_prefers_body_and_falls_back_to_root() {
    still(
        "<style>html::-webkit-scrollbar{width:0}body::-webkit-scrollbar{height:0}</style><body>x",
        |p| {
            let bars = p.s.viewport_bars();
            assert!(bars.hide_horizontal && !bars.hide_vertical);
        },
    );
    still(
        "<style>html::-webkit-scrollbar{display:none}</style><body>x",
        |p| {
            let bars = p.s.viewport_bars();
            assert!(bars.hide_horizontal && bars.hide_vertical);
        },
    );
}

#[test]
fn pointer_follows_a_custom_thumb() {
    with(
        "<style>*{margin:0}input{appearance:none;width:200px;height:20px;display:block}
        ::-webkit-slider-thumb{width:40px;background:red}</style><input id=s type=range value=50>",
        |p| {
            for (kind, x, value) in [
                (MouseKind::Down(0), 116.0, "50"),
                (MouseKind::Move, 132.0, "60"),
                (MouseKind::Up(0), 132.0, "60"),
                (MouseKind::Down(0), 20.0, "0"),
                (MouseKind::Move, 60.0, "25"),
                (MouseKind::Move, 180.0, "100"),
            ] {
                p.send(Command::Mouse {
                    kind,
                    point: (x, 10.0),
                    mods: Mods::default(),
                });
                assert_eq!(p.eval("s.value"), value);
            }
        },
    );
}

#[test]
fn a_slider_moves_with_the_pointer_the_keys_and_who_reads() {
    let page = "<style>*{margin:0}</style><input id=s type=range min=0 max=10 aria-label=Loud style='display:block;width:216px;height:20px'>
        <input id=n type=number step=0.1 value=0.2 style='display:block;width:216px;height:20px'><input id=d type=range disabled style='display:block;width:216px;height:20px'>
        <script>window.log = []; for (const n of ['input', 'change']) document.addEventListener(n, e => log.push(n + e.target.value))</script>";
    with(page, |p| {
        let mouse = |p: &mut Page, kind, x: f32, y: f32| p.send(Command::Mouse { kind, point: (x, y), mods: Mods::default() });
        let key = |p: &mut Page, key: Key| p.send(Command::Key { key, mods: Mods::default(), down: true, paste: None });
        mouse(p, MouseKind::Move, 48.0, 10.0);
        mouse(p, MouseKind::Down(0), 48.0, 10.0);
        assert_eq!(p.eval("s.value + '|' + log"), "2|input2");
        mouse(p, MouseKind::Move, 149.0, 10.0);
        // Also far beside it.
        mouse(p, MouseKind::Move, 900.0, 300.0);
        mouse(p, MouseKind::Up(0), 900.0, 300.0);
        assert_eq!(p.eval("log.join()"), "input2,input7,input10,change10");
        mouse(p, MouseKind::Move, 48.0, 10.0);
        assert_eq!(p.eval("s.value"), "10");
        for (k, value) in [(Key::Left, "9"), (Key::Up, "10"), (Key::Up, "10"), (Key::Home, "0"), (Key::PageUp, "1"), (Key::End, "10")] {
            key(p, k.clone());
            assert_eq!(p.eval("s.value"), value, "{k:?}");
        }
        p.send(Command::Access(true));
        let slider = named(&p.tree(), "Loud");
        assert!(slider.is(state::WRITABLE) && slider.is(state::ADJUSTABLE));
        p.send(Command::Touch(slider.id, Touch::Less));
        assert_eq!(p.eval("s.value"), "9");
        p.send(Command::Enter(slider.id, "3.4".into()));
        assert_eq!(p.eval("s.value"), "3");
        p.send(Command::Enter(slider.id, "NaN".into()));
        assert_eq!(p.eval("s.value"), "3");
        p.click((100.0, 50.0));
        assert_eq!(p.eval("d.value"), "50");
        p.eval("n.focus(); log.length = 0; 1");
        key(p, Key::Up);
        assert_eq!(p.eval("n.value + '|' + log"), "0.3|input0.3,change0.3");
        key(p, Key::Down);
        key(p, Key::Down);
        assert_eq!(p.eval("n.value"), "0.1");
    });
}

#[test]
fn offscreen_field_lines_keep_individual_character_widths() {
    with(
        "<textarea rows=1 aria-label=Lines>first\nsecond\n1234</textarea>",
        |p| {
            p.send(Command::Access(true));
            let metrics = named(&p.tree(), "Lines").metrics;
            assert_eq!(metrics.len(), 17);
            assert!(metrics[13..].iter().all(|m| m[1] > m[0]));
        },
    );
}

#[test]
fn selection_and_services_use_the_same_field() {
    with("<textarea id=t aria-label=Brief>Öl 🌍 hello\nWelt</textarea><input id=k type=password value=secret>", |p| {
        p.send(Command::Access(true));
        let id = named(&p.tree(), "Brief").id;
        p.send(Command::Touch(id, Touch::Select(10, 5)));
        let tree = p.tree();
        assert_eq!(named(&tree, "Brief").selection, Some([10, 5]));
        let metrics = named(&tree, "Brief").metrics;
        assert_eq!(metrics.len(), "Öl 🌍 hello\nWelt".chars().count());
        assert!(metrics[0][1] > metrics[0][0]);
        assert!(metrics.last().unwrap()[2] > metrics[0][2]);
        assert_eq!(p.eval("t.selectionStart + ',' + t.selectionEnd"), "6,11");
        let old = p.s.overlay().service.unwrap();
        assert_eq!(old.text, "hello");
        p.send(Command::Service(old.clone(), "Hallo".into()));
        assert_eq!(p.eval("t.value"), "Öl 🌍 Hallo\nWelt");
        p.send(Command::Service(old, "again".into()));
        assert_eq!(p.eval("t.value"), "Öl 🌍 Hallo\nWelt");
        p.eval("k.focus(); k.setSelectionRange(0,6); 1");
        assert!(p.s.overlay().service.is_none());
        p.eval("k.type='text'; k.focus(); k.setSelectionRange(0,6); 1");
        assert!(p.s.overlay().service.is_none());
    });
}

#[test]
fn service_rechecks_contenteditable_after_beforeinput() {
    with("<div contenteditable id=e>abcd</div>", |p| {
        p.eval("e.focus(); var t=e.firstChild; getSelection().setBaseAndExtent(t,0,t,2); 1");
        let old = p.s.overlay().service.unwrap();
        assert_eq!(old.text, "ab");
        p.eval("e.addEventListener('beforeinput',()=>getSelection().setBaseAndExtent(t,2,t,4),{once:true}); 1");
        p.send(Command::Service(old.clone(), "XX".into()));
        assert_eq!(p.eval("e.textContent"), "abcd");
        p.eval("getSelection().setBaseAndExtent(t,0,t,2);
            e.addEventListener('beforeinput',()=>{t.data='wxyz'; getSelection().setBaseAndExtent(t,0,t,2)}, {once:true}); 1");
        p.send(Command::Service(old, "XX".into()));
        assert_eq!(p.eval("e.textContent"), "wxyz");
        let current = p.s.overlay().service.unwrap();
        p.send(Command::Service(current, "XX".into()));
        assert_eq!(p.eval("e.textContent"), "XXyz");
    });
}

#[test]
fn service_cache_tracks_selection_and_same_length_edits() {
    with("<div contenteditable id=e>abcd</div>", |p| {
        p.eval("e.focus(); var t=e.firstChild; getSelection().setBaseAndExtent(t,0,t,2); 1");
        for _ in 0..2 {
            assert_eq!(p.s.overlay().service.unwrap().text, "ab");
        }
        p.eval("t.data='wxyz'; getSelection().setBaseAndExtent(t,0,t,2); 1");
        assert_eq!(p.s.overlay().service.unwrap().text, "wx");
        p.eval("getSelection().setBaseAndExtent(t,2,t,4); 1");
        assert_eq!(p.s.overlay().service.unwrap().text, "yz");
    });
}

#[test]
fn labels_offer_read_only_service_text() {
    with("<p>  Hallo   Welt </p>", |p| {
        p.send(Command::Access(true));
        let tree = p.tree();
        let label = tree.nodes.iter().find(|n| n.role == Role::Text && n.name == "Hallo Welt").unwrap();
        assert_eq!(label.metrics.len(), 10);
        assert!(label.metrics[0][1] > label.metrics[0][0]);
        p.send(Command::Touch(label.id, Touch::Select(6, 10)));
        let selection = p.s.overlay().service.unwrap();
        assert_eq!(selection.text, "Welt");
        assert!(selection.field.is_none());
        p.send(Command::Service(selection, "World".into()));
        assert_eq!(p.s.overlay().service.unwrap().text, "Welt");
    });
}

#[test]
fn zero_rowspan_ends_at_the_row_group() {
    with("<table border=1><tbody><tr><td rowspan=0>A<td>B<tr><td>C<tbody><tr><td>D</table>", |p| {
        p.send(Command::Access(true));
        let tree = p.tree();
        let cells: Vec<_> = tree.nodes.iter().filter(|n| n.role == Role::Cell).map(|n| n.grid).collect();
        assert_eq!(cells, [[1,1,2,1], [1,2,1,1], [2,2,1,1], [3,1,1,1]]);
    });
}

#[test]
fn tables_landmarks_headings_and_live_states() {
    with("<main><h3>Preise</h3><table><tr><th rowspan=2>Land<th aria-sort=ascending>Price<tr><td>12</table>
          <div role=treegrid aria-rowcount=50><div role=row aria-rowindex=20><div role=gridcell aria-colindex=4 aria-selected=true>13</div></div></div>
          <div role=status aria-busy=true>Bitte warten</div><div role=marquee>News</div>
          <button aria-current=page aria-haspopup=dialog aria-invalid=spelling>Mehr</button></main>", |p| {
        p.send(Command::Access(true));
        let tree = p.tree();
        let role = |role| tree.nodes.iter().find(|n| n.role == role).unwrap();
        assert_eq!(role(Role::Heading).level, 3);
        assert_eq!(tree.nodes[role(Role::Heading).parent as usize].role, Role::Main);
        assert_eq!(role(Role::Table).grid, [2, 2, 0, 0]);
        assert_eq!(role(Role::Cell).grid, [2, 2, 1, 1]);
        assert_eq!(named(&tree, "Price").tokens[3], 1);
        assert_eq!(role(Role::TreeGrid).grid, [50, 4, 0, 0]);
        assert_eq!(role(Role::GridCell).grid, [20, 4, 1, 1]);
        assert!(role(Role::GridCell).is(state::SELECTED));
        assert!(role(Role::Status).is(state::ATOMIC | state::BUSY));
        assert_eq!(role(Role::Marquee).live, Live::Off);
        assert_eq!(named(&tree, "Mehr").tokens, [1, 4, 2, 0, 0, 0]);
    });
}

#[test]
fn aria_ownership_preserves_a_tree_and_set_positions() {
    with(
        "<div role=option aria-posinset=3 aria-setsize=8 id=out>Wien</div>
          <div role=listbox aria-label=Orte aria-activedescendant=out aria-owns='out out missing'><div role=option>Berlin</div></div>",
        |p| {
            p.send(Command::Access(true));
            let tree = p.tree();
            let item = named(&tree, "Wien");
            let list = &tree.nodes[item.parent as usize];
            assert_eq!(list.related[0], item.id);
            assert_eq!((list.role, list.set[1], item.set[0]), (Role::ListBox, 8, 3));
            assert_eq!(tree.nodes.iter().filter(|n| n.role == Role::Option).count(), 2);
        },
    );
    with("<div role=group id=a aria-label=A aria-owns=b></div><div role=group id=b aria-label=B aria-owns=a></div>", |p| {
        p.send(Command::Access(true));
        let tree = p.tree();
        assert_eq!((named(&tree, "A").parent, named(&tree, "B").parent), (0, 0));
    });
}

#[test]
fn concrete_aria_roles_survive_tree_construction() {
    // Abstract tokens come first to exercise fallback. Presentation and
    // none deliberately leave only their children in the tree.
    let roles = "alert alertdialog application article banner blockquote button caption cell checkbox code columnheader combobox comment
        complementary contentinfo definition deletion dialog directory document emphasis feed figure form generic grid gridcell group heading
        img insertion link list listbox listitem log main mark marquee math menu menubar menuitem menuitemcheckbox menuitemradio meter
        navigation note option paragraph progressbar radio radiogroup region row rowgroup rowheader scrollbar search searchbox separator
        slider spinbutton status strong subscript suggestion superscript switch tab table tablist tabpanel term textbox time timer toolbar
        tooltip tree treegrid treeitem";
    let mut html = String::new();
    for token in roles.split_whitespace() {
        html.push_str(&format!("<div role='widget {token}' aria-label='{token}'>Text</div>"));
    }
    html.push_str("<div role=none>plain</div><div role=presentation>einfach</div>");
    with(&html, |p| {
        p.send(Command::Access(true));
        let tree = p.tree();
        for token in roles.split_whitespace() {
            let expected = match token {
                "directory" => "list",
                "generic" => "group",
                "img" => "image",
                "progressbar" => "progress",
                "searchbox" => "searchfield",
                "textbox" => "textfield",
                "blockquote" => "quote",
                _ => token,
            };
            assert_eq!(format!("{:?}", named(&tree, token).role).to_ascii_lowercase(), expected, "{token}");
        }
        for word in ["plain", "einfach"] {
            assert!(tree.nodes.iter().any(|n| n.name == word && n.role == Role::Text && n.parent == 0));
        }
    });
}

#[test]
fn option_label_updates_the_painted_and_accessible_selection() {
    fn glyphs(p: &mut Page) -> Vec<u16> {
        p.s.paint(|layout, fonts, _| {
            let list = layout.display_list(fonts, lean_paint::Rect::new(0.0, 0.0, 600.0, 400.0));
            list.text_runs().iter().flat_map(|run| list.glyphs(run)).map(|g| g.id).collect()
        }).unwrap()
    }

    let mut renamed = Vec::new();
    with("<select><option>Express</select>", |p| renamed = glyphs(p));
    with("<select id=s aria-label=Ticket><option>Bus<optgroup label=Rail><option id=o selected value=r>Train</optgroup></select>", |p| {
        p.send(Command::Access(true));
        assert_eq!(named(&p.tree(), "Ticket").value, "Train");
        let original = glyphs(p);
        assert!(!original.is_empty() && !renamed.is_empty() && original != renamed);
        for (change, label, expected) in [
            ("o.label = 'Express'", "Express", &renamed),
            ("o.label = ''", "Train", &original),
            ("o.setAttribute('label', 'Express')", "Express", &renamed),
            ("o.removeAttribute('label')", "Train", &original),
        ] {
            assert_eq!(p.eval(&format!("{change}; [s.selectedIndex, s.value, o.selected].join()")), "1,r,true");
            assert_eq!(named(&p.tree(), "Ticket").value, label, "{change}");
            assert_eq!(&glyphs(p), expected, "{change}");
        }
    });
}
