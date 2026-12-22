//! When pages are frozen, and what comes back.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::Client;

use super::*;
use crate::session::{Arrived, Cancel, Command, Key, Mods, Navigation, SessionOptions};

fn with(html: &str, f: impl FnOnce(&mut PageSession)) {
    let client = Arc::new(Client::new(Default::default()));
    let coded: String = html.bytes().map(|b| format!("%{b:02x}")).collect();
    let to = Navigation::to(format!("data:text/html;charset=utf-8,<!doctype html>{coded}"));
    let mut arrived = Arrived::fetch(&client, &to, SessionOptions::default()).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    settle(&mut s);
    f(&mut s);
}

fn settle(s: &mut PageSession) {
    let start = Instant::now();
    while (s.is_fetching() || s.is_dirty()) && start.elapsed() < Duration::from_secs(5) {
        s.run(Instant::now());
        s.refresh();
    }
}

fn eval(s: &mut PageSession, source: &str) -> String {
    s.take_updates();
    s.command(Command::Eval(source.into()), Instant::now());
    let found = s.take_updates().into_iter().find_map(|u| match u {
        Update::Evaluated(r) => Some(r.unwrap_or_else(|e| e)),
        _ => None,
    });
    found.unwrap()
}

/// Hides the page and asks it to freeze. Returns whether it did.
fn freezes(s: &mut PageSession) -> bool {
    s.command(Command::Visible(false), Instant::now());
    s.command(Command::Freeze, Instant::now());
    s.is_frozen()
}

fn type_into(s: &mut PageSession, selector: &str, text: &str) {
    eval(s, &format!("document.querySelector('{selector}').focus()"));
    for c in text.chars() {
        let key = Key::Text(c.to_string());
        s.command(Command::Key { key, mods: Mods::default(), down: true, paste: None }, Instant::now());
    }
    settle(s);
}

#[test]
fn a_frozen_page_comes_back_as_it_was() {
    let html = "<style>p{width:123px;height:20px}#b{width:77px}</style><p id=a>one</p><p id=b>two</p>\
        <script>window.kept={n:41};const a=document.querySelector('#a')</script>";
    with(html, |s| {
        eval(s, "a.style.height='55px';a.className='x';kept.n++");
        settle(s);
        let before = s.memory();
        let layouts = s.generation();
        assert!(before.styles > 0 && before.layout > 0);
        assert!(freezes(s));
        let frozen = s.memory();
        assert_eq!((frozen.styles, frozen.layout, frozen.fonts), (0, 0, 0));
        assert_eq!(s.wake_at(Instant::now()), None);
        s.command(Command::Visible(true), Instant::now());
        assert!(!s.is_frozen() && s.refresh() && s.generation() > layouts);
        assert!(s.memory().layout > 0);
        let sizes = "[...document.querySelectorAll('p')].map(p=>p.offsetWidth+'x'+p.offsetHeight).join()+kept.n+a.className";
        assert_eq!(eval(s, sizes), "123x55,77x2042x");
        // Changes are followed again, those of classes too.
        eval(s, "document.head.insertAdjacentHTML('beforeend','<style>.y{height:9px!important}</style>');a.className='y'");
        settle(s);
        assert_eq!(eval(s, "a.offsetHeight"), "9");
    });
}

