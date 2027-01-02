//! The scripts of extensions in a page: a world of their own, and what they ask for.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{Client, ClientConfig, OwnWorlds};
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions, Update, World};

/// Serves `page` for any path.
fn serve(page: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut head, mut byte) = (Vec::new(), [0]);
            while !head.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut byte), Ok(1)) {
                head.push(byte[0]);
            }
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
        }
    });
    url
}

/// Runs a page with a script of an extension at a time until `done`, and says what it has told.
fn run(page: &'static str, when: &str, code: &str, more: &[&str], done: impl Fn(&PageSession, &[Update]) -> bool) -> (String, Vec<Update>) {
    let world = format!(
        r#"{{"worlds":[{{"id":"abc","key":"k1","base":"https://abc.extension.invalid/","manifest":{{"name":"T"}},"messages":{{}},"locale":"en","private":false,"css":[],"scripts":[{{"when":"document_{when}","files":[{{"name":"a.js","code":{code:?}}}]}}]}}]}}"#
    );
    run_world(page, World { own: false, text: world }, more, done)
}

fn run_world(page: &'static str, world: World, more: &[&str], done: impl Fn(&PageSession, &[Update]) -> bool) -> (String, Vec<Update>) {
    let options = SessionOptions { world: Some(Arc::new(world)), ..SessionOptions::default() };
    let client = Arc::new(Client::new(Default::default()));
    let mut arrived = Arrived::fetch(&client, &Navigation::to(serve(page)), options).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut more = more.to_vec();
    let (end, mut told) = (Instant::now() + Duration::from_secs(5), Vec::new());
    while Instant::now() < end {
        s.run(Instant::now());
        s.refresh();
        told.extend(s.take_updates());
        // Nobody sends to a page before it has said that it listens.
        if !extension(&told).is_empty() {
            for text in more.drain(..) {
                s.command(Command::Extension((*text).to_owned()), Instant::now());
            }
        }
        if done(&s, &told) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    (s.title().to_owned(), told)
}

#[test]
fn a_script_of_the_page_sees_its_variables_and_no_interfaces() {
    let world = r#"{"worlds":[{"id":"abc","key":"k1","base":"https://abc.extension.invalid/","manifest":{"name":"T"},"messages":{},"locale":"en","private":false,"css":[],"scripts":[
        {"when":"document_end","main":true,"files":[{"name":"m.js","code":"document.title = [secret, typeof chrome, typeof browser].join();"}]}]}]}"#;
    let options = SessionOptions { world: Some(Arc::new(World { own: false, text: world.into() })), ..SessionOptions::default() };
    let client = Arc::new(Client::new(Default::default()));
    let mut arrived = Arrived::fetch(&client, &Navigation::to(serve("<title>-</title><script>var secret = 5;</script>")), options).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while s.title() == "-" && Instant::now() < end {
        s.run(Instant::now());
        s.refresh();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(s.title(), "5,undefined,undefined");
}

