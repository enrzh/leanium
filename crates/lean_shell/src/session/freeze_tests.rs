//! When pages are frozen, and what comes back.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_mem::MemoryPressure;
use lean_paint::Rect;

use super::*;
use crate::Reliever;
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
    with(&format!("{html}{}", "<i class=many>word</i> ".repeat(300)), |s| {
        eval(s, "a.style.height='55px';a.className='x';kept.n++");
        settle(s);
        let before = s.memory();
        let layouts = s.generation();
        let shown = picture(s);
        assert!(before.styles > 0 && before.layout > 0);
        assert!(freezes(s));
        let frozen = s.memory();
        assert!(frozen.dom > 0 && frozen.dom < before.dom && frozen.fonts == 0);
        assert!(frozen.styles <= before.styles && frozen.layout <= before.layout);
        assert_eq!(s.wake_at(Instant::now()), None);
        s.command(Command::Visible(true), Instant::now());
        // It can be painted at once, from the layout that it had.
        assert!(!s.is_frozen() && !s.refresh() && s.generation() == layouts);
        assert!(picture(s) == shown);
        let sizes = "[...document.querySelectorAll('p')].map(p=>p.offsetWidth+'x'+p.offsetHeight).join()+kept.n+a.className";
        assert_eq!(eval(s, sizes), "123x55,77x2042x");
        // Changes are followed again, those of classes too.
        eval(s, "document.head.insertAdjacentHTML('beforeend','<style>.y{height:9px!important}</style>');a.className='y'");
        settle(s);
        assert_eq!(eval(s, "a.offsetHeight"), "9");
    });
}

fn picture(s: &PageSession) -> String {
    s.paint(|layout, fonts, _| {
        let list = layout.display_list(fonts, Rect::new(0.0, 0.0, 800.0, 600.0));
        let glyphs: Vec<_> = list.text_runs().iter().map(|r| list.glyphs(r)).collect();
        format!("{:?}{glyphs:?}", list.commands())
    })
    .unwrap()
}

#[test]
fn a_layout_is_given_up_when_memory_is_short() {
    with("<style>p{width:41px}</style><p>x</p><script>1</script>", |s| {
        assert!(freezes(s));
        let kept = s.memory();
        assert!(kept.layout > 0);
        assert!(s.trim(MemoryPressure::Critical, Reliever::Layout) > 0);
        assert_eq!((s.memory().styles, s.memory().layout), (0, 0));
        assert_eq!(s.trim(MemoryPressure::Critical, Reliever::Layout), 0);
        s.command(Command::Visible(true), Instant::now());
        assert!(s.refresh());
        assert_eq!(eval(s, "document.querySelector('p').offsetWidth"), "41");
    });
}

/// In debug builds every read of a packed document panics.
#[test]
fn nothing_touches_a_frozen_document() {
    let html = "<title>t</title><p style='position:fixed'><a href=/x>link</a><input id=i><canvas></canvas><div id=s style='overflow:auto;height:9px'>\
        <p>x<p>y</div><script>setInterval(()=>document.title+='x',1);requestAnimationFrame(function f(){document.body.append('');requestAnimationFrame(f)});\
        for(let i=0;i<500;i++)document.createElement('b').id=i;let nodes=[...document.querySelectorAll('*')];\
        onvisibilitychange=()=>nodes.length;new MutationObserver(()=>{}).observe(document,{childList:true,subtree:true})</script>";
    with(html, |s| {
        type_into(s, "#i", "");
        assert!(freezes(s));
        assert!(s.frost.packed.is_some());
        let title = s.title().to_owned();
        let later = Instant::now() + Duration::from_secs(3600);
        for pressure in [MemoryPressure::Moderate, MemoryPressure::Critical] {
            s.low_memory(pressure);
            for step in [Reliever::Scripts, Reliever::Fonts, Reliever::Images, Reliever::Layout, Reliever::Network] {
                s.trim(pressure, step);
            }
            s.run(later);
            s.animate();
            s.refresh();
            s.refresh_until(later);
            s.prepare();
            assert!(!s.is_dirty() || s.frost.bare);
            let _ = (s.overlay(), s.memory(), s.hold(), s.is_fetching(), s.can_freeze(), s.wants_animation(), s.has_drawn());
            let _ = (s.pending(Duration::ZERO), s.wake_at(later), s.scroll(), s.rebuilt(), s.scope_counts(), s.is_unfinished());
            let _ = (s.paint(|l, _, _| l.memory_usage()), s.take_updates(), s.take_canvas_damage(), s.take_framed());
            s.command(Command::Freeze, later);
            s.command(Command::Visible(false), later);
            s.set_activity(lean_js::Activity::Frozen);
            assert!(s.frost.packed.is_some() && s.is_frozen());
            assert_eq!(s.engine.edit(|d| d.memory_usage().nodes), 0, "something was added");
        }
        // What needs it unpacks it and packs it again.
        assert_eq!(s.form_values(), []);
        assert!(s.frost.packed.is_some());
        assert_eq!(eval(s, "nodes.every(n=>n.isConnected)&&nodes.length"), "12");
        assert!(s.frost.packed.is_some() && s.is_frozen());
        assert_eq!(s.title(), title);
        assert!(s.find_link("link").is_none() || s.frost.packed.is_none());
        s.command(Command::Visible(true), Instant::now());
        assert!(s.frost.packed.is_none());
        settle(s);
        assert_eq!(eval(s, "nodes.every(n=>n.isConnected)"), "true");
    });
}

