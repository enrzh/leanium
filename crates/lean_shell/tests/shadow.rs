//! Shadow trees that are declared in the markup or made by script: what is
//! fetched for them and under which rules.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_shell::session::{
    Arrived, Cancel, Command, Key, Mods, MouseKind, Navigation, PageSession, SessionOptions, Update,
};
use lean_shell::{LoadOptions, PageLoader};

/// Serves `page` at `/`, and says which paths were asked for.
fn serve(page: &str) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
    let (asked, page) = (Arc::new(Mutex::new(Vec::new())), page.to_owned());
    let log = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (log, page) = (log.clone(), page.clone());
            std::thread::spawn(move || {
                let (mut head, mut byte) = (Vec::new(), [0]);
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => return,
                    }
                }
                let path = String::from_utf8_lossy(&head).split_whitespace().nth(1).unwrap_or("").to_owned();
                let (kind, body) = match &*path {
                    "/" => ("text/html", &*page),
                    _ => ("text/css", "p{color:red}"),
                };
                log.lock().unwrap().push(path.clone());
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    (url, asked)
}

fn options() -> LoadOptions {
    let mut options = LoadOptions::default();
    options.scripts.enabled = true;
    options.scripts.budget = Duration::from_secs(20);
    options
}

/// Text of the title and the sheets that were asked for, once rendered and
/// once in a session.
fn both(page: &str) -> [(String, String); 2] {
    let sheets = |asked: Arc<Mutex<Vec<String>>>| {
        let mut all: Vec<_> = asked.lock().unwrap().iter().filter(|p| p.ends_with(".css")).cloned().collect();
        all.sort();
        all.join(" ")
    };
    let (url, asked) = serve(page);
    let title = PageLoader::new().load(&url, &options()).unwrap().title().unwrap_or_default();
    let still = (title, sheets(asked));
    let live = open(page, |s, asked| {
        let done = |s: &PageSession| s.title().ends_with("loaded") || s.title().ends_with("false");
        settle(s, done);
        (s.title().to_owned(), sheets(asked))
    });
    [still, live]
}