#[test]
fn a_script_in_a_frame_is_heard_and_told() {
    // The page itself has nothing, and a frame that it has made is told apart from one with an address.
    let worlds = OwnWorlds(Arc::new(|_, inline| {
        let code = r#"chrome.runtime.onMessage.addListener((m, s, answer) => { answer(document.body.textContent.trim() + m); }); chrome.runtime.sendMessage('here');"#;
        let world = format!(r#"{{"worlds":[{{"id":"abc","key":"k1","base":"https://abc.extension.invalid/","manifest":{{"name":"T"}},"messages":{{}},"locale":"en","private":false,"css":[],"scripts":[{{"when":"document_end","files":[{{"name":"a.js","code":{code:?}}}]}}]}}]}}"#);
        inline.then_some((false, world))
    }));
    let client = Arc::new(Client::new(ClientConfig { own_worlds: Some(worlds), ..ClientConfig::default() }));
    let mut arrived = Arrived::fetch(&client, &Navigation::to(serve("<p>x</p><iframe srcdoc='<p>inner'></iframe>")), SessionOptions::default()).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let (end, mut told, mut asked) = (Instant::now() + Duration::from_secs(5), Vec::new(), false);
    let texts = |told: &[Update]| -> Vec<(u32, String)> { told.iter().filter_map(|u| if let Update::ExtensionIn(s) = u { Some((s.frame, s.text.clone())) } else { None }).collect() };
    while Instant::now() < end {
        s.run(Instant::now());
        s.refresh();
        told.extend(s.take_updates());
        let all = texts(&told);
        if let Some((frame, _)) = all.iter().find(|(_, t)| !asked && t.contains("here")) {
            asked = true;
            let text = r#"{"x":"abc","do":"event","name":"runtime.onMessage","args":["!",{"id":"abc"}],"n":7}"#.to_owned();
            s.command(Command::ExtensionIn { frame: *frame, text }, Instant::now());
            // Nobody is there.
            s.command(Command::ExtensionIn { frame: 999, text: "{}".into() }, Instant::now());
        }
        if all.iter().any(|(_, t)| t.contains("inner!")) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let all = texts(&told);
    assert!(all[0].0 != 0 && all[0].1.is_empty(), "first that there is one: {all:?}");
    assert!(all.iter().any(|(f, t)| *f == all[0].0 && t.contains("inner!")), "{all:?}");
    assert!(told.iter().any(|u| matches!(u, Update::ExtensionIn(s) if s.frame == 999 && s.gone)));
    assert!(extension(&told).is_empty(), "nothing in the page itself");
}

#[test]
fn frame_injection_and_replies_keep_the_load_url_after_push_state() {
    let worlds = OwnWorlds(Arc::new(|_, _| {
        Some((false, r#"{"worlds":[{"id":"abc","key":"k1","base":"https://abc.extension.invalid/","manifest":{"name":"T"},"messages":{},"locale":"en","private":false,"css":[],"scripts":[{"when":"document_end","files":[{"name":"a.js","code":"chrome.runtime.sendMessage('ready')"}]}]}]}"#.into()))
    }));
    let client = Arc::new(Client::new(ClientConfig { own_worlds: Some(worlds), ..ClientConfig::default() }));
    let url = serve("<body><script>if (top === window) document.write('<iframe src=/in></iframe>'); else history.pushState({}, '', '/later')</script>");
    let loaded = format!("{url}in");
    let mut arrived = Arrived::fetch(&client, &Navigation::to(url), SessionOptions::default()).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        s.run(Instant::now());
        s.refresh();
        for update in s.take_updates() {
            let Update::ExtensionIn(said) = update else { continue };
            if said.gone { continue; }
            assert_eq!(said.url, loaded);
            if said.text.contains("ready") {
                let text = World::for_frame(&loaded, 7, "abc", r#"{"do":"inject","x":"abc","n":7,"main":true,"files":[{"name":"b.js","code":"location.pathname"}]}"#);
                s.command(Command::ExtensionIn { frame: said.frame, text }, Instant::now());
            }
            if said.text.contains("/later") { return; }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("no injection result from the frame");
}

fn extension(told: &[Update]) -> Vec<&str> {
    told.iter().filter_map(|u| if let Update::Extension(text) = u { Some(&**text) } else { None }).collect()
}

#[test]
fn a_script_sees_the_page_but_not_its_variables() {
    let page = "<title>-</title><p id=a>text</p><script>var secret = 1; Element.prototype.remove = null;</script>";
    let code = "document.title = [typeof secret, document.getElementById('a').textContent, typeof Element.prototype.remove, document.defaultView === window].join();";
    let (title, _) = run(page, "end", code, &[], |s, _| s.title() != "-");
    assert_eq!(title, "undefined,text,function,true");
}

#[test]
fn a_page_without_scripts_has_the_extension_too() {
    let (title, _) = run("<title>-</title><p>x", "idle", "document.title = 'seen'", &[], |s, _| s.title() != "-");
    assert_eq!(title, "seen");
}

#[test]
fn the_page_sees_nothing_of_the_script() {
    let page = "<title>-</title><script>
        let seen = typeof chrome + typeof mine;
        addEventListener('unhandledrejection', () => { seen += 'rejection'; });
        addEventListener('error', () => { seen += 'error'; });
        setTimeout(() => { document.title = seen; }, 200);
    </script>";
    let code = "var mine = 1; Promise.reject(new Error('own')); (async () => { throw {}; })(); document.addEventListener('x', () => { throw mine; }); document.dispatchEvent(new Event('x'));";
    let (title, _) = run(page, "start", code, &[], |s, _| s.title() != "-");
    assert_eq!(title, "undefinedundefined");
}

#[test]
fn screenshot_parts_are_joined_in_order() {
    let page = "<title>-</title><script>chrome.tabs.captureVisibleTab().then(value => document.title = value);</script>";
    let world = World { own: true, text: r#"{"own":true,"id":"abc","key":"k1","manifest":{"name":"T"}}"#.into() };
    let parts = [
        r#"{"x":"abc","do":"part","n":1,"value":"data:image/png;base64,"}"#,
        r#"{"x":"abc","do":"part","n":1,"value":"YWJj"}"#,
        r#"{"x":"abc","do":"result","n":1,"value":"ZA=="}"#,
    ];
    let (title, _) = run_world(page, world, &parts, |s, _| s.title().starts_with("data:"));
    assert_eq!(title, "data:image/png;base64,YWJjZA==");
}

#[test]
fn messages_go_both_ways() {
    let code = "chrome.runtime.onMessage.addListener((m, sender, answer) => { document.title = m.word; answer('heard'); });";
    let message = r#"{"x":"abc","do":"event","name":"runtime.onMessage","args":[{"word":"hello"},{"id":"abc"}],"n":7}"#;
    let (title, told) = run("<title>-</title><p>x", "start", code, &[message], |_, told| extension(told).iter().any(|t| t.contains("heard")));
    assert_eq!(title, "hello", "{:?}", extension(&told));
}

#[test]
fn a_frame_that_goes_is_told() {
    // One is removed with the frame in it, the other gets another document; both had extensions.
    let world = |_: &str, _: bool| {
        Some((false, r#"{"worlds":[{"id":"abc","key":"k1","base":"https://abc.extension.invalid/","manifest":{"name":"T"},"messages":{},"locale":"en","private":false,"css":[],"scripts":[{"when":"document_end","files":[{"name":"a.js","code":"1"}]}]}]}"#.to_owned()))
    };
    let client = Arc::new(Client::new(ClientConfig { own_worlds: Some(OwnWorlds(Arc::new(world))), ..ClientConfig::default() }));
    let page = "<iframe id=a srcdoc='<iframe srcdoc=x></iframe>'></iframe><iframe id=b srcdoc=y></iframe><script>
        setTimeout(() => { a.remove(); b.srcdoc = 'z'; }, 700);</script>";
    let mut arrived = Arrived::fetch(&client, &Navigation::to(serve(page)), SessionOptions::default()).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let (end, mut told) = (Instant::now() + Duration::from_secs(5), Vec::new());
    let of = |told: &[Update]| -> Vec<(u32, u32, bool)> { told.iter().filter_map(|u| if let Update::ExtensionIn(s) = u { (s.gone || s.text.is_empty()).then_some((s.frame, s.parent, s.gone)) } else { None }).collect() };
    while Instant::now() < end {
        s.run(Instant::now());
        s.refresh();
        told.extend(s.take_updates());
        let all = of(&told);
        // Three begin, three go, and one begins again.
        if all.iter().filter(|f| f.2).count() >= 3 && all.iter().filter(|f| !f.2).count() >= 4 {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let all = of(&told);
    let there = all.iter().fold(Vec::new(), |mut there: Vec<u32>, (frame, _, gone)| {
        there.retain(|f| f != frame);
        there.extend((!gone).then_some(*frame));
        there
    });
    assert_eq!(all.iter().filter(|f| f.2).count(), 3, "{all:?}");
    assert_eq!(there.len(), 1, "{all:?}");
}

#[test]
fn what_is_answered_at_once_gets_to_the_function_that_asks_too() {
    let page = "<title>-</title><script>
        const said = [];
        const note = (name) => (value) => { said.push(name + ':' + (value?.os ?? value)); if (said.length === 5) document.title = said.join(); };
        chrome.runtime.getPlatformInfo(note('os'));
        chrome.runtime.setUninstallURL('https://a.test/', note('bye'));
        chrome.action.setBadgeBackgroundColor({ color: '#f00' }, note('color'));
        chrome.action.isEnabled(1, note('on'));
        chrome.runtime.getPlatformInfo().then(note('later'));
    </script>";
    let world = World { own: true, text: r#"{"own":true,"id":"abc","key":"k1","manifest":{"name":"T"}}"#.into() };
    let (title, _) = run_world(page, world, &[], |s, _| s.title() != "-");
    let mut said: Vec<&str> = title.split(',').collect();
    said.sort_unstable();
    assert_eq!(said, ["bye:undefined", "color:undefined", "later:mac", "on:true", "os:mac"]);
}