#[test]
fn an_engine_that_frames_share_keeps_its_documents() {
    let html = "<iframe srcdoc='<p id=p>in</p><script>1</script>'></iframe><script>1</script>";
    with(html, |s| {
        settle(s);
        assert!(freezes(s));
        assert!(s.frost.packed.is_none());
        assert_eq!(eval(s, "frames[0].document.getElementById('p').textContent"), "in");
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
fn scripts_can_invalidate_an_already_reported_draft() {
    for change in ["q.value = ''", "q.remove()", "q.setAttribute('autocomplete','off')", "q.name = 'other'", "q.setAttribute('form','f')"] {
        with("<input id=q><form id=f></form><script>1</script>", |s| {
            s.enable_drafts();
            type_into(s, "#q", "hello");
            assert!(!s.take_drafts().unwrap().is_empty());
            eval(s, &format!("const q = document.getElementById('q'); {change}; 1"));
            assert_eq!(s.take_drafts(), Some(Vec::new()), "{change}");
            assert!(s.take_drafts().is_none());
        });
    }
}

#[test]
fn drafts_follow_url_changes_and_reindex_after_insertions() {
    with("<input id=q><script>1</script>", |s| {
        s.enable_drafts();
        type_into(s, "#q", "hello");
        let bytes = s.take_drafts().unwrap();
        s.same_document(s.url.clone(), 1, false);
        assert!(s.take_drafts().is_none());
        let mut next = s.url.clone();
        next.set_fragment(Some("new"));
        s.same_document(next, 2, false);
        assert_eq!(s.take_drafts(), Some(bytes));
        eval(s, "document.querySelector('#q').before(document.createElement('input')); 1");
        let data = s.take_drafts_at(Instant::now() + Duration::from_secs(1)).unwrap();
        assert_eq!(FormValue::drafts(&data)[0].index, 1);
    });
}

#[test]
fn consecutive_edits_share_one_draft_deadline() {
    with("<input id=q><script>1</script>", |s| {
        s.enable_drafts();
        type_into(s, "#q", "a");
        let now = Instant::now();
        let first = s.take_drafts_at(now).unwrap();
        for c in ["b", "c"] {
            type_into(s, "#q", c);
            assert!(s.take_drafts_at(now).is_none());
        }
        let due = s.drafts_due().unwrap();
        assert!(due > now);
        assert_ne!(s.take_drafts_at(due).unwrap(), first);
        assert!(s.drafts_due().is_none());
    });
}

#[test]
fn restart_drafts_skip_secrets_and_recheck_the_destination() {
    let html = "<input id=q><input id=p type=password><input id=otp autocomplete=one-time-code>
        <input id=c autocomplete=cc-number><form autocomplete=off><textarea id=t></textarea></form><script>1</script>";
    let mut bytes = Vec::new();
    with(html, |s| {
        s.enable_drafts();
        type_into(s, "#q", "hello");
        for field in ["#p", "#otp", "#c", "#t"] {
            type_into(s, field, "secret");
        }
        eval(s, "document.querySelector('#p').type='text'; 1");
        type_into(s, "#p", "x");
        bytes = s.take_drafts().unwrap();
        assert!(!bytes.windows(6).any(|w| w == b"secret"));
        assert_eq!(FormValue::drafts(&bytes).len(), 1);
    });
    with(html, |s| {
        assert!(s.restore_form(FormValue::drafts(&bytes)).is_empty());
        assert_eq!(eval(s, "document.querySelector('#q').value"), "hello");
    });
    with(&html.replace("id=q", "id=q autocomplete=off"), |s| {
        assert_eq!(s.restore_form(FormValue::drafts(&bytes)).len(), 1);
        assert_eq!(eval(s, "document.querySelector('#q').value"), "");
    });
}

#[test]
fn restored_radios_reset_to_the_markup() {
    with("<form id=f><input id=x name=r type=radio checked><input id=y name=r type=radio></form><script>1</script>", |s| {
        let values = ["x", "y"].into_iter().enumerate().map(|(index, id)| FormValue {
            restart: false,
            index,
            name: ["input", "radio", "r", id].map(str::to_owned),
            state: ControlState::Checked(index == 1),
        }).collect();
        assert!(s.restore_form(values).is_empty());
        assert_eq!(s.form_values().len(), 2);
        assert_eq!(eval(s, "[x.checked,y.checked,x.defaultChecked,y.defaultChecked].join()"), "false,true,true,false");
        assert_eq!(eval(s, "f.reset(); [x.checked,y.checked].join()"), "true,false");
    });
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
            kept.push(FormValue { restart: false, index, name: [tag, kind, "", id].map(str::to_owned), state });
        }
    });
    // A password is none of them while the page shows it either.
    with(&page("<input name=n type=password>"), |s| {
        type_into(s, "[name=p]", "secret");
        type_into(s, "[name=n]", "hidden");
        eval(s, "document.querySelector('[name=p]').type = 'text'; document.querySelector('[name=n]').removeAttribute('type'); 1");
        type_into(s, "[name=p]", "s");
        type_into(s, "[name=q]", "bc");
        let kept = s.form_values();
        assert_eq!(kept.len(), 1, "{kept:?}");
    });
    // The same after a way through the browser.
    let fields: Vec<lean_ipc::rest::Field> = kept.iter().cloned().map(Into::into).collect();
    assert!(lean_ipc::rest::fits(&fields));
    assert_eq!(fields.into_iter().map(FormValue::from).collect::<Vec<_>>(), kept);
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

/// The song that rests in a tab behind goes on by a key of the keyboard.
#[test]
fn a_media_key_wakes_the_page() {
    use lean_ipc::stage::Do;
    with("<p>x</p><script>n=0;navigator.mediaSession.setActionHandler('play',()=>{setTimeout(()=>n++,0)})</script>", |s| {
        assert!(freezes(s));
        s.command(Command::Stage(Do::Shown), Instant::now());
        assert!(s.is_frozen(), "nobody has pressed anything");
        s.command(Command::Stage(Do::Play), Instant::now());
        assert!(!s.is_frozen());
        assert_eq!(eval(s, "document.visibilityState"), "hidden");
    });
}

#[test]
fn a_lock_prevents_forced_freeze_and_discard() {
    use std::io::{Read, Write};

    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    let page = "<!doctype html><script>navigator.locks.request('held', () => new Promise(() => {}))</script>";
    let serve = std::thread::spawn(move || {
        let (mut c, _) = server.accept().unwrap();
        let _ = c.read(&mut [0; 4096]);
        write!(c, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len()).unwrap();
    });
    let client = Arc::new(Client::new(Default::default()));
    let mut arrived = Arrived::fetch(&client, &Navigation::to(url), SessionOptions::default()).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    serve.join().unwrap();
    settle(&mut s);
    assert!(s.pending(Duration::ZERO).locks > 0);
    assert_eq!(s.hold(), Some(Hold::Fetching));
    assert!(!freezes(&mut s));
    assert_eq!(s.discard_hold(), Some(Hold::Fetching));
}
