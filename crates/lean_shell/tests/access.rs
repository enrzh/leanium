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
            "---Text News", "---Text today", "--Text plain", "--Button Bold", "--Paragraph", "---Text par", "--Alert", "---Text now",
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
