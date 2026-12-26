//! What a page tells of logins, and how one is filled in. All passwords are made up.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_ipc::secret::Secret;
use lean_net::Client;
use lean_shell::session::{Arrived, Cancel, Command, Key, LoginField, Mods, MouseKind, Navigation, NewPassword, PageSession, SessionOptions, Update};

struct Page<'a> {
    s: PageSession<'a>,
    now: Instant,
    updates: Vec<Update>,
}

fn with(html: &str, f: impl FnOnce(&mut Page)) {
    let client = Arc::new(Client::new(Default::default()));
    let html = format!("<!doctype html><style>*{{margin:0;border:0;padding:0}}input,button{{display:block;width:300px;height:20px}}</style>{html}");
    let coded: String = html.bytes().map(|b| format!("%{b:02x}")).collect();
    let url = format!("data:text/html;charset=utf-8,{coded}");
    let mut arrived = Arrived::fetch(&client, &Navigation::to(url), SessionOptions::default()).unwrap();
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

    /// Clicks the line with this number.
    fn click(&mut self, line: u8) {
        self.now += Duration::from_secs(1);
        let point = (10.0, f32::from(line) * 20.0 + 10.0);
        for kind in [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)] {
            self.send(Command::Mouse { kind, point, mods: Mods::default() });
        }
    }

    fn key(&mut self, key: Key) {
        self.send(Command::Key { key: key.clone(), mods: Mods::default(), down: true, paste: None });
        self.send(Command::Key { key, mods: Mods::default(), down: false, paste: None });
    }

    fn typed(&mut self, line: u8, text: &str) {
        self.click(line);
        text.chars().for_each(|c| self.key(Key::Text(c.to_string())));
    }

    fn eval(&mut self, js: &str) -> String {
        self.send(Command::Eval(js.into()));
        self.updates.iter().rev().find_map(|u| if let Update::Evaluated(v) = u { v.clone().ok() } else { None }).unwrap()
    }

    /// The logins that it has told of since the last time.
    fn logins(&mut self) -> Vec<(String, String)> {
        let all = std::mem::take(&mut self.updates);
        all.into_iter().filter_map(|u| if let Update::Login(l) = u { Some((l.name, l.password.expose().to_owned())) } else { None }).collect()
    }

    /// The field that it has told of last.
    fn new_field(&self) -> Option<NewPassword> {
        self.updates.iter().rev().find_map(|u| if let Update::NewPassword(n) = u { Some(n.as_deref().cloned()) } else { None }).flatten()
    }

    fn field(&self) -> Option<LoginField> {
        self.updates.iter().rev().find_map(|u| if let Update::LoginField(f) = u { Some(f.clone()) } else { None }).flatten()
    }
}

fn pair(name: &str, password: &str) -> Vec<(String, String)> {
    vec![(name.into(), password.into())]
}

const FORM: &str = "<form action='https://a.test/in'><input name=u id=u><input name=p id=p type=password><button>go</button></form>";

#[test]
fn a_form_that_is_sent_tells_what_was_in_it() {
    with(FORM, |p| {
        p.typed(0, "me");
        p.typed(1, "made up");
        assert!(p.logins().is_empty());
        p.click(2);
        assert_eq!(p.logins(), pair("me", "made up"));
    });
}

#[test]
fn a_form_to_change_it_tells_the_new_one() {
    let html = "<form action='https://a.test/in'><input name=u><input type=password><input type=password autocomplete=new-password>
        <input type=password autocomplete=new-password><button>go</button></form>";
    with(html, |p| {
        p.typed(0, "me");
        p.typed(1, "old");
        p.typed(2, "new");
        p.typed(3, "new");
        p.click(4);
        assert_eq!(p.logins(), pair("me", "new"));
    });
}