/// Runs a page until `done`, at most for a while.
fn settle(s: &mut PageSession, done: impl Fn(&PageSession) -> bool) {
    let end = Instant::now() + Duration::from_secs(2);
    while !done(s) && Instant::now() < end {
        s.run(Instant::now());
        s.refresh();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn open<R>(page: &str, f: impl FnOnce(&mut PageSession, Arc<Mutex<Vec<String>>>) -> R) -> R {
    let (url, asked) = serve(page);
    let how = SessionOptions { load: options(), ..SessionOptions::default() };
    let mut arrived = Arrived::fetch(&Arc::new(Client::new(Default::default())), &Navigation::to(&url), how).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    f(&mut s, asked)
}

fn eval(s: &mut PageSession, code: &str) -> String {
    s.command(Command::Eval(code.into()), Instant::now());
    let found = s.take_updates().into_iter().find_map(|u| match u {
        Update::Evaluated(r) => Some(format!("{r:?}")),
        _ => None,
    });
    found.unwrap()
}

fn contains(s: &mut PageSession, text: &str) -> bool {
    s.command(Command::Contains(text.into()), Instant::now());
    s.take_updates().contains(&Update::Contains(true))
}

fn click(s: &mut PageSession, point: (f32, f32)) {
    for kind in [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)] {
        s.command(Command::Mouse { kind, point, mods: Mods::default() }, Instant::now());
    }
    for _ in 0..5 {
        s.run(Instant::now());
        s.refresh();
    }
}

#[test]
fn sheets_in_shadow_trees_are_fetched() {
    let page = "<!doctype html><title>-</title><x-a id=h><template shadowrootmode=open><link rel=stylesheet href=in.css>\
        <style>@import 'more.css';</style><slot></slot></template><b>light</b></x-a><link rel=stylesheet href=out.css>\
        <template><link rel=stylesheet href=never.css></template>\
        <script>const r = document.createElement('div').attachShadow({mode:'open'}); document.body.append(r.host);\
        r.innerHTML = '<link rel=stylesheet href=made.css>'; r.firstChild.onload = () => document.title += ' loaded';\
        document.title = h.shadowRoot.querySelectorAll('link').length + ' ' + h.querySelectorAll('template').length</script>";
    let want = "/in.css /made.css /more.css /out.css";
    for (title, sheets) in both(page) {
        assert_eq!((&*title, &*sheets), ("1 0 loaded", want));
    }
}

#[test]
fn policies_hold_in_shadow_trees() {
    let page = "<!doctype html><title>-</title><meta http-equiv=content-security-policy content=\"style-src 'nonce-n'; script-src 'nonce-n'\">\
        <x-a id=h><template shadowrootmode=open><link rel=stylesheet href=in.css><style>p{}</style><p style=color:red onclick=x()>\
        <script>document.title = 'broken'</script><style nonce=n>@import 'more.css';</style></template></x-a>\
        <script nonce=n>const [r, p] = [h.shadowRoot, h.shadowRoot.querySelector('p')];\
        document.title = [r.querySelector('style').textContent, p.hasAttribute('style'), p.hasAttribute('onclick')].join()</script>";
    for (title, sheets) in both(page) {
        assert_eq!((&*title, &*sheets), (",false,false", ""));
    }
}

/// A component whose button shows a panel, and one with a field.
const COMPONENTS: &str = "<!doctype html><title>-</title><style>body{margin:0} b{color:blue}</style>\
    <x-panel id=p><b>slotted</b></x-panel><x-field id=f></x-field><script>\
    customElements.define('x-panel', class extends HTMLElement { constructor() { super(); const r = this.attachShadow({mode:'open'});\
      r.innerHTML = '<style>button{display:block;width:100px;height:30px;padding:0;border:0} div{display:none;height:50px} :host([open]) div{display:block}</style><button>go</button><div>panel <slot></slot></div>';\
      r.querySelector('button').onclick = e => { this.toggleAttribute('open'); this.seen = e.composedPath().length } } });\
    customElements.define('x-field', class extends HTMLElement { constructor() { super();\
      this.attachShadow({mode:'open'}).innerHTML = '<style>input{display:block;width:100px;height:30px;padding:0;border:0}</style><label for=i>name</label><input id=i>' } });\
    addEventListener('click', e => { p.target = e.target.localName });document.title='loaded'</script>";

#[test]
fn a_click_in_a_component_only_updates_its_sheets() {
    open(COMPONENTS, |s, _| {
        settle(s, |s| s.title() == "loaded");
        for _ in 0..5 {
            s.run(Instant::now());
            s.refresh();
        }
        assert!(contains(s, "go") && !contains(s, "panel") && !contains(s, "slotted"));
        let before = s.scope_counts();
        assert!(before.collects >= 1);
        click(s, (10.0, 10.0));
        assert_eq!(eval(s, "[p.target,p.hasAttribute('open'),p.offsetHeight].join()"), eval(s, "'x-panel,true,80'"));
        assert!(contains(s, "go panel slotted"));
        let after = s.scope_counts();
        assert_eq!((after.collects, after.changed), (before.collects, before.changed));
        assert!(after.updates > before.updates);
        click(s, (10.0, 10.0));
        assert_eq!(eval(s, "p.offsetHeight"), eval(s, "30"));
        assert_eq!(s.scope_counts().collects, before.collects);
    });
}

#[test]
fn fields_in_shadow_trees_can_be_filled_in() {
    open(COMPONENTS, |s, _| {
        settle(s, |s| s.title() == "loaded");
        let at = eval(s, "Math.round(f.shadowRoot.querySelector('input').getBoundingClientRect().top)");
        assert_eq!(at, eval(s, "f.shadowRoot.querySelector('label').offsetTop + f.shadowRoot.querySelector('label').offsetHeight"));
        // On the label, which finds its field in the same tree.
        click(s, (5.0, 35.0));
        assert_eq!(eval(s, "document.activeElement.id + f.shadowRoot.activeElement.id"), eval(s, "'fi'"));
        for key in ["a", "b"] {
            s.command(Command::Key { key: Key::Text(key.into()), mods: Mods::default(), down: true, paste: None }, Instant::now());
        }
        assert_eq!(eval(s, "f.shadowRoot.activeElement.value"), eval(s, "'ab'"));
        assert!(contains(s, "name ab"));
        // The Tab key leads through both components.
        s.command(Command::Key { key: Key::Tab, mods: Mods::default(), down: true, paste: None }, Instant::now());
        assert_eq!(eval(s, "document.activeElement.id"), eval(s, "'p'"));
    });
}

#[test]
fn adopted_sheets_and_late_definitions_are_rendered() {
    let page = "<!doctype html><title>-</title><style>body{margin:0} x-late{display:block} x-late:not(:defined){display:none}</style>\
        <x-late id=l></x-late><div id=h></div><script>const r=h.attachShadow({mode:'open'});r.innerHTML='<p>in</p>';\
        const s=new CSSStyleSheet();s.replaceSync('p{margin:0;height:40px}');r.adoptedStyleSheets=[s];document.title='loaded'</script>";
    open(page, |s, _| {
        settle(s, |s| s.title() == "loaded");
        assert_eq!(eval(s, "l.getClientRects().length+','+h.offsetHeight"), eval(s, "'0,40'"));
        eval(s, "s.replaceSync('p{margin:0;height:60px}');customElements.define('x-late',class extends HTMLElement{connectedCallback(){this.textContent='late'}})");
        s.refresh();
        assert!(contains(s, "late in"));
        assert_eq!(eval(s, "l.getClientRects().length+','+h.offsetHeight"), eval(s, "'1,60'"));
    });
}
