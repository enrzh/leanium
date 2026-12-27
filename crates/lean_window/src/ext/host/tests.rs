use super::*;
use std::path::PathBuf;

/// An extension in a folder of its own.
fn extension(name: &str, more: &str) -> Arc<Extension> {
    let dir: PathBuf = std::env::temp_dir().join(format!("leanium-ext-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = format!(r#"{{"manifest_version":3,"name":"{name}","version":"1","background":{{"service_worker":"b.js"}},"action":{{"default_popup":"p.html"}}{more}}}"#);
    std::fs::write(dir.join("manifest.json"), manifest).unwrap();
    std::fs::write(dir.join("b.js"), "1").unwrap();
    let mut e = Extension::read("abcdefghijklmnopabcdefghijklmnop".into(), &dir, &[]).unwrap();
    e.on = true;
    Arc::new(e)
}

const ALL: &str = r#","permissions":["storage","scripting","alarms","contextMenus","activeTab"],"content_scripts":[{"matches":["https://a.test/*"],"js":["b.js"]}]"#;
const X: &str = "abcdefghijklmnopabcdefghijklmnop";

struct Set {
    h: Host,
    now: Instant,
}

/// A page at a.test in tab 5, one at b.test in tab 6, and the page in the background (99).
fn set(e: &Arc<Extension>) -> Set {
    let now = Instant::now();
    let mut h = Host::new(false);
    h.set_extensions(vec![e.clone()], now, |_| Some("{}".into()));
    let tab = |id, page, url: &str, active| Tab { id, window: 1, pages: [page, 0], url: url.into(), active, ..Tab::default() };
    h.set_tabs(1, true, vec![tab(5, 50, "https://a.test/x", true), tab(6, 60, "https://b.test/", false)], now);
    assert!(matches!(&h.take_orders(|_| true)[..], [Order::Start(x, url)] if x == X && url.ends_with("/_background")));
    h.begun(X, 99, now);
    let mut s = Set { h, now };
    s.back(r#"{"do":"listen","name":"runtime.onMessage"}"#);
    s.back(r#"{"do":"ready"}"#);
    s.sent();
    s
}

impl Set {
    fn say(&mut self, page: PageId, url: &str, words: &str) {
        let words = format!(r#"{{"x":"{X}",{}"#, &words[1..]);
        self.h.hear(page, url, &words, self.now, 1e12);
    }
    fn back(&mut self, words: &str) {
        self.say(99, &format!("https://{X}.extension.invalid/_background"), words);
    }
    fn page(&mut self, words: &str) {
        self.say(50, "https://a.test/x", words);
    }
    fn sent(&mut self) -> Vec<(PageId, String)> {
        self.h.take_orders(|_| true).into_iter().filter_map(|o| if let Order::Send(p, t) = o { Some((p, t)) } else { None }).collect()
    }
}

#[test]
fn a_message_finds_the_background_and_its_answer_the_page() {
    let mut s = set(&extension("m", ALL));
    s.page(r#"{"do":"call","n":3,"name":"runtime.sendMessage","args":[{"a":1}]}"#);
    let sent = s.sent();
    assert_eq!((sent.len(), sent[0].0), (1, 99));
    let n = Json::parse(&sent[0].1).unwrap().get("n").unwrap().number().unwrap();
    // Nobody else can answer.
    s.page(&format!(r#"{{"do":"answer","n":{n},"value":0}}"#));
    assert!(s.sent().is_empty());
    s.back(&format!(r#"{{"do":"answer","n":{n},"value":"b"}}"#));
    let sent = s.sent();
    assert_eq!(sent[0].0, 50);
    let m = Json::parse(&sent[0].1).unwrap();
    assert_eq!((m.get("n"), m.get("value")), (Some(&Json::Number(3.0)), Some(&Json::Text("b".into()))));
}

#[test]
fn a_page_without_the_extension_is_not_heard() {
    let mut s = set(&extension("n", ALL));
    s.say(60, "https://b.test/", r#"{"do":"call","n":1,"name":"storage.local.get","args":[]}"#);
    assert!(s.sent().is_empty());
    // And a script in a page has no more than storage and messages.
    s.page(r#"{"do":"call","n":1,"name":"tabs.query","args":[{}]}"#);
    assert!(s.sent()[0].1.contains("not for scripts"));
    s.page(r#"{"do":"call","n":1,"name":"storage.session.get","args":[]}"#);
    assert!(s.sent()[0].1.contains("not allowed"));
}

#[test]
fn storage_keeps_and_tells() {
    let mut s = set(&extension("s", ALL));
    s.back(r#"{"do":"listen","name":"storage.onChanged"}"#);
    s.page(r#"{"do":"call","n":1,"name":"storage.local.set","args":[{"k":[1,2]}]}"#);
    let sent = s.sent();
    assert!(sent.iter().any(|(p, t)| *p == 99 && t.contains("newValue")), "{sent:?}");
    s.back(r#"{"do":"call","n":2,"name":"storage.local.get","args":[{"k":0,"z":7}]}"#);
    assert!(s.sent()[0].1.contains(r#"{"k":[1,2],"z":7}"#));
    assert!(s.h.unwritten(s.now, false).is_empty());
    assert_eq!(s.h.unwritten(s.now, true), [(X.to_owned(), r#"{"local":{"k":[1,2]},"sync":{}}"#.to_owned())]);
}

#[test]
fn the_background_sleeps_and_wakes() {
    let mut s = set(&extension("w", ALL));
    s.back(r#"{"do":"listen","name":"alarms.onAlarm"}"#);
    s.back(r#"{"do":"call","n":1,"name":"alarms.create","args":["x",{"delayInMinutes":2}]}"#);
    s.sent();
    s.now += IDLE;
    s.h.tick(s.now);
    assert_eq!(s.h.take_orders(|_| true), [Order::End(99)]);
    s.now += Duration::from_secs(90);
    assert!(s.h.wake_at().is_some_and(|at| at <= s.now));
    s.h.tick(s.now);
    assert!(matches!(&s.h.take_orders(|_| true)[..], [Order::Start(..)]));
    s.h.begun(X, 100, s.now);
    s.say(100, &format!("https://{X}.extension.invalid/_background"), r#"{"do":"ready"}"#);
    let sent = s.sent();
    assert!(sent.len() == 1 && sent[0].0 == 100 && sent[0].1.contains("alarms.onAlarm"));
}

#[test]
fn a_click_lends_the_page() {
    let mut s = set(&extension("l", ALL));
    let inject = r#"{"do":"call","n":1,"name":"scripting.executeScript","args":[{"target":{"tabId":6},"files":["b.js"]}]}"#;
    s.back(inject);
    assert!(s.sent()[0].1.contains("not allowed this site"));
    let items = s.h.menu("https://b.test/", &Under::default());
    assert_eq!((items.len(), items[0].label.as_str()), (1, "l"));
    s.h.choose(&items[0], 6, &Under::default(), s.now);
    assert!(matches!(&s.h.take_orders(|_| true)[..], [Order::Open { url, front: true, ask: 0 }] if url.ends_with("/p.html")));
    s.back(inject);
    let sent = s.sent();
    assert!(sent.len() == 2 && sent[0].1.starts_with("{\"worlds\"") && sent[1].1.contains("inject"), "{sent:?}");
}

#[test]
fn a_port_ends_with_its_page() {
    let mut s = set(&extension("p", ALL));
    s.back(r#"{"do":"listen","name":"runtime.onConnect"}"#);
    s.page(r#"{"do":"connect","port":"1:1","name":"a"}"#);
    s.back(r#"{"do":"post","port":"1:1","value":5}"#);
    let sent = s.sent();
    assert_eq!(sent.iter().map(|m| m.0).collect::<Vec<_>>(), [99, 50]);
    s.h.gone(50);
    assert!(matches!(&s.sent()[..], [(99, t)] if t.contains("close")));
}

#[test]
fn what_is_stored_can_be_read_again() {
    let e = extension("many", ALL);
    let mut s = set(&e);
    let zeros = format!("[{}0]", "0,".repeat(99_999));
    for key in ["a", "b", "c"] {
        s.page(&format!(r#"{{"do":"call","n":1,"name":"storage.local.set","args":[{{"{key}":{zeros}}}]}}"#));
        let sent = s.sent();
        assert!(!sent[0].1.contains("quota"), "{key}: {}", &sent[0].1[..80.min(sent[0].1.len())]);
    }
    let text = s.h.unwritten(s.now, true).remove(0).1;
    let now = s.now;
    let begin = |text: &str| {
        let mut h = Host::new(false);
        h.set_extensions(vec![e.clone()], now, |_| Some(text.to_owned()));
        h
    };
    let mut again = begin(&text);
    assert_eq!(again.states[X].areas[0].keys().collect::<Vec<_>>(), ["a", "b", "c"]);
    assert_eq!(again.states[X].areas[0]["c"].2, 100_001);
    assert!(again.unwritten(s.now, true).is_empty());

    // Nor is a file written over that cannot be read, or the extension told that it is new.
    let mut broken = begin(r#"{"local":"#);
    assert!(broken.unwritten(s.now, true).is_empty());
    // It is set aside before the first new value is written, and once only.
    broken.states.get_mut(X).unwrap().unwritten = Some(s.now);
    assert_eq!(broken.unwritten(s.now, true).len(), 1);
    assert!(broken.take_damaged(X) && !broken.take_damaged(X));
    assert!(!again.take_damaged(X));
    let mut new = Host::new(false);
    new.set_extensions(vec![e.clone()], s.now, |_| None);
    assert_eq!(new.unwritten(s.now, true).len(), 1);

    // More than can be read again is not taken.
    for i in 0..12 {
        s.page(&format!(r#"{{"do":"call","n":1,"name":"storage.local.set","args":[{{"k{i}":{zeros}}}]}}"#));
    }
    assert!(s.sent().last().unwrap().1.contains("too many values"));
    let text = s.h.unwritten(s.now, true).remove(0).1;
    assert_eq!(begin(&text).states[X].areas[0].len(), 9);
}