#[test]
fn among_several_passwords_the_new_one_counts_if_it_is_repeated() {
    const NEW: &str = "autocomplete=new-password";
    const OLD: &str = "autocomplete=current-password";
    // What each field says, what is typed into it, and what comes of it.
    let cases: [(&[(&str, &str)], Option<&str>); 17] = [
        (&[("", "one"), ("", "one")], Some("one")),
        (&[("", "one"), ("", "oen")], None),
        (&[("", "one"), ("", "")], Some("one")),
        (&[("", "old"), ("", "one"), ("", "one")], Some("one")),
        (&[("", "old"), ("", "one"), ("", "oen")], None),
        (&[("", "old"), ("", "one"), ("", "")], None),
        (&[("", "a"), ("", "b"), ("", "c"), ("", "c")], None),
        (&[(OLD, "old"), (NEW, "one"), (NEW, "one")], Some("one")),
        (&[(OLD, "old"), (NEW, "one"), (NEW, "oen")], None),
        (&[(OLD, "old"), (NEW, "one"), (NEW, "")], None),
        (&[(OLD, "old"), (NEW, ""), (NEW, "")], Some("old")),
        (&[(OLD, "old"), (NEW, "one")], Some("one")),
        (&[(NEW, "one"), (NEW, "one"), (OLD, "old")], Some("one")),
        (&[(NEW, "old"), (NEW, "one"), (NEW, "one")], Some("one")),
        (&[("", "old"), ("", "one"), (NEW, "oen")], None),
        // What is disabled is not sent.
        (&[("", "one"), ("disabled value=other", "")], Some("one")),
        (&[("", "old"), ("", "one"), ("", "one"), ("disabled value=other", "")], Some("one")),
    ];
    for (fields, sent) in cases {
        let html: String = fields.iter().map(|f| format!("<input type=password {}>", f.0)).collect();
        with(&format!("<form action='https://a.test/in'><input name=u>{html}<button>go</button></form>"), |p| {
            p.typed(0, "me");
            for (line, (_, text)) in (1u8..).zip(fields) {
                if !text.is_empty() {
                    p.typed(line, text);
                }
            }
            p.click(1 + fields.len() as u8);
            assert_eq!(p.logins(), sent.map_or(Vec::new(), |s| pair("me", s)), "{fields:?}");
        });
    }
}

#[test]
fn a_script_that_sends_it_takes_the_field_away() {
    let html = format!("{FORM}<script>document.forms[0].onsubmit = (e) => {{ e.preventDefault(); const f = e.target; p.value = ''; setTimeout(() => f.remove(), 0); }}</script>");
    with(&html, |p| {
        p.typed(0, "me");
        p.typed(1, "made up");
        p.key(Key::Enter);
        std::thread::sleep(Duration::from_millis(20));
        p.settle();
        assert_eq!(p.logins(), pair("me", "made up"));
    });
    // A field that goes away without that was not sent, and one that stays neither.
    with(&format!("{FORM}<script>0</script>"), |p| {
        p.typed(1, "made up");
        p.eval("document.forms[0].remove()");
        assert!(p.logins().is_empty());
    });
    with(&format!("{FORM}<script>document.forms[0].onsubmit = (e) => e.preventDefault()</script>"), |p| {
        p.typed(1, "made up");
        p.click(2);
        assert!(p.logins().is_empty());
    });
}

#[test]
fn a_form_that_goes_away_was_sent_only_by_the_button_for_it() {
    // What follows the password in the form, the line of what is clicked, and whether that
    // is a login. All of them have the form go away.
    let cases = [
        ("<button>go</button>", 2, true),
        ("<button>Rein</button>", 2, true),
        ("<input type=submit value=ok>", 2, true),
        ("<button type=button>Log in</button>", 2, true),
        ("<button type=button>Rein</button>", 2, true),
        ("<button role=button type=button><span>Einloggen</span></button>", 2, true),
        ("<button type=button>Cancel</button><button>Rein</button>", 3, true),
        ("<button type=button>Cancel</button><button>Rein</button>", 2, false),
        ("<button>Abbrechen</button><button>Rein</button>", 2, false),
        ("<button type=button>Other</button><button>Rein</button>", 2, false),
        ("<button type=button>Other</button><button type=button>Sign in</button>", 2, false),
        ("<button type=button aria-label=Close></button><button>Rein</button>", 2, false),
        ("<button type=button>\u{d7}</button><button>Rein</button>", 2, false),
        ("<button type=button>Show password</button><button>Rein</button>", 2, false),
        ("<button type=button class=pw-eye></button><button>Rein</button>", 2, false),
        ("<button type=button aria-pressed=false>Rein</button>", 2, false),
        ("<button type=reset>Rein</button>", 2, false),
        ("<input type=reset value=Rein>", 2, false),
        ("<button disabled>Rein</button>", 2, false),
        ("</form><button>Log in</button>", 2, true),
        ("</form><button>Menu</button>", 2, false),
        ("</form><form><button>Log in</button></form>", 2, false),
    ];
    let script = "<script>addEventListener('submit', (e) => e.preventDefault()); addEventListener('click', (e) => {
        if (e.target.closest('button, [type=submit], [type=reset]')) setTimeout(() => document.querySelector('.all').remove(), 0); })</script>";
    for formless in [false, true] {
        for (rest, line, sends) in cases {
            if formless && rest.contains("form>") {
                continue;
            }
            let tag = if formless { "div" } else { "form" };
            with(&format!("<div class=all><{tag}><input><input type=password>{rest}</{tag}></div>{script}"), |p| {
                p.typed(0, "me");
                p.typed(1, "made up");
                p.click(line);
                std::thread::sleep(Duration::from_millis(20));
                p.settle();
                let told = if sends { pair("me", "made up") } else { Vec::new() };
                assert_eq!(p.logins(), told, "{formless}: {rest}");
            });
        }
    }
}