#[test]
fn sheets_from_the_network_come_back() {
    let dir = std::env::temp_dir().join(format!("leanium-freeze-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("s.css"), "p{width:31px}").unwrap();
    std::fs::write(dir.join("i.html"), "<!doctype html><link rel=stylesheet href=s.css><p>x</p><script>1</script>").unwrap();
    let client = Arc::new(Client::new(Default::default()));
    let to = Navigation::to(format!("file://{}", dir.join("i.html").display()));
    let mut arrived = Arrived::fetch(&client, &to, SessionOptions::default()).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    settle(&mut s);
    std::fs::remove_dir_all(&dir).unwrap();
    let width = "document.querySelector('p').offsetWidth";
    assert_eq!(eval(&mut s, width), "31");
    assert!(freezes(&mut s));
    // A script may ask before the page is shown.
    assert_eq!(eval(&mut s, width), "31");
    s.command(Command::Visible(true), Instant::now());
    s.refresh();
    assert_eq!(eval(&mut s, width), "31");
}

#[test]
fn what_keeps_a_page_awake() {
    let html = "<input id=t value=old><input type=checkbox id=c><textarea id=a></textarea><video></video><script>1</script>";
    with(html, |s| {
        assert_eq!(s.hold(), None);
        // The value of a box is no work that could be lost.
        eval(s, "document.querySelector('#c').click()");
        assert_eq!(s.hold(), None);
        type_into(s, "#t", "!");
        assert_eq!(s.hold(), Some(Hold::Edited));
        assert!(!freezes(s));
        // It tries again later, not at once.
        s.run(Instant::now());
        assert!(s.wake_at(Instant::now()).unwrap() > Instant::now() + Duration::from_secs(100));
        s.command(Command::Visible(true), Instant::now());
        let back = Command::Key { key: Key::Backspace, mods: Mods::default(), down: true, paste: None };
        s.command(back, Instant::now());
        assert_eq!(s.hold(), None);

        eval(s, "Object.defineProperty(document.querySelector('video'),'paused',{value:false,configurable:true})");
        assert_eq!(s.hold(), Some(Hold::Playing));
        eval(s, "delete document.querySelector('video').paused");
        assert_eq!(s.hold(), None);

        s.navigate("http://127.0.0.1:1/".parse().unwrap(), None, false, false, None, true);
        assert_eq!(s.hold(), Some(Hold::Leaving));
        s.take_updates();
        assert!(freezes(s));
    });
}

#[test]
fn a_request_keeps_a_page_awake() {
    // Accepts, but never answers.
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let page = "<!doctype html><script>let done=0;function ask(){fetch('/x').finally(()=>done=1)}</script>";
    let url = format!("http://{}/", server.local_addr().unwrap());
    let (stop, until) = std::sync::mpsc::channel::<()>();
    let serve = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut c, _) = server.accept().unwrap();
        let _ = c.read(&mut [0; 4096]);
        let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n", page.len());
        let _ = c.write_all((head + page).as_bytes());
        let _ = until.recv();
    });
    let client = Arc::new(Client::new(Default::default()));
    let mut arrived = Arrived::fetch(&client, &Navigation::to(url), SessionOptions::default()).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    settle(&mut s);
    assert_eq!(s.hold(), None);
    eval(&mut s, "ask()");
    s.run(Instant::now());
    assert_eq!(s.hold(), Some(Hold::Fetching));
    assert!(!freezes(&mut s));
    drop(stop);
    serve.join().unwrap();
    let start = Instant::now();
    while s.hold().is_some() && start.elapsed() < Duration::from_secs(5) {
        s.run(Instant::now() + Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(freezes(&mut s));
}

#[test]
fn forms_are_filled_in_again() {
    let html = "<input name=q value=a><input type=password name=p><input type=checkbox id=c checked>\
        <select id=s><option>1<option>2<option>3</select><textarea name=t>x</textarea><input name=untouched value=u>";
    let page = |rest: &str| format!("{html}{rest}<script>1</script>");
    let read = "[...document.querySelectorAll('input,select,textarea')].map(e=>e.type=='checkbox'?e.checked:e.value).join('|')";
    let mut kept = Vec::new();
    with(&page(""), |s| {
        assert!(s.form_values().is_empty());
        type_into(s, "[name=q]", "bc");
        type_into(s, "[name=p]", "secret");
        type_into(s, "textarea", "y z");
        kept = s.form_values();
        assert_eq!(kept.len(), 2, "{kept:?}");
        assert!(!format!("{kept:?}").contains("secret"));
        let extra = [(2, "checkbox", "c", ControlState::Checked(false)), (3, "", "s", ControlState::Chosen(vec![2]))];
        for (index, kind, id, state) in extra {
            let tag = if index == 2 { "input" } else { "select" };
            kept.push(FormValue { index, name: [tag, kind, "", id].map(str::to_owned), state });
        }
    });
    // Another control in front does not confuse it.
    let moved = page("").replacen("<input", "<input name=new><input", 1);
    for (html, want) in [(page(""), "abc||false|3|xy z|u"), (moved, "|abc||false|3|xy z|u")] {
        with(&html, |s| {
            assert!(s.restore_form(kept.clone()).is_empty());
            settle(s);
            assert_eq!(eval(s, read), want);
            // They still count as changed by the user.
            assert_eq!(s.form_values().len(), 4);
            assert_eq!(s.hold(), Some(Hold::Edited));
        });
    }
    with("<p>no form</p>", |s| assert_eq!(s.restore_form(kept.clone()), kept));
}