#[test]
fn a_login_that_was_refused_and_given_up_is_none() {
    let html = format!("{FORM}<script>document.forms[0].onsubmit = (e) => e.preventDefault();
        document.forms[0].insertAdjacentHTML('beforeend', '<button type=button onclick=\"this.form.remove()\">Cancel</button>')</script>");
    with(&html, |p| {
        p.typed(0, "me");
        p.typed(1, "made up");
        p.key(Key::Enter);
        p.click(3);
        assert!(p.logins().is_empty());
    });
    // A form that is really sent by such a button is not a login either.
    // Enter presses the same one, but there the user means the form.
    for by_key in [false, true] {
        with("<form action='https://a.test/in'><input><input type=password><button>Cancel</button><button>go</button></form>", |p| {
            p.typed(0, "me");
            p.typed(1, "made up");
            match by_key {
                true => p.key(Key::Enter),
                false => p.click(2),
            }
            assert_eq!(p.logins(), if by_key { pair("me", "made up") } else { Vec::new() });
        });
    }
}

#[test]
fn a_field_says_who_has_led_the_user_there() {
    let html = format!("{FORM}<label for=u>name</label><script>addEventListener('keydown', (e) => {{ if (e.key === 'x') p.focus() }})</script>");
    with(&html, |p| {
        let led = |p: &Page| p.field().map(|f| f.led);
        p.eval("p.focus()");
        assert_eq!(led(p), Some(false));
        // The same field, but now he has clicked at it himself.
        p.click(1);
        assert_eq!(led(p), Some(true));
        p.eval("u.focus()");
        assert_eq!(led(p), Some(false));
        p.key(Key::Tab);
        assert_eq!(led(p), Some(true));
        p.click(0);
        p.key(Key::Text("x".into()));
        assert_eq!(led(p), Some(false));
        p.eval("document.querySelector('label').click()");
        assert_eq!(led(p), Some(false));
        p.click(3);
        assert_eq!(led(p), Some(true));
    });
}

#[test]
fn a_login_goes_into_its_field_once() {
    let html = format!("{FORM}<script>const log = []; for (const t of ['input', 'change']) addEventListener(t, (e) => log.push(t + ' ' + e.target.id));</script>");
    with(&html, |p| {
        p.click(0);
        let field = p.field().expect("a field");
        assert_eq!((field.rect.y, field.rect.height, field.origin.as_str()), (0.0, 20.0, "null"));
        let fill = |field, name: &str| Command::Fill { field, name: name.into(), password: Secret::new("made up") };
        p.send(fill(field.number + 1, "you"));
        assert_eq!(p.eval("u.value + p.value + log"), "");
        p.send(fill(field.number, "me"));
        assert_eq!(p.eval("[u.value, p.value, log].join()"), "me,made up,input u,change u,input p,change p");
        p.send(fill(field.number, "you"));
        assert_eq!(p.eval("u.value"), "me");
        // It is not for a field that the user has left.
        p.click(1);
        let field = p.field().expect("a field");
        p.eval("p.blur()");
        assert_eq!(p.field(), None);
        p.send(fill(field.number, "you"));
        assert_eq!(p.eval("u.value"), "me");
    });
}

#[test]
fn not_every_field_is_for_a_login() {
    for html in [
        "<form><input><input type=password autocomplete=new-password></form>",
        "<form><input><input type=password autocomplete=cc-csc></form>",
        "<form><input><input type=password readonly></form>",
        "<form><input><input></form>",
        "<input><form><input type=password></form>",
    ] {
        with(html, |p| {
            p.click(0);
            assert_eq!(p.field(), None, "{html}");
        });
    }
}

#[test]
fn a_password_is_in_no_attribute() {
    let html = "<style>input[value*=made]{color:rgb(1,2,3)}input:placeholder-shown{color:rgb(4,5,6)}</style>
        <form action='https://a.test/in'><input name=u id=u value=nobody><input name=p id=p type=password placeholder=x><button>go</button></form>
        <script>const color = () => getComputedStyle(p).color; const seen = () => [p.outerHTML, u.outerHTML, p.getAttribute('value'),
            document.querySelector('[value*=made], [value=me]')].join().search(/made|\"me\"/);</script>";
    with(html, |p| {
        assert_eq!(p.eval("color()"), "rgb(4, 5, 6)");
        // Filled in, and typed.
        p.click(1);
        let number = p.field().expect("a field").number;
        p.send(Command::Fill { field: number, name: "me".into(), password: Secret::new("made up") });
        p.key(Key::Text("x".into()));
        assert!(p.eval("p.value").contains("made up"));
        assert_eq!(p.eval("[u.value, u.defaultValue, seen(), color() === 'rgb(1, 2, 3)', color() === 'rgb(4, 5, 6)'].join()"), "me,nobody,-1,false,false");
        assert_eq!(p.eval("const c = p.form.cloneNode(true).querySelector('[type=password]'); c.value === p.value && c.getAttribute('value') === null"), "true");
        // It is back after sleep, and a reset leads to the markup.
        p.s.command(Command::Freeze, p.now);
        p.send(Command::Visible(true));
        assert!(p.eval("p.value").contains("made up"));
        p.eval("p.form.reset()");
        assert_eq!(p.eval("[u.value, p.value, color()].join()"), "nobody,,rgb(4, 5, 6)");
        // What is sent is what is in it.
        p.typed(1, "made up 2");
        p.click(2);
        assert_eq!(p.logins().last(), Some(&("nobody".to_owned(), "made up 2".to_owned())));
    });
}

#[test]
fn a_new_password_is_offered_where_one_is_chosen() {
    let cases = [
        ("<form><input><input type=password autocomplete=new-password></form>", 1, Some(true)),
        ("<form><input><input type=password autocomplete=new-password></form>", 0, None),
        ("<form><input><input type=password><input type=password></form>", 1, Some(true)),
        ("<form><input type=password><input type=password><input type=password></form>", 0, None),
        ("<form><input type=password><input type=password><input type=password></form>", 2, Some(true)),
        ("<form><input type=password autocomplete=current-password><input type=password></form>", 1, Some(true)),
        ("<form><input><input type=password><button>Create account</button></form>", 1, Some(false)),
        ("<form action='https://a.test/signup'><input><input type=password><button>Go</button></form>", 1, Some(false)),
        ("<form><input><input type=password><button>Log in</button><button type=button>Register</button></form>", 1, None),
        ("<form><input><input type=password value=x autocomplete=new-password></form>", 1, None),
        ("<form><input><input type=password readonly autocomplete=new-password></form>", 1, None),
    ];
    for (html, line, sure) in cases {
        with(html, |p| {
            p.click(line);
            assert_eq!(p.new_field().map(|n| n.sure), sure, "{html}");
        });
    }
}

#[test]
fn a_new_password_goes_into_both_fields_and_is_sent() {
    let html = "<form action='https://a.test/in'><input id=u><input id=p type=password minlength=8 maxlength=30 pattern='.{8,}' passwordrules='required: digit'>
        <input id=q type=password maxlength=20><button>go</button></form>
        <script>const log = []; for (const t of ['input', 'change']) addEventListener(t, (e) => log.push(t + ' ' + e.target.id));</script>";
    with(html, |p| {
        p.typed(0, "me");
        p.eval("log.length = 0");
        p.click(1);
        let new = p.new_field().expect("a field");
        assert_eq!((new.rules.least, new.rules.most), (Some(8), Some(20)));
        assert_eq!((new.rules.pattern.as_str(), new.rules.rules.as_str()), (".{8,}", "required: digit"));
        // The page has heard of the name that was left, and of nothing else.
        assert_eq!(p.eval("p.value + q.value + log"), "change u");
        p.eval("log.length = 0");
        let fill = |field| Command::FillNew { field, password: Secret::new("made up 1") };
        p.send(fill(new.field.number + 1));
        assert_eq!(p.eval("p.value + q.value + log"), "");
        p.send(fill(new.field.number));
        assert_eq!(p.eval("[p.value, q.value, log].join()"), "made up 1,made up 1,input p,change p,input q,change q");
        assert_eq!(p.new_field(), None);
        p.eval("p.value = ''");
        p.send(fill(new.field.number));
        assert_eq!(p.eval("p.value"), "");
        p.eval("p.value = q.value");
        p.click(3);
        assert_eq!(p.logins(), pair("me", "made up 1"));
    });
}
